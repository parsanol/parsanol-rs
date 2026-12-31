//! Edit-aware bytecode-VM parse sessions (parsanol-rs#1155).
//!
//! A [`VmSession`] keeps the bytecode VM's rule-call memo and its arena
//! alive between parses so that an edit re-parses only the changed
//! region instead of the whole document.
//!
//! # How reuse is kept sound
//!
//! A PEG rule call's outcome at position `pos` is a function of the
//! input from `pos` onward (the VM memo is success-only and its
//! dynamic/host-call gating is unchanged). Session mode additionally
//! records each memo entry's **read extent** (`MemoEntry::read_hi`): an
//! exclusive upper bound covering the consumed span and every lookahead
//! probe the rule's derivation made. On an edit replacing the old span
//! `[offset, old_end)` with a `delta`-longer span:
//!
//! - an entry wholly **before** the edit (`read_hi <= offset`) already
//!   read only unchanged bytes and is kept verbatim;
//! - an entry wholly **after** the edit (`pos >= old_end`) depends only
//!   on the byte-identical suffix: it is re-keyed by `delta`
//!   (`pos`, `end_pos`, `read_hi` and any direct `InputRef` value all
//!   move), and the arena's pooled `InputRef` leaves move lazily with
//!   [`AstArena::shift_input_refs`];
//! - every other entry (its span or its probes met the edit) is
//!   dropped, and the re-parse re-derives it.
//!
//! Re-running the VM from the root with the translated table replays
//! every untouched subtree in one memo lookup per rule call and derives
//! only the edited region plus the lookahead that re-synchronizes to the
//! suffix. The tree returned is the tree a fresh parse produces (same
//! node shapes and values; pool indices may differ).
//!
//! The adaptive per-rule memo gate (rs#1134) is disabled in session
//! mode: its purpose is to stop probing rules that never re-enter at
//! the same position within one parse, but a session reuses those
//! successes across parses, so every success is stored.
//!
//! Programs whose instructions read outside the `[pos, end]` window
//! (`Lookbehind`, `WordBoundary`, `Behind`), whose LR-table run may
//! read unreported lookahead (`LrRun`), or whose host callbacks make
//! outcomes context-dependent (`Custom`, `InvokeDynamic`) keep the
//! cold-parse fallback: the session still works, every edit is a full
//! parse.
//!
//! # Cost model
//!
//! The parse derivation after an edit is O(changed region): untouched
//! rule calls answer from the carried memo in one lookup each, and only
//! the edited region re-executes. Around it the session does two linear
//! bookkeeping passes, both independent of the edited region's size:
//! the memo table translation (one pass over the carried entries, to
//! re-key the suffix and drop the met entries) and the arena's bulk
//! span shift (the pooled `InputRef` leaves at or after the old edit
//! end, which [`AstArena::shift_input_refs`] would otherwise run on the
//! first fresh store). On the 408 KB EXPRESS schema at 1.8.34 both
//! together are a few milliseconds against a ~153 ms full VM parse;
//! `PARSANOL_SESSION_DIAG=1` prints the per-phase microseconds.
//!
//! Memory: the arena and the memo table are compacted when the arena's
//! pools grow past the live size measured at the previous compaction
//! plus a quarter of it (plus a fixed slack), keeping repeated edits
//! bounded at ~1.25x live.
//!
//! # Incremental normalization (parsanol-rs#1169)
//!
//! [`VmSession::normalize`] runs the Parslet-compatible transform
//! through a [`NormalizeCache`] keyed by raw arena node identity
//! (`pool_index`, `length`, container kind, `named` flag). Because an
//! edit's untouched regions keep their raw arena identities (memo
//! entries carried verbatim or re-keyed in place), an edit re-normalizes
//! only the changed region and the containers on its path to the root;
//! every other raw container answers in one lookup and its normalized
//! subtree is shared with the previous result. The cache is remapped
//! across arena compaction and cleared when the arena is replaced or its
//! rollback generation advances.

use super::instruction::Instruction;
use super::program::Program;
use super::vm::{memo_key, BytecodeVM, MemoEntry, MemoMap, VMConfig};
use crate::portable::arena::{AstArena, CompactMap};
use crate::portable::ast::{AstNode, ParseError, ParseResult};
use crate::portable::incremental::Edit;
use crate::portable::parslet_transform::{NormalizeCache, NormalizeStats};

/// Outcome counters of the session's most recent parse (rs#1155).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStats {
    /// Memo lookups answered from a carried or freshly stored entry.
    pub hits: u64,
    /// Memo lookups that ran the rule body.
    pub misses: u64,
    /// Successful rule outcomes stored.
    pub stores: u64,
    /// Memo entries after the parse.
    pub entries: usize,
    /// Carried entries kept verbatim (wholly before the edit).
    pub kept_prefix: usize,
    /// Carried entries re-keyed by the edit delta (wholly after it).
    pub shifted_suffix: usize,
    /// Carried entries dropped because the edit met their span or probes.
    pub dropped: usize,
    /// The parse ran cold (full parse, no reuse).
    pub cold: bool,
    /// Arena compactions performed before this parse.
    pub compacted: bool,
}

/// Fixed slack (pool entries) added to the compaction budget: small
/// sessions never compact for noise.
const COMPACT_SLACK_ENTRIES: usize = 65_536;

/// Garbage allowance between compactions as a fraction of live:
/// `live + live / COMPACT_DIVISOR` plus the slack. A quarter of live
/// keeps repeated edits bounded at ~1.25x live instead of drifting (the
/// rs#1155 budget of 2x live let 200 pure-edit steps grow the pools 47%
/// before ever reaching it).
const COMPACT_DIVISOR: usize = 4;

/// An edit-aware bytecode-VM parse session: the compiled program's
/// rule-call memo and its own parse arena persist across
/// [`parse_with_edit`](Self::parse_with_edit) calls so an edit
/// re-parses only the changed region.
///
/// The root [`ParseResult`] returned by a parse borrows the session's
/// arena semantically: it stays valid until the next `parse` /
/// `parse_with_edit` call (the same contract as the retained
/// incremental family).
pub struct VmSession {
    program: Program,
    arena: AstArena,
    memo: MemoMap,
    input_len: usize,
    /// The program's instructions make cross-edit reuse sound (no
    /// lookbehind/word-boundary/host-call instructions).
    reusable: bool,
    /// The last parse succeeded; a failed parse makes the next edit a
    /// cold parse (the same recovery contract as the walker session).
    has_tree: bool,
    stats: SessionStats,
    /// Pool entries measured at the previous compaction (or first
    /// parse): the compaction budget's baseline.
    live_pool: usize,
    compactions: usize,
    /// The raw root of the current tree (for [`Self::normalize`]).
    raw_root: Option<AstNode>,
    /// The normalized root from the last [`Self::normalize`] call.
    normalized_root: Option<AstNode>,
    /// Normalized-subtree cache keyed by raw arena node identity
    /// (parsanol-rs#1169): an edit re-normalizes only the changed
    /// region and the containers on its path to the root.
    normalize_cache: NormalizeCache,
}

impl VmSession {
    /// Create a session over a compiled program. The session owns the
    /// program and its parse arena.
    pub fn new(program: Program) -> Self {
        let reusable = program_is_reusable(&program);
        Self {
            program,
            arena: AstArena::new(),
            memo: MemoMap::default(),
            input_len: 0,
            reusable,
            has_tree: false,
            stats: SessionStats::default(),
            live_pool: 0,
            compactions: 0,
            raw_root: None,
            normalized_root: None,
            normalize_cache: NormalizeCache::new(),
        }
    }

    /// The compiled program the session parses with.
    pub fn program(&self) -> &Program {
        &self.program
    }

    /// The arena the current tree lives in.
    pub fn arena(&self) -> &AstArena {
        &self.arena
    }

    /// Mutable access to the arena (for tree normalization / model
    /// extraction over the current root).
    pub fn arena_mut(&mut self) -> &mut AstArena {
        &mut self.arena
    }

    /// Number of memo entries the session currently carries.
    pub fn memo_len(&self) -> usize {
        self.memo.len()
    }

    /// The length of the input the session's tree currently reflects.
    pub fn input_len(&self) -> usize {
        self.input_len
    }

    /// Whether the session holds a tree (false after a failed parse).
    pub fn has_tree(&self) -> bool {
        self.has_tree
    }

    /// Counters of the most recent parse.
    pub fn last_stats(&self) -> SessionStats {
        self.stats
    }

    /// Number of arena compactions performed so far.
    pub fn compactions(&self) -> usize {
        self.compactions
    }

    /// Whether the session's program supports cross-edit memo reuse
    /// (no lookbehind / word-boundary / behind moves, no LR-table run,
    /// no host callbacks). A non-reusable program still parses through
    /// the session, but `parse_with_edit` falls back to a cold parse.
    pub fn is_reusable(&self) -> bool {
        self.reusable
    }

    /// Whether the program can call back into the host while parsing
    /// (`InvokeDynamic` / `Custom` instructions). A host that releases
    /// its scheduling lock around the derivation (the Ruby GVL) may do
    /// so only when this is false.
    pub fn invokes_host(&self) -> bool {
        self.program.has_invoke_dynamic()
            || self.program.instructions().iter().any(|i| {
                matches!(
                    i,
                    Instruction::Custom { .. } | Instruction::InvokeDynamic { .. }
                )
            })
    }

    /// Normalize the session's current raw tree to Parslet-compatible
    /// shape, reusing cached normalized subtrees keyed by raw arena
    /// node identity (parsanol-rs#1169).
    ///
    /// `input` is the current input text (the same text the last
    /// [`parse`](Self::parse) / [`parse_with_edit`](Self::parse_with_edit)
    /// parsed). The result is content-equal to
    /// [`to_parslet_compatible`](crate::portable::to_parslet_compatible)
    /// over the same root, but an edit re-normalizes only the changed
    /// region and the containers on its path to the root: every
    /// untouched raw container answers from the cache in one lookup and
    /// its normalized subtree is shared with the previous result.
    ///
    /// Returns `None` when the session holds no tree (a failed parse).
    /// The returned root borrows the session's arena semantically and
    /// stays valid until the next `parse` / `parse_with_edit` call; the
    /// normalized nodes are shared with the cache and must be treated
    /// as immutable.
    pub fn normalize(&mut self, input: &str) -> Option<AstNode> {
        let raw_root = self.raw_root.clone()?;
        let root = self
            .normalize_cache
            .normalize(&raw_root, &mut self.arena, input);
        self.normalized_root = Some(root.clone());
        Some(root)
    }

    /// The normalized root from the last [`normalize`](Self::normalize)
    /// call, if the session holds one.
    pub fn normalized_root(&self) -> Option<&AstNode> {
        self.normalized_root.as_ref()
    }

    /// Counters of the most recent [`normalize`](Self::normalize) call
    /// (cache hits / misses over raw container nodes).
    pub fn normalize_stats(&self) -> NormalizeStats {
        self.normalize_cache.stats()
    }

    /// Number of cached normalized raw-container identities.
    pub fn normalize_cache_len(&self) -> usize {
        self.normalize_cache.len()
    }

    /// Parse `input` from scratch (cold parse), keeping the memo and
    /// arena for later edits.
    pub fn parse(&mut self, input: &str) -> Result<ParseResult, ParseError> {
        self.has_tree = false;
        self.input_len = 0;
        self.arena = AstArena::for_input(input.len());
        self.arena.set_input(input.to_string());
        self.raw_root = None;
        self.normalized_root = None;
        self.normalize_cache.clear();
        let mut memo = MemoMap::default();
        if input.len() <= u32::MAX as usize {
            memo.reserve((input.len() / 4).clamp(64, 1_000_000));
        }
        let (result, memo, counters) = self.run_vm(input, memo);
        let entries = memo.len();
        self.memo = memo;
        self.input_len = input.len();
        self.has_tree = result.is_ok();
        self.raw_root = result.as_ref().ok().map(|r| r.value.clone());
        self.live_pool = self.pool_entries();
        let (hits, misses, stores) = counters;
        self.stats = SessionStats {
            hits,
            misses,
            stores,
            entries,
            cold: true,
            ..SessionStats::default()
        };
        result
    }

    /// Apply one edit — replace the byte span `[edit.offset,
    /// edit.offset + edit.old_length)` of the session's current input
    /// with `edit.new_length` bytes to produce `input` — and re-parse,
    /// reusing every memo entry the edit did not touch.
    ///
    /// `input` must be the session's current input with exactly that
    /// span replaced; an edit that does not fit the session's current
    /// input (or a session without a tree, or a program outside the
    /// reusable class) falls back to a cold parse of `input`.
    pub fn parse_with_edit(&mut self, input: &str, edit: Edit) -> Result<ParseResult, ParseError> {
        if !self.reusable
            || !self.has_tree
            || self.input_len > u32::MAX as usize
            || input.len() > u32::MAX as usize
        {
            return self.parse(input);
        }
        let old_len = self.input_len;
        let old_end = match edit.offset.checked_add(edit.old_length) {
            Some(end) if end <= old_len => end,
            _ => return self.parse(input),
        };
        let delta = edit.new_length as i64 - edit.old_length as i64;
        if old_len as i64 + delta != input.len() as i64 {
            return self.parse(input);
        }
        let diag = diag_enabled();
        let mut t = diag.then(cpu_micros);
        // Bring the arena's stored input and pooled spans into the new
        // coordinate system. `patch_input` refuses a span that is not
        // in the stored buffer (fall back to a cold parse).
        if !self.arena.patch_input(edit.offset, old_end, delta, input) {
            return self.parse(input);
        }
        let input_us = phase_us(&mut t);
        if delta != 0 {
            // The span shift stays deferred: the pools hold leaves in
            // the pre-edit frame and stores map fresh leaves into it
            // (`AstArena::write_frame_node`), so an edit no longer pays
            // the O(moved leaves) pass up front (parsanol-rs#1212).
            self.arena.shift_input_refs(old_end as u32, delta);
        }
        let shift_us = phase_us(&mut t);

        // Translate the carried memo table. The untouched prefix keeps
        // its keys verbatim and the entries the edit met are dropped.
        // The suffix is re-keyed by the delta: in place when it is a
        // small tail (a middle edit moves ~2k of 104k keys, so remove
        // plus insert beats rebuilding), or in ONE move pass into a
        // pre-reserved table when the edit re-keys a large share (a
        // prefix insertion re-keys every entry: 104k in-place removes
        // measured 6-14 ms against a fraction of that for one build,
        // parsanol-rs#1212). A 64-key sample of the table estimates
        // the shifted share; the keys hash (rule, pos), so iteration
        // order carries no position bias.
        let mut memo = std::mem::take(&mut self.memo);
        let mut kept_prefix = 0usize;
        let mut shifted_suffix = 0usize;
        let mut dropped = 0usize;
        let mut sample_len = 0usize;
        let mut sample_after = 0usize;
        for &key in memo.keys().take(64) {
            sample_len += 1;
            if ((key & 0xFFFF_FFFF) as usize) >= old_end {
                sample_after += 1;
            }
        }
        let rebuild = delta != 0 && sample_len == 64 && sample_after > 16;
        if rebuild {
            let mut fresh = MemoMap::with_capacity_and_hasher(memo.len(), Default::default());
            for (key, entry) in memo {
                let pos = (key & 0xFFFF_FFFF) as u32;
                let rule_pc = (key >> 32) as usize;
                if pos as usize >= old_end {
                    let npos = pos as i64 + delta;
                    let nend = entry.end_pos as i64 + delta;
                    let nread = entry.read_hi as i64 + delta;
                    if npos < 0
                        || npos > u32::MAX as i64
                        || nend < 0
                        || nend > u32::MAX as i64
                        || nread < 0
                        || nread > u32::MAX as i64
                    {
                        dropped += 1;
                        continue;
                    }
                    let mut shifted = entry;
                    if let AstNode::InputRef { offset, length } = shifted.value {
                        let no = offset as i64 + delta;
                        if no < 0 || no > u32::MAX as i64 {
                            dropped += 1;
                            continue;
                        }
                        shifted.value = AstNode::InputRef {
                            offset: no as u32,
                            length,
                        };
                    }
                    shifted.end_pos = nend as u32;
                    shifted.read_hi = nread as u32;
                    fresh.insert(memo_key(rule_pc, npos as usize), shifted);
                    shifted_suffix += 1;
                } else if entry.read_hi as usize <= edit.offset {
                    fresh.insert(key, entry);
                    kept_prefix += 1;
                } else {
                    dropped += 1;
                }
            }
            memo = fresh;
        } else {
            let mut to_remove: Vec<u64> = Vec::new();
            let mut to_insert: Vec<(u64, MemoEntry)> = Vec::new();
            for (&key, entry) in memo.iter() {
                let pos = (key & 0xFFFF_FFFF) as u32;
                let rule_pc = (key >> 32) as usize;
                if pos as usize >= old_end {
                    // Wholly in the byte-identical suffix: re-key by delta.
                    let npos = pos as i64 + delta;
                    let nend = entry.end_pos as i64 + delta;
                    let nread = entry.read_hi as i64 + delta;
                    if npos < 0
                        || npos > u32::MAX as i64
                        || nend < 0
                        || nend > u32::MAX as i64
                        || nread < 0
                        || nread > u32::MAX as i64
                    {
                        to_remove.push(key);
                        dropped += 1;
                        continue;
                    }
                    let mut shifted = entry.clone();
                    if let AstNode::InputRef { offset, length } = shifted.value {
                        let no = offset as i64 + delta;
                        if no < 0 || no > u32::MAX as i64 {
                            to_remove.push(key);
                            dropped += 1;
                            continue;
                        }
                        shifted.value = AstNode::InputRef {
                            offset: no as u32,
                            length,
                        };
                    }
                    shifted.end_pos = nend as u32;
                    shifted.read_hi = nread as u32;
                    let nkey = memo_key(rule_pc, npos as usize);
                    if nkey != key {
                        to_remove.push(key);
                        to_insert.push((nkey, shifted));
                    }
                    shifted_suffix += 1;
                } else if entry.read_hi as usize <= edit.offset {
                    // Wholly before the edit: unchanged bytes, unchanged keys.
                    kept_prefix += 1;
                } else {
                    // The edit met the entry's span or one of its probes.
                    to_remove.push(key);
                    dropped += 1;
                }
            }
            // Remove first, then insert: a shifted entry's new key may equal
            // another shifted entry's old key when the delta bridges them.
            for key in to_remove {
                memo.remove(&key);
            }
            for (key, entry) in to_insert {
                memo.insert(key, entry);
            }
        }
        self.memo = memo;
        let translate_us = phase_us(&mut t);
        let compacted = self.maybe_compact();
        let compact_us = phase_us(&mut t);

        let memo = std::mem::take(&mut self.memo);
        let (result, memo, counters) = self.run_vm(input, memo);
        let run_us = phase_us(&mut t);
        let entries = memo.len();
        self.memo = memo;
        self.input_len = input.len();
        self.has_tree = result.is_ok();
        self.raw_root = result.as_ref().ok().map(|r| r.value.clone());
        self.normalized_root = None;
        if self.live_pool == 0 {
            self.live_pool = self.pool_entries();
        }
        let (hits, misses, stores) = counters;
        self.stats = SessionStats {
            hits,
            misses,
            stores,
            entries,
            kept_prefix,
            shifted_suffix,
            dropped,
            cold: false,
            compacted,
        };
        if diag {
            eprintln!(
                "SESSION-EDIT input={input_us}us shift={shift_us}us translate={translate_us}us compact={compact_us}us({compacted}) run={run_us}us kept={kept_prefix} shifted={shifted_suffix} dropped={dropped} hits={hits} misses={misses} entries={entries}"
            );
        }
        result
    }

    /// The arena's array + hash pool entries.
    fn pool_entries(&self) -> usize {
        let (arrays, hashes) = self.arena.pool_lens();
        arrays + hashes
    }

    /// Run one VM parse in session mode over the session arena.
    fn run_vm(
        &mut self,
        input: &str,
        memo: MemoMap,
    ) -> (Result<ParseResult, ParseError>, MemoMap, (u64, u64, u64)) {
        let mut vm = BytecodeVM::new_session(
            &self.program,
            input,
            &mut self.arena,
            VMConfig::default(),
            memo,
        );
        let outcome = vm.run();
        let counters = vm.session_counters();
        let memo = vm.into_session_memo();
        let result = outcome.and_then(|value| {
            // A parse that stops short of the whole input is a broken
            // document for the session (the same consume-all contract
            // the walker session enforces): report it as an error so the
            // session drops its tree and the next edit re-seeds.
            if value.end_pos < input.len() {
                return Err(ParseError::Incomplete {
                    expected: input.len(),
                    actual: value.end_pos,
                });
            }
            Ok(ParseResult {
                value: value.value,
                end_pos: value.end_pos,
                capture_state: None,
            })
        });
        (result, memo, counters)
    }

    /// Compact the arena and remap the memo when the pools grew past
    /// the budget (the live size at the previous compaction plus a
    /// quarter of it and a fixed slack). Returns whether a compaction
    /// ran.
    fn maybe_compact(&mut self) -> bool {
        let pool = self.pool_entries();
        let budget = self
            .live_pool
            .saturating_add(self.live_pool / COMPACT_DIVISOR)
            .saturating_add(COMPACT_SLACK_ENTRIES);
        if pool <= budget {
            return false;
        }
        // The memo entries' container values are the roots that keep
        // the arena reachable. The session's raw root and the current
        // normalized tree are roots too: the normalized subtrees the
        // normalize cache hands out across edits live behind them.
        let diag = diag_enabled();
        let mut t = diag.then(cpu_micros);
        let mut roots: Vec<AstNode> = Vec::with_capacity(self.memo.len() + 2);
        for entry in self.memo.values() {
            if is_nonempty_container(&entry.value) {
                roots.push(entry.value.clone());
            }
        }
        if let Some(root) = &self.raw_root {
            if is_nonempty_container(root) {
                roots.push(root.clone());
            }
        }
        if let Some(root) = &self.normalized_root {
            if is_nonempty_container(root) {
                roots.push(root.clone());
            }
        }
        let roots_us = phase_us(&mut t);
        let epoch_before = self.arena.layout_epoch();
        let Some(remap) = self.arena.compact_ranked(&mut roots) else {
            return false;
        };
        let arena_us = phase_us(&mut t);
        for entry in self.memo.values_mut() {
            remap_container_handle(&mut entry.value, &remap);
        }
        if let Some(root) = &mut self.raw_root {
            remap_container_handle(root, &remap);
        }
        if let Some(root) = &mut self.normalized_root {
            remap_container_handle(root, &remap);
        }
        let memo_us = phase_us(&mut t);
        self.normalize_cache.remap_slots(&remap);
        // Keep the ranked old→new map on the arena so identity caches
        // outside the session (the model-wire splice) can translate
        // their handles instead of rebuilding after a compaction. The
        // dense fallback map is too large to retain; it leaves the
        // history cleared and those caches rebuild.
        if matches!(remap, CompactMap::Ranks { .. }) {
            self.arena.record_compact_remap(epoch_before, remap);
        }
        let cache_us = phase_us(&mut t);
        if diag {
            eprintln!(
                "SESSION-COMPACT roots={roots_us}us arena={arena_us}us memo={memo_us}us cache={cache_us}us"
            );
        }
        self.compactions += 1;
        self.live_pool = self.pool_entries();
        true
    }
}

/// Whether `node` is an array/hash handle that references at least one
/// pool slot (zero-length containers touch no slots, so their
/// `pool_index` is not a live handle).
fn is_nonempty_container(node: &AstNode) -> bool {
    matches!(
        node,
        AstNode::Array { length, .. } | AstNode::Hash { length, .. } if *length > 0
    )
}

/// Rewrite a container handle through a compaction's old→new mapping.
fn remap_container_handle(node: &mut AstNode, remap: &CompactMap) {
    match node {
        AstNode::Array { pool_index, length } if *length > 0 => {
            if let Some(new) = remap.array(*pool_index) {
                *pool_index = new;
            }
        }
        AstNode::Hash { pool_index, length } if *length > 0 => {
            if let Some(new) = remap.hash(*pool_index) {
                *pool_index = new;
            }
        }
        _ => {}
    }
}

/// Whether the session phase diagnostics (`PARSANOL_SESSION_DIAG`) are
/// on: each edit prints its input-patch, span-shift, memo-translation,
/// compaction and VM-run microseconds to stderr.
fn diag_enabled() -> bool {
    static DIAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DIAG.get_or_init(|| std::env::var("PARSANOL_SESSION_DIAG").is_ok())
}

/// Microseconds of thread CPU time: the phase diagnostics must be
/// load-immune (a shared host's wall clock measures scheduler
/// contention on a 1 ms phase).
#[cfg(unix)]
fn cpu_micros() -> u128 {
    use std::ffi::c_int;
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clk: c_int, tp: *mut Timespec) -> c_int;
    }
    #[cfg(target_os = "macos")]
    const CLOCK_THREAD_CPUTIME_ID: c_int = 16;
    #[cfg(not(target_os = "macos"))]
    const CLOCK_THREAD_CPUTIME_ID: c_int = 3;
    let mut ts = Timespec { sec: 0, nsec: 0 };
    unsafe {
        clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut ts);
    }
    (ts.sec as u128) * 1_000_000 + (ts.nsec as u128) / 1_000
}

/// Non-unix hosts fall back to a monotonic wall clock.
#[cfg(not(unix))]
fn cpu_micros() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros()
}

/// Microseconds since `t` (advancing the timer) when diagnostics are on.
fn phase_us(t: &mut Option<u128>) -> u128 {
    match t.as_mut() {
        Some(start) => {
            let now = cpu_micros();
            let us = now.saturating_sub(*start);
            *start = now;
            us
        }
        None => 0,
    }
}

/// Whether the program's instructions keep cross-edit memo reuse
/// sound: no lookbehind/word-boundary/backward moves (which read
/// before the call position), no LR-table run (its lookahead is not
/// reported), and no host callbacks (context-dependent outcomes).
fn program_is_reusable(program: &Program) -> bool {
    if program.has_invoke_dynamic() {
        return false;
    }
    (0..program.instruction_count()).all(|pc| {
        !matches!(
            program.get_instruction(pc),
            Some(
                Instruction::Lookbehind { .. }
                    | Instruction::WordBoundary { .. }
                    | Instruction::Behind { .. }
                    | Instruction::LrRun { .. }
                    | Instruction::Custom { .. }
                    | Instruction::InvokeDynamic { .. }
            )
        )
    })
}
