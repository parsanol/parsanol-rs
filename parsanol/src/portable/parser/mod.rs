//! Portable PEG Parser
//!
//! This module implements the core parsing engine that can be used
//! standalone (for WASM) or integrated with Ruby FFI.
//!
//! # Architecture
//!
//! The parser uses composition to separate concerns:
//! - **ResourceGovernor**: Manages recursion depth, timeout, memory limits
//! - **DenseCache**: Packrat memoization for O(n) parsing
//! - **AstArena**: Arena allocation for AST nodes
//!
//! This separation follows the Single Responsibility Principle - each component
//! has one clear purpose.

mod config;
mod context;
mod governor;
mod mask_frontier;
mod pending;
mod result;
pub(crate) mod stack;
mod vm_front_door;

#[cfg(test)]
mod compatibility_tests;
#[cfg(test)]
mod pending_diagnostics_tests;
#[cfg(test)]
mod stack_tests;
#[cfg(test)]
mod tests;

pub use config::{
    DiagnosticsPolicy, FailureReporter, ParserCompatibility, ParserConfig, DEFAULT_MAX_CALL_DEPTH,
    DEFAULT_MAX_INPUT_SIZE, DEFAULT_MAX_RECURSION_DEPTH,
};
pub use context::ParseContext;
pub use governor::ResourceGovernor;
pub(crate) use mask_frontier::MaskFrontier;
pub use stack::{shutdown_parser_worker, StackDispatch};

use super::parser_analysis::ParserAnalysis;
use crate::portable::arena::AstArena;
use crate::portable::ast::{AstNode, ParseError, ParseResult};
use crate::portable::cache::{CacheEntry, DenseCache};

/// One recorded terminal leaf: (atom, start, end) — the token-width
/// splice's data unit (#796).
pub(crate) type LeafRecordItem = (u16, u32, u32);
/// A watched body's recorded leaf frames: (body atom, per-item leaf
/// lists), 1:1 with the spine records by run index.
pub(crate) type LeafRecord = (usize, Vec<Vec<LeafRecordItem>>);
use crate::portable::capture_state::CaptureState;
use crate::portable::char_class::{
    is_utf8_continuation, utf8_char_len, CharRanges, CharacterPattern,
};
use crate::portable::grammar::{Atom, ConstantValue, Grammar, LookSpec, RepetitionTag};
use crate::portable::read_marks::ReadMarks;
use crate::portable::regex_cache;
use result::AtomResult;
use std::sync::Arc;

/// Memoized scan plans keyed by class pattern (TODO.perf/2). Grammars
/// use a handful of distinct classes; the map is capped and cleared
/// rather than growing unboundedly across parses.
fn scan_plan_for(
    pattern: &str,
    predicate: fn(u8) -> bool,
) -> std::sync::Arc<crate::portable::scan::ScanPlan> {
    use std::collections::HashMap;
    thread_local! {
        static PLANS: std::cell::RefCell<HashMap<String, Arc<crate::portable::scan::ScanPlan>>> =
            std::cell::RefCell::new(HashMap::new());
    }
    PLANS
        .try_with(|plans| {
            let mut plans = plans.borrow_mut();
            if let Some(plan) = plans.get(pattern) {
                return plan.clone();
            }
            let plan = Arc::new(crate::portable::scan::ScanPlan::from_membership(predicate));
            if plans.len() >= 512 {
                plans.clear();
            }
            plans.insert(pattern.to_string(), plan.clone());
            plan
        })
        // No thread-local slot: build the plan without a cache.
        .unwrap_or_else(|_| Arc::new(crate::portable::scan::ScanPlan::from_membership(predicate)))
}

/// Atoms whose subtree contains a Dynamic atom. Dynamic resolution
/// depends on capture state (GH-76), which memoization does not key
/// on — memoizing these atoms can replay a stale outcome (a different
/// capture context at the same position can resolve differently).
/// Empty when the grammar has no Dynamic atoms (TODO.perf/5).
/// Pure terminals that Strict mode evaluates without the memo.
///
/// A literal's outcome is a function of (position, input) alone, and
/// re-evaluating it costs a slice compare, less than a memo probe plus
/// insert. Re-running it is observably identical to replaying it:
/// the only side effect is `note_failure_ref`, which in Strict mode is
/// monotone and idempotent (the failure record only changes for a deeper
/// position or a new label at the deepest one, and is reset only together
/// with the memo), so the first evaluation already left the state a
/// replay would. Regexes qualify only on the direct class paths of
/// `parse_re`; the general regex engine path stays memoized (it can be
/// expensive to repeat and can return `Internal`, which a memo would
/// flatten into `Failed`).
/// `PARSANOL_VM_DEBUG`, read once: the depth trace asks per dispatch, and a
/// process environment lookup per call is far dearer than the parse step.
fn vm_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("PARSANOL_VM_DEBUG").is_ok())
}

/// Logging macros - no-op when logging feature is disabled
#[cfg(not(feature = "logging"))]
macro_rules! log_debug {
    ($($arg:tt)*) => {};
}

/// Logging macros - use log crate when logging feature is enabled
#[cfg(feature = "logging")]
macro_rules! log_debug {
    ($($arg:tt)*) => { log::debug!($($arg)*) };
}

/// The portable parser engine
///
/// # Architecture
///
/// This parser uses composition to separate concerns:
/// - **ResourceGovernor**: Manages all resource limits (recursion, timeout, memory)
/// - **DenseCache**: Packrat memoization for O(n) parsing
/// - **AstArena**: Arena allocation for AST nodes
///
/// The parser itself is just a coordinator - it doesn't manage resources directly,
/// it delegates to the appropriate component. This follows the Single Responsibility
/// Principle and makes the code more testable and maintainable.
/// C4: maximum number of ranked failure positions retained.
pub const MAX_RANKED_FAILURES: usize = 8;

/// The terminal of a fused maximal-run scan body (see
/// `PortableParser::neg_scan_body`).
enum NegScanTerm {
    /// A literal string terminal, starts-with semantics
    Lit(String),
    /// A decoded character class (`Re` atom whose HIR is one class)
    Ranges(std::sync::Arc<CharRanges>),
    /// A well-known ASCII class (`CharacterPattern`), `parse_re`'s
    /// byte semantics
    CharPat(CharacterPattern),
}

/// Selected failed-subtree diagnostics for opt-in Parslet execution.
/// Successful applications discard their speculative child failures.
#[derive(Clone, Default)]
pub(crate) struct LegacyFailure {
    position: usize,
    present: bool,
    labels: std::sync::Arc<Vec<String>>,
    ranks: std::sync::Arc<Vec<(usize, Vec<String>)>>,
}

impl LegacyFailure {
    fn memory_usage(&self) -> usize {
        self.labels.capacity() * std::mem::size_of::<String>()
            + self.labels.iter().map(String::capacity).sum::<usize>()
            + self.ranks.capacity() * std::mem::size_of::<(usize, Vec<String>)>()
            + self
                .ranks
                .iter()
                .map(|(_, labels)| {
                    labels.capacity() * std::mem::size_of::<String>()
                        + labels.iter().map(String::capacity).sum::<usize>()
                })
                .sum::<usize>()
    }
}

/// A shared empty labels vector (rs#1040): a parser's default
/// `expected_labels` / `ranked_failures` / `empty_legacy_failure` are
/// `Arc<Vec<…>>`, and `Arc::default()` heap-allocates per construction.
/// The constrained-decoding session builds a parser per step, so the
/// four empty Arcs were four malloc/free pairs each. Cloning one
/// process-wide empty Arc is a refcount bump; the failure paths still
/// replace it with a fresh Arc when a label is actually recorded.
/// The shared empty label/rank sentinels: every construction starts
/// from them (a clone is one refcount bump), and the constrained-decoding
/// session moves them in and out of its per-step parsers instead
/// (`SessionTables`, rs#1079).
static EMPTY_LABELS: std::sync::OnceLock<std::sync::Arc<Vec<String>>> = std::sync::OnceLock::new();
static EMPTY_RANKS: std::sync::OnceLock<std::sync::Arc<LabelRanks>> = std::sync::OnceLock::new();

fn empty_labels_arc() -> std::sync::Arc<Vec<String>> {
    EMPTY_LABELS
        .get_or_init(|| std::sync::Arc::new(Vec::new()))
        .clone()
}

/// The ranks twin of [`empty_labels_arc`].
type LabelRanks = Vec<(usize, Vec<String>)>;

fn empty_ranks_arc() -> std::sync::Arc<LabelRanks> {
    EMPTY_RANKS
        .get_or_init(|| std::sync::Arc::new(Vec::new()))
        .clone()
}

/// The empty legacy failure frame with shared empty Arcs.
fn empty_legacy_failure() -> LegacyFailure {
    LegacyFailure {
        position: 0,
        present: false,
        labels: empty_labels_arc(),
        ranks: empty_ranks_arc(),
    }
}

struct LegacyCacheEntry {
    outcome: CacheEntry,
    // Failures must replay their selected causes as well as acceptance.
    failure: Option<Box<FailureFrame>>,
}

impl LegacyCacheEntry {
    fn payload_memory_usage(&self) -> usize {
        self.failure
            .as_ref()
            .map_or(0, |failure| failure.payload_memory_usage())
    }
}

/// The frame currency for the diagnostics state: the live-`Arc` legacy
/// form or the pending inline-label form (rs#498). A parser's policy is
/// selected before parsing, so every frame crossing a boundary (Parslet
/// application frames, memo entries, dynamic fragments) carries the
/// parser's own variant.
/// Exact EOF-observation and early-live watermark for constrained-decoding
/// prefix-trie probes (`constrain::SessionOracle`). Kept `None` on normal
/// parses so steady-state parsing pays nothing beyond a single null check.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProbeState {
    pub boundary: usize,
    pub touched_eof: bool,
    pub early_live: bool,
    pub collect_frontier: bool,
    pub frontier_ascii: [u64; 2],
    pub frontier_all: bool,
    /// Count of EOF observations recorded during this parse (rs#972).
    /// A successful atom whose derivation window saw this change depends
    /// on the input ENDING at the boundary, so its memo entry is not
    /// valid for a longer probe input.
    pub eof_events: u64,
    /// When set (the memoized partial resume's prefix parse), a success
    /// whose derivation observed EOF is not cached at all: it would be
    /// stale the moment a candidate character is appended.
    pub skip_eof_dependent: bool,
    /// When set (rs#988, pure-combinator grammars only), a FAILURE whose
    /// derivation observed EOF is not retained across steps, while a
    /// failure that never consulted the input end is: a failure decided
    /// by the bytes before the end stays a failure on any extension.
    pub retain_definitive_failures: bool,
    /// Completion certificate (rs#982): the ASCII bytes whose single-byte
    /// append at the input end advances the parse past the boundary — a
    /// terminal succeeds (end > boundary), or the string-scan kernel
    /// consumes the byte (rs#1241) — so the probe outcome for that byte
    /// has exact_live. Populated only by the prefix parse
    /// (`collect_frontier`).
    pub complete_ascii: [u64; 2],
    /// The non-ASCII half of the completion certificate: every
    /// non-ASCII codepoint advances the parse past the boundary
    /// (rs#1241; the clean string-interior state whose interior covers
    /// `0x80..=0x10FFFF`). Sound one way only: when false a non-ASCII
    /// probe is not certified and runs.
    pub complete_non_ascii_all: bool,
    /// Some EOF-terminating observation is not captured by
    /// `complete_ascii` (general regex, a string scan broken inside an
    /// escape form at the input end, a consume-all success, a
    /// state/custom/dynamic atom): no probe may be certified from this
    /// parse's observations.
    pub complete_unknown: bool,
}

impl ProbeState {
    pub(crate) fn new(boundary: usize, collect_frontier: bool) -> Self {
        Self {
            boundary,
            collect_frontier,
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn mark_eof_all(&mut self) {
        self.eof_events = self.eof_events.wrapping_add(1);
        self.touched_eof = true;
        self.frontier_all = true;
        self.complete_unknown = true;
    }

    #[inline]
    pub(crate) fn mark_eof_byte(&mut self, b: u8) {
        self.eof_events = self.eof_events.wrapping_add(1);
        self.touched_eof = true;
        if self.collect_frontier {
            if b < 128 {
                self.frontier_ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
            } else {
                self.frontier_all = true;
            }
        }
    }

    /// Record an EOF observation inside a whole-string span (the
    /// string-scan kernel). The frontier stays conservative: an open
    /// string admits interior characters, the closing quote and the
    /// escape byte, and the kernel's `early_live` (rs#1241) carries
    /// the candidates the scan itself certified.
    #[inline]
    pub(crate) fn mark_eof_string_interior(&mut self) {
        self.eof_events = self.eof_events.wrapping_add(1);
        self.touched_eof = true;
        self.frontier_all = true;
    }

    /// Record an ASCII byte set whose append at the input end makes some
    /// terminal succeed past the boundary (rs#982 completion certificate).
    #[inline]
    pub(crate) fn mark_complete_ascii(&mut self, set: [u64; 2]) {
        if self.collect_frontier {
            self.complete_ascii[0] |= set[0];
            self.complete_ascii[1] |= set[1];
        }
    }

    /// Record one byte that completes a terminal at the input end.
    #[inline]
    pub(crate) fn mark_complete_byte(&mut self, b: u8) {
        if self.collect_frontier {
            if b < 128 {
                self.complete_ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
            } else {
                self.complete_unknown = true;
            }
        }
    }

    /// Record that a single appended non-ASCII codepoint advances the
    /// parse past the boundary (rs#1241).
    #[inline]
    pub(crate) fn mark_complete_non_ascii_all(&mut self) {
        if self.collect_frontier {
            self.complete_non_ascii_all = true;
        }
    }

    /// Record an exact EOF byte-set observation (rs#955): the ASCII bytes
    /// that could continue a partially matched fixed-shape regex. When the
    /// next position also admits non-ASCII characters (a case-folded class)
    /// the frontier stays conservative (`frontier_all`) alongside the exact
    /// ASCII bits.
    #[inline]
    pub(crate) fn mark_eof_set(&mut self, set: [u64; 2], may_non_ascii: bool) {
        self.eof_events = self.eof_events.wrapping_add(1);
        self.touched_eof = true;
        if self.collect_frontier {
            self.frontier_ascii[0] |= set[0];
            self.frontier_ascii[1] |= set[1];
            if may_non_ascii {
                self.frontier_all = true;
            }
        }
    }
}

enum FailureFrame {
    Legacy(LegacyFailure),
    /// The pending payload is boxed so the frame keeps the legacy
    /// stack footprint: the Parslet frame block holds one across
    /// every recursion level, and the 1 MiB stack budget
    /// (stack_tests) prices every byte.
    Pending(Box<pending::PendingFailure>),
}

impl Clone for FailureFrame {
    fn clone(&self) -> Self {
        match self {
            Self::Legacy(failure) => Self::Legacy(failure.clone()),
            Self::Pending(failure) => Self::Pending(failure.clone()),
        }
    }
}

impl FailureFrame {
    fn payload_memory_usage(&self) -> usize {
        match self {
            Self::Legacy(failure) => std::mem::size_of::<LegacyFailure>() + failure.memory_usage(),
            Self::Pending(failure) => {
                std::mem::size_of::<pending::PendingFailure>() + failure.memory_usage()
            }
        }
    }
}

/// The packrat tree-walking parser: evaluates the compiled grammar
/// against the input with memoization, capture scopes and ranked
/// failure tracking.
/// One recorded spine run: `(body atom, run start, watched depth,
/// item bounds)` — mirrors `incremental::SpineRun`.
pub(crate) type SpineRecord = (usize, u32, usize, Vec<(u32, u32)>);

/// A sequence element's lazy-repetition spine (parsanol-ruby#641): the
/// resolved LazyRepetition body/bounds/tag plus the Named wrapper names
/// (outermost first) that wrap its value.
struct LazySpine {
    body: usize,
    min: usize,
    max: Option<usize>,
    tag: RepetitionTag,
    names: Vec<String>,
}

/// A one-byte ASCII class leaf (rs#1079): the merged bitmap of a `Re`
/// class or of an `Alternative` whose branches all resolve to one-byte
/// ASCII class `Re`s. The mask machine evaluates such an alternative as
/// one leaf (a bitmap membership test) and a `Repetition` whose body
/// resolves to one as a single bulk scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClassLeaf {
    /// ASCII membership bits: bit `b` of word `b / 64` = byte `b` allowed.
    pub(crate) ascii: [u64; 2],
}

impl ClassLeaf {
    #[inline]
    pub(crate) fn matches(&self, b: u8) -> bool {
        b < 128 && (self.ascii[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
    }
}

/// The constrained-decoding session's precomputed per-atom tables
/// (rs#1079). The session oracle builds them once at open time and hands
/// them to every per-step parser it constructs, so a step pays neither
/// the construction-time default (`StringShapeMemo::default()` allocated
/// an `Arc` the next setter immediately replaced) nor a per-dispatch
/// derivation of facts that never change within a session.
#[derive(Clone)]
pub(crate) struct SessionTables {
    /// The shared string-shape memo (see `share_string_span_rules`).
    pub string_span_rules: StringShapeMemo,
    /// The precomputed string-shape table (rs#1168 floor): the session
    /// oracle derives `string_shape::detect` for every Named rule's body
    /// once at open; a step reads the slot instead of locking the shared
    /// memo. `None` on parsers built without a session table.
    pub string_span_table: Option<StringSpanTable>,
    /// The precomputed `Re` classification (rs#1168 floor): the session
    /// oracle derives each `Re` atom's `CharacterPattern` / decoded
    /// Unicode class once at open. `None` on parsers built without a
    /// session table.
    pub re_class: Option<ReClassTable>,
    /// The per-atom fixed-regex analyses (rs#988).
    pub probe_fixed: std::sync::Arc<crate::portable::probe_regex::FixedTable>,
    /// The per-atom Entity-alias resolution: `alias[atom]` is the atom a
    /// probe parse dispatches instead of `atom` (the chain followed to
    /// its end, bounded exactly as the per-dispatch loop was).
    pub probe_alias: std::sync::Arc<Vec<u16>>,
    /// The per-atom dispatch policy (the OR of the [`PROBE_*`] flags): one
    /// byte replaces the five per-atom table probes on the dispatch path.
    pub probe_policy: std::sync::Arc<Vec<u8>>,
    /// The per-atom single-byte ASCII class leaves (rs#1079): a `Re`
    /// whose pattern is a one-byte ASCII class, or an `Alternative` whose
    /// branches all resolve to such classes (the merged bitmap). Built
    /// once by the session oracle; empty on parsers without the table.
    pub probe_class_leaf: std::sync::Arc<Vec<Option<ClassLeaf>>>,
    /// The grammar's per-atom analysis, and the diagnostics sentinels a
    /// construction defaults to (rs#1079): the session owns them and
    /// moves them into its persistent parser once at open time, so a step
    /// pays no refcount traffic for tables that never change within a
    /// session.
    pub dynamic_dependent: std::sync::Arc<Vec<bool>>,
    pub terminal_direct: std::sync::Arc<Vec<bool>>,
    pub state_write_dependent: std::sync::Arc<Vec<bool>>,
    pub capture_write_dependent: std::sync::Arc<Vec<bool>>,
    pub named_atoms: std::sync::Arc<std::collections::HashMap<String, usize>>,
    pub expected_labels: std::sync::Arc<Vec<String>>,
    pub ranked_failures: std::sync::Arc<Vec<(usize, Vec<String>)>>,
    pub empty_legacy_failure: LegacyFailure,
}

impl SessionTables {
    /// The tables a plain (non-session) construction would have built:
    /// the grammar's analysis, cloned once, and the empty diagnostics
    /// sentinels. The session oracle calls this once at open time.
    pub(crate) fn from_analysis(analysis: &std::sync::Arc<ParserAnalysis>) -> Self {
        Self {
            string_span_rules: StringShapeMemo::default(),
            string_span_table: None,
            re_class: None,
            probe_fixed: std::sync::Arc::new(Vec::new()),
            probe_alias: std::sync::Arc::new(Vec::new()),
            probe_policy: std::sync::Arc::new(Vec::new()),
            probe_class_leaf: std::sync::Arc::new(Vec::new()),
            dynamic_dependent: std::sync::Arc::clone(&analysis.dynamic_dependent),
            terminal_direct: std::sync::Arc::clone(&analysis.terminal_direct),
            state_write_dependent: std::sync::Arc::clone(&analysis.state_write_dependent),
            capture_write_dependent: std::sync::Arc::clone(&analysis.capture_write_dependent),
            named_atoms: std::sync::Arc::clone(&analysis.named_atoms),
            expected_labels: empty_labels_arc(),
            ranked_failures: empty_ranks_arc(),
            empty_legacy_failure: empty_legacy_failure(),
        }
    }
}

/// The atom is a `terminal_direct` terminal (a literal, or a regex with a
/// direct class path): evaluated without the memo.
pub(crate) const PROBE_TERMINAL_DIRECT: u8 = 1 << 0;
/// The atom skips memoization by grammar policy (`no_cache`).
pub(crate) const PROBE_NO_CACHE: u8 = 1 << 1;
/// The atom's outcome depends on the capture context (memo skipped).
pub(crate) const PROBE_DYNAMIC_DEPENDENT: u8 = 1 << 2;
/// The atom's `StateSet` writes must re-execute (memo skipped).
pub(crate) const PROBE_STATE_WRITE_DEPENDENT: u8 = 1 << 3;
/// The atom's capture writes must re-execute (memo skipped).
pub(crate) const PROBE_CAPTURE_WRITE_DEPENDENT: u8 = 1 << 4;
/// The atom is a merged single-byte ASCII class `Alternative` leaf
/// (rs#1079): the mask machine evaluates it as one bitmap test.
pub(crate) const PROBE_MERGED_CLASS: u8 = 1 << 5;

/// One pending continuation of the parse (rs#1210): the remainder of an
/// enclosing sequence, or an enclosing repetition's loop state, as seen
/// from inside the body. The stack of frames, outermost first, is the
/// exact continuation an `Atom::Viable` predicate probes.
#[derive(Clone, Copy, Debug)]
enum ContFrame {
    /// The rest of an enclosing sequence: parse `atoms[next..]` of the
    /// `Atom::Sequence` atom `atom_id`. `consume_all` is the sequence's
    /// own consume-all flag (its last element receives it).
    Seq {
        atom_id: u32,
        next: u32,
        consume_all: bool,
    },
    /// An enclosing repetition. `done` is the number of iterations
    /// completed BEFORE the body currently being derived: by the time
    /// the continuation reaches this frame the current body has
    /// completed, so `done + 1` iterations are done.
    Rep {
        body: u32,
        min: u32,
        max: Option<u32>,
        consume_all: bool,
        done: u32,
    },
}

/// Normalize a repetition iteration count for a continuation frame
/// (rs#1210): the probe only asks whether the loop may exit (this
/// iteration completes `min`) or take another iteration (fewer than
/// `max` have completed), so every count with the same exit/iterate
/// answer is the same continuation. Normalizing collapses the memo keys
/// of a loop's later iterations onto one frame.
/// The nesting cap of continuation probes (rs#1210): each probe's
/// continuation parse may itself reach a nested viability guard, so the
/// probe chain depth tracks the input length (one link per pending
/// guarded decision). The cap bounds the stack a pathological input can
/// demand; past it the probe accepts (the unguarded fallback reading),
/// and its truncated outcomes are never memoized (the outermost probe
/// drops the context-keyed caches when the cap was hit).
// wasm runs the derivation on the host's native stack (V8's default
// stack allows ~100 probe levels; the Node replay gate raises it with
// --stack-size). The cap matches the native release budget.
#[cfg(target_arch = "wasm32")]
const MAX_VIABLE_PROBE_DEPTH: u32 = 2048;
#[cfg(all(not(target_arch = "wasm32"), debug_assertions))]
const MAX_VIABLE_PROBE_DEPTH: u32 = 256;
#[cfg(all(not(target_arch = "wasm32"), not(debug_assertions)))]
const MAX_VIABLE_PROBE_DEPTH: u32 = 2048;

#[inline]
fn clamp_done(done: u32, min: u32, max: Option<u32>) -> u32 {
    let lo = min.saturating_sub(1);
    match max {
        None => done.min(lo),
        Some(m) => done.clamp(lo, m.saturating_sub(1).max(lo)),
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
fn cont_frame_hash(prev: u64, frame: &ContFrame) -> u64 {
    let (tag, a, b, c): (u64, u64, u64, u64) = match *frame {
        ContFrame::Seq {
            atom_id,
            next,
            consume_all,
        } => (1, atom_id as u64, next as u64, consume_all as u64),
        ContFrame::Rep {
            body,
            min,
            max,
            consume_all,
            done,
        } => (
            2,
            body as u64,
            ((min as u64) << 32) | max.unwrap_or(u32::MAX) as u64,
            ((done as u64) << 1) | consume_all as u64,
        ),
    };
    let mut h = prev ^ 0x9e37_79b9_7f4a_7c15;
    for v in [tag, a, b, c] {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The recursive-descent packrat engine: one grammar + one input,
/// memoized per (position, atom), producing arena-backed trees.
pub struct PortableParser<'a> {
    // ========================================================================
    // Grammar and Input (immutable)
    // ========================================================================
    /// The compiled grammar
    grammar: &'a Grammar,

    /// Input string (UTF-8)
    input: &'a str,

    /// Input as bytes (for fast indexing)
    input_bytes: &'a [u8],

    // Deepest-failure tracking for cause diagnostics: the furthest
    // position any terminal failed at, and the labels expected there.
    deepest_failure_pos: usize,
    has_failure: bool,
    expected_labels: std::sync::Arc<Vec<String>>,
    /// Shadow hash index over `expected_labels` (rs#498): the deepest-set
    /// dedup probe is a hash lookup; a rare hash hit falls back to the
    /// linear `same_label` verify, so the buffer contents and order are
    /// byte-identical to the linear-only path. Rebuilt lazily after any
    /// wholesale replacement (take/restore/clear/merge).
    expected_label_hashes: Option<Box<LabelHashes>>,
    /// Recovery (TODO.sota/1): the furthest position any successful
    /// atom match ended, tracked ONLY while `track_max_end` is on —
    /// the recovery pass sets it; normal parses pay nothing.
    track_max_end: bool,
    max_end_pos: usize,
    /// The furthest input byte the current derivation observed, as an
    /// exclusive end offset (rs#1253): the read frontier of the memo
    /// entries derived so far. A memo entry is only reusable across
    /// steps when its derivation read no byte past its own end
    /// position — the session retention's prune keeps entries with
    /// `end_pos < lcp`, and only a read extent `<= end_pos + 1` is
    /// guaranteed to lie strictly below that `lcp`. Without the gate
    /// a zero-width repetition success whose body failed further ahead
    /// (a `Maybe` whose body read past `end_pos`) survived a rewind and
    /// shadowed the real parse at the new prefix.
    ///
    /// The recursive walker scopes this per atom (save/restore in
    /// `try_atom_impl`); the frontier machine lets it accumulate
    /// monotonically over the step's parse (a sound over-approximation).
    read_reach: usize,
    probe: Option<Box<ProbeState>>,
    /// Outcome-only derivation (rs#1040): the parser runs the same
    /// derivation, memo and probe observations but builds no AST
    /// values — no tagged arrays, no named hash nodes, no capture
    /// scopes. Enabled only by the constrained-decoding session oracle
    /// for the pure-combinator grammars it certifies
    /// (`SessionOracle::leaf_certificate`): no value is read there.
    value_free: bool,
    /// rs#1105: the lexed token table for this parser's input,
    /// installed by the `Tokens` root wrapper (or lazily by the first
    /// `Token` atom). `None` on every grammar without a token layer —
    /// the layer costs nothing when it is not used.
    token_table: Option<Box<super::token_layer::TokenTable>>,
    /// rs#1105: set on the scratch parser the lex pass itself runs: a
    /// `Token`/`Tokens` atom inside a token rule body is an invalid
    /// grammar, not a recursive lex.
    token_lexing: bool,
    /// Partial-tree recovery (TODO.sota/1 R1.5): the deepest repetition
    /// prefix matched before a failure, stashed ONLY while
    /// `collect_partial` is on (recovery passes). `(end_pos, items,
    /// tag)` — the root-shape wrapping happens at the artifact layer.
    collect_partial: bool,
    partial_stash: Option<(usize, Vec<AstNode>, RepetitionTag)>,
    /// C4: ranked failures — up to MAX_RANKED_FAILURES distinct
    /// (position, labels) pairs, deepest first.
    ranked_failures: std::sync::Arc<Vec<(usize, Vec<String>)>>,
    /// Reuse the empty snapshot across frames without allocating empty Arcs.
    empty_legacy_failure: LegacyFailure,
    /// Scratch buffer for building literal failure labels.
    label_buf: String,
    /// The pending diagnostics store (rs#498): live only under
    /// `DiagnosticsPolicy::Pending`; the legacy fields above stay
    /// untouched during the parse and materialize at parse end.
    pending_failure: pending::PendingFailure,
    /// Rule-name table by atom id (rs#1010): `Some` only on PARG
    /// artifact parses whose rule map was verified. Absent on bare
    /// portable grammars; rule-path tracking then stays off (zero cost).
    rule_names: Option<std::sync::Arc<Vec<Option<String>>>>,
    /// Active rule path (rule root atom ids, outermost-first) while
    /// `rule_names` is installed. Push/pop happens at `Atom::Entity`.
    rule_stack: Vec<usize>,
    /// Snapshot of `rule_stack` when the deepest failure was recorded.
    deepest_rule_path: Vec<usize>,
    /// Snapshot for the explicit `FailureReporter::Deepest` surface.
    reporter_rule_path: Vec<usize>,

    // ========================================================================
    // Output (mutable)
    // ========================================================================
    /// AST arena for allocating nodes
    arena: &'a mut AstArena,

    /// Packrat cache for memoization (inlined node data)
    cache: DenseCache,
    /// Explicit legacy policy; strict remains the default.
    compatibility: ParserCompatibility,
    /// Failure-diagnostics storage policy (rs#498); legacy by default.
    diagnostics_policy: DiagnosticsPolicy,
    failure_reporter: FailureReporter,
    /// The deferred label pass (#836): during the parse only the deepest
    /// failure POSITION is tracked (an integer compare per failed
    /// attempt); the labels, ranks and the recovery stash are collected
    /// by `collect_failure_surface` when the root fails. A successful
    /// parse never renders a failure, and the bookkeeping measured at
    /// ~15% of a 3MB corpus parse. A grammar carrying dynamic callbacks
    /// keeps the collecting pass (a callback is user code and may be
    /// stateful: a second derivation need not be idempotent).
    defer_labels: bool,
    /// The construction gate alone (grammar, retained cache): whether this
    /// parser MAY defer. `defer_labels` is this gate AND the process
    /// default; the setter below can only switch deferral off.
    deferrable: bool,
    // Reporter state belongs to the whole reporting pass, independently of
    // causal application frames and raw memo outcomes. Ruby Deepest#succ is
    // a no-op: successful speculative applications do not rewind this state.
    reporter_failure: pending::PendingFailure,
    /// Explicit executable-grammar policy; public Atom shape stays unchanged.
    ascii_state_match_atoms: Vec<bool>,
    /// Eager legacy memo retained for this parser's lifetime. Recycling a
    /// prefix entry can change legacy ordered-choice results, so these
    /// entries use the parser's resource governor rather than eviction.
    legacy_cache: std::collections::HashMap<(usize, usize), LegacyCacheEntry>,
    /// Exact source-compiler-witnessed memo identity per atom; absent unless
    /// the PARG adapter verified the compiled graph matches the artifact.
    legacy_memo_identity: Vec<usize>,
    legacy_diagnostic_bytes: usize,

    // ========================================================================
    // Resource Management (delegated)
    // ========================================================================
    /// Resource governor - manages all limits via composition
    governor: ResourceGovernor,

    // ========================================================================
    // Capture State
    // ========================================================================
    /// Capture state for named captures
    capture_state: CaptureState,
    /// Memo for dynamic-dependent atoms (rs#174): the dense cache
    /// skips these (capture-context dependence, GH-76), which left
    /// dynamic-heavy grammars — coradoc tables — fully un-memoized and
    /// catastrophically backtracking. Keyed by the capture-state
    /// version: entries never replay across an observable capture
    /// change, which is the soundness the dense-cache skip existed
    /// for.
    dyn_cache: std::collections::HashMap<(u32, u16, u64, bool), CacheEntry>,
    /// Incremental splice support (rs#258): when set to `(atom_id, pos)`,
    /// the general repetition loop over that atom from that start
    /// position records each iteration's `(start, end)` into
    /// `spine_trace`. The retained session reads the trace after a
    /// parse — repetition-body memo entries cannot serve this, because
    /// outcomes spanning a trivia drain are never stored.
    pub(crate) spine_watch: Option<(usize, usize)>,
    /// The leaf-recording surface (the token-width splice's data
    /// channel, #796): armed during watched spine items' derivations,
    /// every terminal match (an InputRef-valued success) lands in
    /// `leaf_trace`; the item's completion captures the slice into
    /// the session's per-item leaf runs (relative to the item start,
    /// so item shifts never touch the records).
    pub(crate) leaf_watch: bool,
    /// The session's failed-attempt read extents (token-width fast
    /// path, stage 3, `portable::read_marks`): the incremental parser
    /// hands it in for each parse and takes it back after. Recording
    /// costs a few byte writes per failed terminal.
    pub(crate) read_marks: Option<ReadMarks>,
    /// The active repetition-body iterations being derived: `(body
    /// atom, iteration start position)`. A failed terminal whose read
    /// begins at the iteration start records its mark as explained by
    /// that body (the boundary splice's U check re-simulates the body).
    pub(crate) rep_body_attempts: Vec<(usize, usize)>,
    pub(crate) leaf_trace: Vec<(u16, u32, u32)>,
    /// Per watched-body, per-item leaf slices (parallel to
    /// `spine_frames`): each iteration's success captures the leaves
    /// recorded since the previous iteration. The session drains
    /// these into its per-item relative leaf runs.
    pub(crate) leaf_frames: Vec<Vec<Vec<LeafRecordItem>>>,
    pub(crate) leaf_records: Vec<LeafRecord>,
    /// Each open leaf frame's trace mark (parallel to `leaf_frames`):
    /// an iteration captures from ITS OWN frame's mark, so a nested
    /// watched repetition's capture never cuts the enclosing item's
    /// frame short of the nested leaves.
    leaf_marks: Vec<usize>,
    pub(crate) spine_trace: Vec<(u32, u32)>,
    /// Spine bodies whose EVERY unbounded run records its iteration
    /// bounds (rs#542 multi-level): `(atom_id, run_start, depth, items)`.
    /// Depth 1 = a top-level run (the path-splice's chain); deeper
    /// frames = nested lists the splice can bridge at instead of
    /// re-parsing the whole enclosing member. Cleared at each
    /// top-level parse start.
    pub(crate) spine_watch_bodies: Vec<usize>,
    pub(crate) spine_frames: Vec<Vec<(u32, u32)>>,
    pub(crate) spine_records: Vec<SpineRecord>,
    /// Injected-trivia nesting depth (rs#172): failures inside trivia
    /// atoms are not recorded.
    trivia_depth: u32,
    /// Captured skip trivia awaiting attachment (parsanol-ruby#152):
    /// comment-shaped units recorded by `Atom::TriviaCapture`; the
    /// next successful Named capture drains and attaches them under
    /// `comments:`. Backtracking restores the drained prefix on
    /// failure (parse_named snapshots before trying).
    pending_trivia: Vec<(String, String, u32)>,
    /// A trivia drain happened during the in-flight parse span
    /// (mark_cache_unsafe parity): a replayed memo entry would carry
    /// the attached comments while the pending channel refills, and
    /// the same unit would attach twice (expressir keyword
    /// alternatives + the schemaBody retry). Outcomes spanning a
    /// drain are not stored.
    trivia_drained: bool,
    /// The string-shape memo (rs#574 option A): per named-rule body,
    /// the whole-string spec when the rule is quote-delimited. Shared
    /// with the incremental session, whose per-edit parsers would
    /// otherwise each pay the detector's ~17 us on their first string
    /// (the detection is a property of the immutable grammar).
    string_span_rules: StringShapeMemo,
    /// The session's precomputed string-shape table (rs#1168 floor):
    /// when present, `string_span_spec_for` reads it instead of the
    /// shared lazy memo. `None` on parsers built outside a session.
    string_span_table: Option<StringSpanTable>,
    /// The session's precomputed regex fast-path classification
    /// (rs#1168 floor): when present, `parse_re` reads the atom's
    /// `CharacterPattern` / decoded class by index instead of hashing
    /// the pattern string in the shared lookup maps per evaluation.
    /// `None` on parsers built outside a session.
    re_class: Option<ReClassTable>,
    /// The internd tag indexes (the VM's tag_seq pattern): the hot
    /// tag-store path otherwise SipHashes the tag string per array
    /// (the profile's find_interned_string_with_offset frame — the
    /// :sequence/:repetition stores fire per iteration/element).
    tag_sequence_idx: Option<u32>,
    tag_repetition_idx: Option<u32>,
    tag_maybe_idx: Option<u32>,
    /// Dynamic dispatch outcome replay (rs#174): outer backtracking
    /// re-invokes the same dispatch at the same position with the same
    /// captures; each re-invocation re-parsed its fragment with a fresh
    /// empty-memo parser. Keyed by (callback, position, capture-state
    /// version); `None` caches a failed dispatch.
    dynamic_outcomes: std::collections::HashMap<(u64, usize, u64), Option<(usize, AstNode)>>,

    /// Enable arena rollback on failed alternatives.
    /// This is set when the cache is effectively empty (no memoization),
    /// allowing safe cleanup of garbage from failed parse branches.
    rollback_on_failure: bool,
    /// Restore the constructor's arena rollback policy on a mode switch.
    strict_rollback_on_failure: bool,

    dbg_depth: u64,
    max_call_depth: u64,
    call_depth_limit_hit: bool,

    /// Where this parser's derivations run their recursion (#905):
    /// the caller's policy, resolved against the target by
    /// [`StackDispatch`].
    stack_dispatch: StackDispatch,
    /// The grammar carries no `Atom::Dynamic`: its derivation may
    /// leave the caller's thread for the worker stack. A host callback
    /// is thread-affine and keeps the caller's stack whatever the
    /// policy says.
    host_callback_free: bool,

    /// Per-atom dynamic dependence (empty when the grammar has no
    /// Dynamic atoms): memoization is skipped for these atoms. Shared
    /// from the grammar's cached [`crate::portable::grammar::ParserAnalysis`].
    dynamic_dependent: std::sync::Arc<Vec<bool>>,

    /// Per-atom flag: a pure terminal (literal, or a regex that takes a
    /// direct class path) that Strict mode evaluates directly instead of
    /// through the memo. See `ParserAnalysis`.
    terminal_direct: std::sync::Arc<Vec<bool>>,

    /// Per-atom ancestry of StateSet writes (parsanol-ruby#185): a
    /// dyn-cache replay re-derives the VALUE but skips the slot
    /// write, so a later reader sees a stale slot. These atoms
    /// bypass the dyn cache entirely.
    state_write_dependent: std::sync::Arc<Vec<bool>>,

    /// Capture-writing atoms and ancestors whose writes escape their
    /// boundary. Re-execute these effects while pure children and
    /// capture-isolating scopes retain their ordinary memoization.
    capture_write_dependent: std::sync::Arc<Vec<bool>>,

    /// Rule-name index for state dispatch (parsanol-ruby#129):
    /// StateSwitch arms reference rules by name; the wire inlines
    /// rule bodies, so the resolution target is the Named atom
    /// carrying the rule's name.
    named_atoms: std::sync::Arc<std::collections::HashMap<String, usize>>,

    /// Per-atom fixed-regex probe analyses (rs#988), shared from the
    /// session oracle: a probe parse classifies a regex terminal by the
    /// atom's entry with no pattern-string hash lookup. `None` on parsers
    /// without the table (they fall back to the thread-local cache).
    probe_fixed: Option<std::sync::Arc<crate::portable::probe_regex::FixedTable>>,

    /// The session's precomputed Entity-alias resolution (rs#1079): a
    /// probe parse resolves an `Entity` chain by one index instead of a
    /// per-dispatch walk. `None` on parsers without the table.
    probe_alias: Option<std::sync::Arc<Vec<u16>>>,

    /// The session's precomputed per-atom dispatch policy (rs#1079): the
    /// five per-atom table probes of the dispatch path as one byte.
    /// `None` on parsers without the table.
    probe_policy: Option<std::sync::Arc<Vec<u8>>>,

    /// The session's precomputed single-byte ASCII class leaves
    /// (rs#1079): a `Re` class or a merged class `Alternative` bitmap.
    /// `None` on parsers without the table.
    probe_class_leaf: Option<std::sync::Arc<Vec<Option<ClassLeaf>>>>,

    /// Stable arena backing snapshot-marked cache entries (incremental
    /// reparsing, TODO.perf/4). Hits on snapshot entries adopt their
    /// node data into the live arena.
    snapshot_arena: Option<&'a AstArena>,

    /// Snapshot-marked cache entries whose node data already lives in
    /// the live arena itself (the session-owned persistent arena of
    /// `IncrementalParser::parse_*_retained`, TODO.perf/9). Hits skip
    /// adoption: pool indices are valid as-is.
    snapshots_in_live: bool,

    /// Per-atom dispatch counts (parsanol-rs#100 item 2): None until
    /// `enable_profiling`, then one counter per atom.
    dispatch_counts: Option<Box<[u64]>>,
    /// The derivation-ns accumulator + its arm (diagnostics only).
    prof_derive_ns: u64,
    prof_calls: u64,
    prof_on: bool,

    /// Reference mode (TODO.sota/8 B1): the plain recursive relation —
    /// no memo traffic, no fused scans, no terminal fast paths. A
    /// reference parse MUST agree with the default walker (E1:
    /// memoization and compilation are unobservable), which is what
    /// makes it an independent differential path. Off by default; when
    /// off it costs one predictable branch per atom dispatch.
    reference: bool,

    /// The grammar contains an `Atom::LazyRepetition` (parsanol-ruby#641):
    /// gates the per-sequence lazy-spine scan on the hot path.
    has_lazy_rep: bool,

    /// The grammar contains an `Atom::Viable` (rs#1210): gates the
    /// continuation-frame bookkeeping and the context-keyed memo table.
    has_viable: bool,

    /// Atoms whose subtree reaches an `Atom::Viable` (rs#1210): their
    /// outcome depends on the continuation frames, so they are memoized
    /// under the frames fingerprint (never the plain dense cache).
    viable_dependent: std::sync::Arc<Vec<bool>>,

    /// The active continuation frames (rs#1210), outermost first: the
    /// pending tail of every enclosing sequence and repetition while a
    /// grammar carries `Atom::Viable`. Empty on every other grammar.
    cont_frames: Vec<ContFrame>,

    /// The rolling fingerprint of `cont_frames` (parallel LIFO stack) —
    /// the context key of the viable memo table.
    cont_hashes: Vec<u64>,

    /// Whether the current root application demands full input
    /// consumption (the `parse()` contract) — the end of the continuation
    /// chain (rs#1210).
    root_consume_all: bool,

    /// Memo for viable-dependent atoms (rs#1210): keyed by
    /// (position, atom, continuation-frames fingerprint, consume_all).
    viable_cache: std::collections::HashMap<(u32, u16, u64, bool), CacheEntry>,

    /// Memo for the continuation probes themselves (rs#1210): keyed by
    /// (position, continuation-frames fingerprint, capture signature).
    /// A probe is a pure function of the continuation it asks about, so
    /// the nested probes a probe's own continuation parse triggers replay
    /// from here instead of re-deriving the same suffix.
    probe_memo: std::collections::HashMap<(u32, u64, u64), bool>,

    /// The probe keys currently being derived (rs#1210): a probe that
    /// re-enters its own key is a zero-width continuation cycle and
    /// accepts (the coinductive reading).
    probe_active: std::collections::HashSet<(u32, u64, u64)>,

    /// Nonzero while a continuation probe's speculative continuation
    /// parse runs (rs#1210): for a capture-inert grammar the nested
    /// sequences and repetitions elide their capture scopes inside a
    /// probe, so a probe chain that walks the rest of the input cannot
    /// exhaust `MAX_SCOPE_DEPTH`.
    probe_depth: u32,

    /// The grammar observes the capture store during matching (a
    /// `Dynamic`/state reader or comment-attaching trivia, rs#1210):
    /// capture scopes stay exact inside a continuation probe.
    capture_sensitive: bool,

    /// A probe hit `MAX_VIABLE_PROBE_DEPTH` during the current outermost
    /// probe (rs#1210): the probe's memoized side results are discarded
    /// when the outermost probe returns.
    probe_capped: bool,

    /// The compiled front door (rs#1081, rs#1176): armed on every plain
    /// constructor (`new`/`with_limits` are served, and so is the
    /// artifact lane's `with_analysis` — its shared analysis only
    /// supplies the walker's precomputed tables, which the VM does not
    /// read; every surface that can make the VM observe a different
    /// contract is checked in `vm_front_door_eligible`). Retained-cache
    /// and reference constructors (the session oracle, the incremental
    /// session, `new_reference`) stay off the door.
    vm_front_door: bool,

    /// True while `cache` is the small placeholder built because the
    /// grammar's compiled program is already cached (rs#1100): replaced
    /// by the walker's real `for_input` cache the moment the walker
    /// runs (`ensure_walker_cache`).
    vm_front_door_placeholder: bool,

    /// The front-door cache key `(content fingerprint, static-grammar)`
    /// precomputed by a decoded entry (rs#1209): a parse then pays
    /// neither the O(grammar) fingerprint hash nor the static scan.
    /// `None` on constructors that compute the key on demand.
    vm_front_door_key: Option<(u64, bool)>,

    /// Event counters (feature `perf-counters`; absent otherwise).
    #[cfg(feature = "perf-counters")]
    perf: PerfCounters,
}

/// Count one engine event; compiles to nothing without `perf-counters`.
macro_rules! perf_count {
    ($self:ident . $field:ident) => {
        #[cfg(feature = "perf-counters")]
        {
            $self.perf.$field += 1;
        }
    };
}

/// Per-event counters for finding where parse instructions go.
#[cfg(feature = "perf-counters")]
#[derive(Debug, Default, Clone)]
#[allow(missing_docs)]
pub struct PerfCounters {
    pub dispatch: u64,
    pub dispatch_str: u64,
    pub dispatch_re: u64,
    pub dispatch_seq: u64,
    pub dispatch_alt: u64,
    pub dispatch_rep: u64,
    pub dispatch_look: u64,
    pub dispatch_other: u64,
    pub cache_lookup: u64,
    pub cache_hit_ok: u64,
    pub cache_hit_fail: u64,
    pub cache_insert_ok: u64,
    pub cache_insert_fail: u64,
    pub uncached_direct: u64,
    pub note_failure: u64,
    pub scope_push: u64,
}

/// Shadow hash index for the deepest failure set (rs#498). The
/// dedup probe is a hash lookup; a rare hash hit falls back to the
/// linear `same_label` verify over the real buffer, so behavior is
/// byte-identical to the linear-only scan while the per-parse
/// dedup-scan iterations collapse to hash lookups. A 64-bit FNV-1a
/// collision only forces the linear verify — it can never drop a
/// distinct label or keep a duplicate.
#[derive(Default)]
struct LabelHashes {
    set: std::collections::HashSet<u64>,
}

impl LabelHashes {
    fn insert(&mut self, label: &str) {
        self.set.insert(Self::hash(label));
    }

    fn contains(&self, label: &str) -> bool {
        self.set.contains(&Self::hash(label))
    }

    fn hash(label: &str) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in label.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
}

/// The internd tag kinds (the cached-store dispatch).
#[derive(Clone, Copy)]
enum TagKind {
    Sequence,
    Repetition,
    Maybe,
}

/// The shared string-shape memo: atom -> its whole-string spec (None
/// once detected as not a string shape).
pub(crate) type StringShapeMemo = std::sync::Arc<
    std::sync::Mutex<
        std::collections::HashMap<
            usize,
            Option<std::sync::Arc<crate::portable::string_shape::StringSpanSpec>>,
        >,
    >,
>;

/// The precomputed string-shape table (rs#1168 floor): `table[atom]` is
/// the whole-string spec `string_shape::detect` derives for the atom —
/// a property of the immutable grammar — computed once by the session
/// oracle. A Named dispatch reads the slot instead of locking the shared
/// memo and hashing the atom id, and a cold session pays no detection on
/// its first string.
pub(crate) type StringSpanTable =
    std::sync::Arc<Vec<Option<std::sync::Arc<crate::portable::string_shape::StringSpanSpec>>>>;

/// The per-`Re`-atom fast-path classification (rs#1168 floor): the
/// `CharacterPattern` or decoded Unicode class `parse_re` would derive
/// from the pattern string, derived once by the session oracle. It also
/// carries the class's ASCII membership bitmap and non-ASCII flag: the
/// probe's EOF observation of a class sampled all 128 ASCII bytes on
/// every `Re` evaluation at the input end of a frontier parse, and both
/// are properties of the immutable pattern, so the session table
/// precomputes them once.
#[derive(Clone)]
pub(crate) struct ReClass {
    pub(crate) kind: ReClassKind,
    /// ASCII membership bits: bit `b` = byte `b` matches the class.
    pub(crate) ascii: [u64; 2],
    /// Whether the class can match a non-ASCII character (the probe's
    /// conservative `frontier_all`).
    pub(crate) non_ascii: bool,
}

/// The fast-path kind of a classified `Re` pattern.
#[derive(Clone)]
pub(crate) enum ReClassKind {
    Pattern(crate::portable::char_class::CharacterPattern),
    Ranges(std::sync::Arc<crate::portable::char_class::CharRanges>),
}

impl ReClass {
    /// Classify one pattern exactly as `parse_re` would: a known
    /// `CharacterPattern` first, else a decoded single Unicode class.
    /// `None` when it is neither.
    pub(crate) fn classify(pattern: &str) -> Option<Self> {
        if let Some(cp) = crate::portable::char_class::CharacterPattern::from_pattern(pattern) {
            let mut ascii = [0u64; 2];
            for b in 0u8..128 {
                if cp.matches(b) {
                    ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
                }
            }
            let non_ascii = matches!(
                cp,
                crate::portable::char_class::CharacterPattern::Any
                    | crate::portable::char_class::CharacterPattern::NonDigit
                    | crate::portable::char_class::CharacterPattern::NonSpace
                    | crate::portable::char_class::CharacterPattern::NonWord
            );
            return Some(ReClass {
                kind: ReClassKind::Pattern(cp),
                ascii,
                non_ascii,
            });
        }
        let ranges = crate::portable::regex_cache::get_or_decode_class(pattern)?;
        let mut ascii = [0u64; 2];
        for (b, &on) in ranges.ascii_bitmap().iter().enumerate() {
            if on {
                ascii[b >> 6] |= 1u64 << (b & 63);
            }
        }
        let non_ascii = ranges.has_non_ascii();
        Some(ReClass {
            kind: ReClassKind::Ranges(ranges),
            ascii,
            non_ascii,
        })
    }
}

/// The session's precomputed `Re` classification table, indexed by atom.
pub(crate) type ReClassTable = std::sync::Arc<Vec<Option<ReClass>>>;

/// #847: the process default of the deferred failure labels. A consumer
/// that parses mostly-INVALID input (an editor re-parsing a broken
/// document on every keystroke, a linter over broken sources) pays two
/// derivations for every failure under the deferral; it can keep the
/// single collecting pass with `PARG_DEFER_LABELS=0` (or `false`, `off`,
/// `no`) -- the only knob every runtime can set without new bindings.
/// Read once per process.
fn deferred_failure_labels_default() -> bool {
    static DEFAULT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEFAULT.get_or_init(|| defer_switch_is_on(std::env::var_os("PARG_DEFER_LABELS").as_deref()))
}

/// The switch's value semantics, split out so a test can drive it
/// without touching the process environment (which is global).
fn defer_switch_is_on(value: Option<&std::ffi::OsStr>) -> bool {
    !value.is_some_and(|raw| {
        matches!(
            raw.to_string_lossy().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// One construction-time pass over the atoms for the two facts the
/// recursion needs: whether failure-label deferral applies (no
/// dynamic-callback or ASCII state-match atom anywhere), and whether
/// the grammar is free of host callbacks — the one atom kind whose
/// derivation cannot leave the caller's own thread (the
/// [`stack`] module docs).
fn atom_recursion_facts(grammar: &Grammar) -> (bool, bool) {
    let mut deferrable = true;
    let mut host_callback_free = true;
    for atom in &grammar.atoms {
        match atom {
            Atom::Dynamic { .. } => {
                deferrable = false;
                host_callback_free = false;
            }
            Atom::StateMatch { .. }
            | Atom::StatePop { .. }
            | Atom::StatePeek { .. }
            | Atom::StateShift { .. }
            | Atom::StateCount { .. }
            | Atom::StateEq { .. }
            | Atom::StateMapMatch { .. }
            | Atom::StateMapEq { .. }
            | Atom::StateSwitchCond { .. } => deferrable = false,
            _ => {}
        }
    }
    (deferrable, host_callback_free)
}

/// Per-grammar constructor facts (rs#1040): pure functions of the atom
/// list that a long-lived owner (the constrained-decoding session
/// oracle, a decoded PARG entry) computes once and hands to
/// [`PortableParser::new_with_cache_in_place_and_analysis_and_facts`] /
/// [`PortableParser::with_analysis_and_facts`], saving the O(atoms)
/// scans — and, for the front door, the O(grammar) content fingerprint —
/// from every per-parse construction (rs#1209).
#[derive(Clone, Copy, Debug)]
pub(crate) struct GrammarFacts {
    pub has_lazy_rep: bool,
    pub has_viable: bool,
    pub defer_safe: bool,
    pub host_callback_free: bool,
    /// The VM front door's cache key: the grammar's content fingerprint
    /// (`Hash` over every atom and the root) and whether the grammar is
    /// static (no host-callback or state atoms).
    pub vm_fingerprint: u64,
    pub vm_static: bool,
}

impl GrammarFacts {
    pub(crate) fn compute(grammar: &Grammar) -> Self {
        let (defer_safe, host_callback_free) = atom_recursion_facts(grammar);
        let has_lazy_rep = grammar
            .atoms
            .iter()
            .any(|a| matches!(a, Atom::LazyRepetition { .. }));
        let vm_static = vm_front_door::is_static_grammar(grammar);
        let vm_fingerprint = vm_front_door::grammar_fingerprint(grammar);
        let has_viable = grammar
            .atoms
            .iter()
            .any(|a| matches!(a, Atom::Viable { .. }));
        Self {
            has_lazy_rep,
            has_viable,
            defer_safe,
            host_callback_free,
            vm_fingerprint,
            vm_static,
        }
    }
}

/// The stack/queue operation a `StatePop`/`StatePeek`/`StateShift`
/// atom performs (#994).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StackOp {
    /// Match and remove the most recently pushed value (stack top).
    Pop,
    /// Match the most recently pushed value without removing it.
    Peek,
    /// Match and remove the oldest pushed value (FIFO queue front).
    Shift,
}

/// The value a conditional switch evaluates against (#644).
#[derive(Debug, Clone, PartialEq, Eq)]
enum StateCondBase {
    /// Slot absent / map key absent
    Absent,
    /// Scalar text or map entry text
    Text(String),
    /// Counter value
    Int(i64),
}

/// One side of a condition comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StateCondValue {
    /// Text value
    Text(String),
    /// Integer value
    Int(i64),
}

impl PortableParser<'static> {
    /// Run one session step's parse with `input` installed as this
    /// persistent parser's input (rs#1168). `input` shadows `self.input`
    /// and `self.input_bytes` for the duration of `run` only: both are
    /// restored to the empty static string before returning, so a parser
    /// at rest never holds a borrow of a caller's buffer.
    ///
    /// # Soundness
    ///
    /// Only sound on a parser whose `'static` references are genuinely
    /// valid for the rest of its life (built by `new_persistent_session`
    /// and owned by its `SessionOracle`), and with a `run` that parses
    /// and does not move the input reference out of the parser.
    #[inline]
    pub(crate) fn with_step_input<R>(
        &mut self,
        input: &str,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        // SAFETY: `self` is a `PortableParser<'static>` owned by the
        // session; `input` outlives this call (the caller's borrow), the
        // reference is overwritten back to the `'static` empty string
        // before returning, and `run` only reads it during the parse.
        let input: &'static str = unsafe { std::mem::transmute::<&str, &'static str>(input) };
        self.input = input;
        self.input_bytes = input.as_bytes();
        let out = run(self);
        self.input = "";
        self.input_bytes = &[];
        out
    }
}

impl<'a> PortableParser<'a> {
    /// Create a new parser with default security limits
    #[inline]
    pub fn new(grammar: &'a Grammar, input: &'a str, arena: &'a mut AstArena) -> Self {
        if !super::dynamic::in_dynamic_dispatch() && super::dynamic::needs_parse_state(grammar) {
            super::dynamic::begin_parse(input);
        }
        Self::with_limits(
            grammar,
            input,
            arena,
            DEFAULT_MAX_INPUT_SIZE,
            DEFAULT_MAX_RECURSION_DEPTH,
        )
    }

    /// Create a parser in reference mode (TODO.sota/8 B1): the plain
    /// recursive relation with every unobservable optimization removed —
    /// no memo tables, no fused repetition scans, no terminal fast
    /// paths. Deliberately slower than `new`; the corpus replay and the
    /// differential fuzz arbitrate engine behavior against it.
    #[inline]
    pub fn new_reference(grammar: &'a Grammar, input: &'a str, arena: &'a mut AstArena) -> Self {
        if !super::dynamic::in_dynamic_dispatch() && super::dynamic::needs_parse_state(grammar) {
            super::dynamic::begin_parse(input);
        }
        // A one-entry cache: nothing is ever stored (the reference gate
        // returns before the cache), but `is_empty` sets the arena
        // rollback flag, which keeps failed branches from leaking
        // arena data.
        let mut parser = Self::with_cache_impl(
            grammar,
            input,
            arena,
            DenseCache::new(1),
            None,
            false,
            None,
            None,
        );
        parser.reference = true;
        parser
    }

    /// Create a new parser with a pre-existing cache
    #[inline]
    pub fn new_with_cache(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
    ) -> Self {
        Self::new_with_cache_and_snap(grammar, input, arena, cache, None)
    }

    /// Create a parser with a pre-existing cache whose snapshot-marked
    /// entries are backed by `snapshot_arena` (incremental reparsing,
    /// TODO.perf/4): hits on those entries adopt their node data into
    /// the live arena.
    #[inline]
    pub fn new_with_cache_and_snap(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
        snapshot_arena: Option<&'a AstArena>,
    ) -> Self {
        Self::with_cache_impl(
            grammar,
            input,
            arena,
            cache,
            snapshot_arena,
            false,
            None,
            None,
        )
    }

    /// The session-owned variant with the precomputed analysis (see
    /// `new_with_cache_in_place_and_analysis`).
    #[inline]
    pub fn new_with_cache_snap_and_analysis(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
        snapshot_arena: Option<&'a AstArena>,
        analysis: &std::sync::Arc<ParserAnalysis>,
    ) -> Self {
        Self::with_cache_impl(
            grammar,
            input,
            arena,
            cache,
            snapshot_arena,
            false,
            Some(analysis),
            None,
        )
        .session_rollback_off()
    }

    /// Create a parser whose snapshot-marked cache entries reference
    /// node data in `arena` ITSELF — the session-owned persistent
    /// output arena of `IncrementalParser::parse_*_retained`
    /// (TODO.perf/9). Hits on those entries replay the cached node
    /// as-is: the indices stayed valid across parses, so the
    /// adoption copy (and the reason TODO.perf/4 retention kept only
    /// arena-free terminals) disappears.
    #[inline]
    pub fn new_with_cache_in_place(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
    ) -> Self {
        Self::with_cache_impl(grammar, input, arena, cache, None, true, None, None)
            .session_rollback_off()
    }

    /// The session-owned variant (rs#528's splice diet): the caller
    /// supplies the PRECOMPUTED analysis so an incremental session
    /// computes it once instead of per edit (the per-edit
    /// `ParserAnalysis::compute` was the parser-construction fifth of
    /// the splice's fixed overhead).
    #[inline]
    pub fn new_with_cache_in_place_and_analysis(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
        analysis: &std::sync::Arc<ParserAnalysis>,
    ) -> Self {
        Self::with_cache_impl(
            grammar,
            input,
            arena,
            cache,
            None,
            true,
            Some(analysis),
            None,
        )
        .session_rollback_off()
    }

    /// A session parser memoizes into its cache across parses: the
    /// parse_fresh failure rollback is wrong for it. A rollback bumps
    /// the arena generation, which invalidates every memo entry that
    /// points into the rolled-back pool range — and on the session's
    /// first parse the fresh cache is still empty, so the
    /// `cache.is_empty()` heuristic would switch the rollback on and
    /// the walker's backtracking would re-derive its own memo (20-48 s
    /// on the 398 KB `geometric_model_schema` against 0.7-0.8 s for
    /// the plain walker — expressir-rs#254).
    #[inline]
    fn session_rollback_off(mut self) -> Self {
        self.rollback_on_failure = false;
        self.strict_rollback_on_failure = false;
        self
    }

    /// The constrained-decoding session's PERSISTENT parser (rs#1168): one
    /// parser value lives for the session's whole lifetime, so a step
    /// neither constructs nor drops the multi-kilobyte parser state. The
    /// session oracle installs each step's input with `with_step_input`,
    /// resets the per-parse fields with `begin_session_step`, and keeps
    /// the memo cache and the precomputed tables in place across steps —
    /// everything a fresh per-step construction would have produced.
    ///
    /// `grammar` and `arena` are `'static` because the session owns both
    /// for longer than the parser: the grammar's `Arc` is declared after
    /// the parser field (so it drops after the parser), and the arena is
    /// a `Box::into_raw` allocation reclaimed after the parser drops.
    #[inline]
    pub(crate) fn new_persistent_session(
        grammar: &'static Grammar,
        arena: &'static mut AstArena,
        cache: DenseCache,
        facts: GrammarFacts,
        tables: SessionTables,
    ) -> Self {
        Self::with_cache_impl_tables(
            grammar,
            "",
            arena,
            cache,
            None,
            true,
            None,
            Some(facts),
            Some(tables),
        )
    }

    /// Start one constrained-decoding session step on a persistent parser
    /// (rs#1168): reset every per-parse field a fresh construction would
    /// start with — keeping the memo cache, the arena, the precomputed
    /// tables, the value-free / policy / limit configuration and the
    /// probe box allocation — and install the step's probe state.
    ///
    /// The probe state matches the per-step construction's
    /// `probe_box_state` + `set_probe_state_boxed` pair: a fresh
    /// `ProbeState` in the reused box, `track_max_end` on, `defer_labels`
    /// off; the two policy flags are the caller's (`skip_eof_dependent`
    /// for the memoized partial resume, `retain_definitive_failures` for
    /// the pure-combinator retention).
    pub(crate) fn begin_session_step(
        &mut self,
        boundary: usize,
        collect_frontier: bool,
        skip_eof_dependent: bool,
        retain_definitive_failures: bool,
    ) {
        // Diagnostics: the fresh construction's empty sentinels (a
        // materialized failure surface is dropped here, exactly where the
        // per-step parser's drop used to drop it).
        self.expected_labels = empty_labels_arc();
        self.ranked_failures = empty_ranks_arc();
        self.empty_legacy_failure = empty_legacy_failure();
        self.expected_label_hashes = None;
        self.deepest_failure_pos = 0;
        self.has_failure = false;
        self.pending_failure = pending::PendingFailure::default();
        self.reporter_failure = pending::PendingFailure::default();
        self.rule_names = None;
        self.rule_stack.clear();
        self.deepest_rule_path.clear();
        self.reporter_rule_path.clear();

        // Recovery / probe / watch state.
        self.track_max_end = true;
        self.max_end_pos = 0;
        self.read_reach = 0;
        self.collect_partial = false;
        self.partial_stash = None;
        self.token_lexing = false;
        self.token_table = None;
        self.spine_watch = None;
        self.leaf_watch = false;
        self.read_marks = None;
        self.rep_body_attempts.clear();
        self.leaf_trace.clear();
        self.leaf_frames.clear();
        self.leaf_records.clear();
        self.leaf_marks.clear();
        self.spine_trace.clear();
        self.spine_watch_bodies.clear();
        self.spine_frames.clear();
        self.spine_records.clear();
        self.trivia_depth = 0;
        self.pending_trivia.clear();
        self.trivia_drained = false;

        // The per-parse memo maps beside the persistent dense cache.
        self.legacy_cache.clear();
        self.legacy_memo_identity.clear();
        self.legacy_diagnostic_bytes = 0;
        self.dyn_cache.clear();
        self.dynamic_outcomes.clear();
        self.capture_state = CaptureState::new();
        self.label_buf.clear();
        self.tag_sequence_idx = None;
        self.tag_repetition_idx = None;
        self.tag_maybe_idx = None;

        // Per-parse recursion and resource bookkeeping.
        self.dbg_depth = 0;
        self.call_depth_limit_hit = false;
        self.governor = ResourceGovernor::new()
            .with_max_input_size(DEFAULT_MAX_INPUT_SIZE)
            .with_max_recursion_depth(DEFAULT_MAX_RECURSION_DEPTH);
        self.rollback_on_failure = false;
        self.strict_rollback_on_failure = false;
        self.defer_labels = false;
        self.reference = false;
        self.vm_front_door_placeholder = false;
        self.dispatch_counts = None;
        self.prof_derive_ns = 0;
        self.prof_calls = 0;
        self.prof_on = false;
        #[cfg(feature = "perf-counters")]
        {
            self.perf = PerfCounters::default();
        }

        self.begin_probe_state(
            boundary,
            collect_frontier,
            skip_eof_dependent,
            retain_definitive_failures,
        );
    }

    /// Start one machine-path session step (rs#1168): the certified
    /// combinator class (`machine_eligible`) only runs
    /// `parse_mask_frontier` and probe-state-gated walker probes. With a
    /// probe installed, those paths write only the probe state,
    /// `max_end_pos`, the memo cache and the arena (and rebuild the
    /// failure-label scratch buffer); every diagnostic store, capture,
    /// state slot, token table and watch surface the full reset restores
    /// is gated off (`probe.is_some()` early returns, `value_free`, or
    /// an atom kind the certified class excludes). The step therefore
    /// pays a handful of stores instead of the ~90-field reset.
    pub(crate) fn begin_machine_step(
        &mut self,
        boundary: usize,
        collect_frontier: bool,
        skip_eof_dependent: bool,
        retain_definitive_failures: bool,
    ) {
        self.track_max_end = true;
        self.defer_labels = false;
        self.max_end_pos = 0;
        self.read_reach = 0;
        self.dbg_depth = 0;
        self.call_depth_limit_hit = false;
        self.label_buf.clear();
        self.begin_probe_state(
            boundary,
            collect_frontier,
            skip_eof_dependent,
            retain_definitive_failures,
        );
    }

    /// Install a fresh probe state in the session's persistent probe box:
    /// rewritten in place, never freed between steps (rs#1168).
    #[inline]
    fn begin_probe_state(
        &mut self,
        boundary: usize,
        collect_frontier: bool,
        skip_eof_dependent: bool,
        retain_definitive_failures: bool,
    ) {
        match &mut self.probe {
            Some(probe) => **probe = ProbeState::new(boundary, collect_frontier),
            slot @ None => *slot = Some(Box::new(ProbeState::new(boundary, collect_frontier))),
        }
        let probe = self
            .probe
            .as_deref_mut()
            .expect("probe state installed just above");
        probe.skip_eof_dependent = skip_eof_dependent;
        probe.retain_definitive_failures = retain_definitive_failures;
    }

    /// The session's memo cache (persistent parser, rs#1168).
    #[inline]
    pub(crate) fn session_cache(&self) -> &DenseCache {
        &self.cache
    }

    /// The session's memo cache, mutably.
    #[inline]
    pub(crate) fn session_cache_mut(&mut self) -> &mut DenseCache {
        &mut self.cache
    }

    /// The session's persistent arena.
    #[inline]
    pub(crate) fn session_arena(&mut self) -> &mut AstArena {
        self.arena
    }

    /// The step's probe state (installed by `begin_session_step` /
    /// `begin_machine_step`).
    #[inline]
    pub(crate) fn session_probe(&self) -> &ProbeState {
        self.probe
            .as_deref()
            .expect("session probe state installed")
    }

    /// Create a parser that reads precomputed analyses instead of
    /// computing them per construction (rs#486). The artifact's
    /// decoded-entry cache supplies the analysis; equivalent results,
    /// one O(atoms) computation per decoded entry instead of per parse.
    /// Every other construction default matches `new`.
    #[inline]
    pub fn with_analysis(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        analysis: &Arc<ParserAnalysis>,
    ) -> Self {
        Self::with_limits_and_analysis_facts(
            grammar,
            input,
            arena,
            DEFAULT_MAX_INPUT_SIZE,
            DEFAULT_MAX_RECURSION_DEPTH,
            Some(analysis),
            None,
        )
    }

    /// The artifact lane's constructor (rs#1209): [`Self::with_analysis`]
    /// plus the decoded entry's precomputed [`GrammarFacts`], so a
    /// per-parse construction pays no O(grammar) work — no recursion
    /// facts pass, no lazy-repetition scan, no front-door content
    /// fingerprint or static-grammar scan — and the parse reuses the
    /// same key.
    #[inline]
    pub(crate) fn with_analysis_and_facts(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        analysis: &Arc<ParserAnalysis>,
        facts: GrammarFacts,
    ) -> Self {
        Self::with_limits_and_analysis_facts(
            grammar,
            input,
            arena,
            DEFAULT_MAX_INPUT_SIZE,
            DEFAULT_MAX_RECURSION_DEPTH,
            Some(analysis),
            Some(facts),
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)] // mirrors the construction inputs
    fn with_cache_impl(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
        snapshot_arena: Option<&'a AstArena>,
        snapshots_in_live: bool,
        analysis: Option<&std::sync::Arc<ParserAnalysis>>,
        facts: Option<GrammarFacts>,
    ) -> Self {
        Self::with_cache_impl_tables(
            grammar,
            input,
            arena,
            cache,
            snapshot_arena,
            snapshots_in_live,
            analysis,
            facts,
            None,
        )
    }

    /// [`Self::with_cache_impl`] with the constrained-decoding session's
    /// precomputed tables (rs#1079): the only construction difference is
    /// that the string-shape memo and the probe tables arrive ready-made.
    #[inline]
    #[allow(clippy::too_many_arguments)] // mirrors the construction inputs
    fn with_cache_impl_tables(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        cache: DenseCache,
        snapshot_arena: Option<&'a AstArena>,
        snapshots_in_live: bool,
        analysis: Option<&std::sync::Arc<ParserAnalysis>>,
        facts: Option<GrammarFacts>,
        tables: Option<SessionTables>,
    ) -> Self {
        let governor = ResourceGovernor::new()
            .with_max_input_size(DEFAULT_MAX_INPUT_SIZE)
            .with_max_recursion_depth(DEFAULT_MAX_RECURSION_DEPTH);

        // Enable rollback when cache is effectively empty (parse_fresh scenario).
        // This allows arena cleanup on failed alternatives without corrupting cache.
        let rollback_on_failure = cache.is_empty();
        // A parser built over a RETAINED cache keeps the collecting
        // pass: its derivation rides warm entries the cold label pass
        // would have to re-explore (the constrained-decoding oracle's
        // pruned-cache parses), and the session's splice attempts never
        // materialize a root error anyway.
        let (defer_safe, host_callback_free, has_lazy_rep, has_viable) = match facts {
            Some(facts) => (
                facts.defer_safe,
                facts.host_callback_free,
                facts.has_lazy_rep,
                facts.has_viable,
            ),
            None => {
                let (defer_safe, host_callback_free) = atom_recursion_facts(grammar);
                let has_lazy_rep = grammar
                    .atoms
                    .iter()
                    .any(|a| matches!(a, Atom::LazyRepetition { .. }));
                let has_viable = grammar
                    .atoms
                    .iter()
                    .any(|a| matches!(a, Atom::Viable { .. }));
                (defer_safe, host_callback_free, has_lazy_rep, has_viable)
            }
        };
        let viable_dependent = if has_viable {
            std::sync::Arc::new(ParserAnalysis::compute_viable_dependent(grammar))
        } else {
            std::sync::Arc::new(Vec::new())
        };
        let deferrable = !snapshots_in_live && defer_safe;

        // The session's ready-made tables (rs#1079): a construction with
        // them builds no throwaway defaults and moves the session's own
        // `Arc`s in instead of cloning them per field.
        let (
            string_span_rules,
            string_span_table,
            re_class,
            probe_fixed,
            probe_alias,
            probe_policy,
            probe_class_leaf,
            dynamic_dependent,
            terminal_direct,
            state_write_dependent,
            capture_write_dependent,
            named_atoms,
            expected_labels,
            ranked_failures,
            empty_legacy_failure,
        ) = match tables {
            Some(t) => (
                t.string_span_rules,
                t.string_span_table,
                t.re_class,
                Some(t.probe_fixed),
                Some(t.probe_alias),
                Some(t.probe_policy),
                Some(t.probe_class_leaf),
                t.dynamic_dependent,
                t.terminal_direct,
                t.state_write_dependent,
                t.capture_write_dependent,
                t.named_atoms,
                t.expected_labels,
                t.ranked_failures,
                t.empty_legacy_failure,
            ),
            None => {
                let owned;
                let analysis = match analysis {
                    Some(shared) => shared.as_ref(),
                    None => {
                        owned = ParserAnalysis::compute(grammar);
                        &owned
                    }
                };
                (
                    StringShapeMemo::default(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    std::sync::Arc::clone(&analysis.dynamic_dependent),
                    std::sync::Arc::clone(&analysis.terminal_direct),
                    std::sync::Arc::clone(&analysis.state_write_dependent),
                    std::sync::Arc::clone(&analysis.capture_write_dependent),
                    std::sync::Arc::clone(&analysis.named_atoms),
                    empty_labels_arc(),
                    empty_ranks_arc(),
                    empty_legacy_failure(),
                )
            }
        };
        let capture_sensitive = dynamic_dependent.iter().any(|&d| d)
            || state_write_dependent.iter().any(|&d| d)
            || grammar
                .atoms
                .iter()
                .any(|a| matches!(a, Atom::TriviaCapture { .. }));

        Self {
            grammar,
            input,
            input_bytes: input.as_bytes(),
            token_table: None,
            token_lexing: false,
            deepest_failure_pos: 0,
            track_max_end: false,
            max_end_pos: 0,
            read_reach: 0,
            probe: None,
            value_free: false,
            collect_partial: false,
            partial_stash: None,
            ranked_failures,
            empty_legacy_failure,
            label_buf: String::new(),
            pending_failure: pending::PendingFailure::default(),
            rule_names: None,
            rule_stack: Vec::new(),
            deepest_rule_path: Vec::new(),
            reporter_rule_path: Vec::new(),
            has_failure: false,
            expected_labels,
            expected_label_hashes: None,
            arena,
            cache,
            compatibility: ParserCompatibility::Strict,
            diagnostics_policy: DiagnosticsPolicy::Legacy,
            failure_reporter: FailureReporter::Default,
            deferrable,
            defer_labels: deferrable && deferred_failure_labels_default(),
            reporter_failure: pending::PendingFailure::default(),
            ascii_state_match_atoms: Vec::new(),
            legacy_cache: std::collections::HashMap::new(),
            legacy_memo_identity: Vec::new(),
            legacy_diagnostic_bytes: 0,
            governor,
            capture_state: CaptureState::new(),
            dyn_cache: std::collections::HashMap::new(),
            spine_watch: None,
            leaf_watch: false,
            read_marks: None,
            rep_body_attempts: Vec::new(),
            leaf_trace: Vec::new(),
            leaf_frames: Vec::new(),
            leaf_records: Vec::new(),
            leaf_marks: Vec::new(),
            spine_trace: Vec::new(),
            spine_watch_bodies: Vec::new(),
            spine_frames: Vec::new(),
            spine_records: Vec::new(),
            trivia_depth: 0,
            pending_trivia: Vec::new(),
            trivia_drained: false,
            string_span_rules,
            string_span_table,
            re_class,
            tag_sequence_idx: None,
            tag_repetition_idx: None,
            tag_maybe_idx: None,
            dynamic_outcomes: std::collections::HashMap::new(),
            rollback_on_failure,
            strict_rollback_on_failure: rollback_on_failure,
            dbg_depth: 0,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH as u64,
            call_depth_limit_hit: false,
            stack_dispatch: StackDispatch::Auto,
            host_callback_free,
            dynamic_dependent,
            terminal_direct,
            state_write_dependent,
            capture_write_dependent,
            named_atoms,
            probe_fixed,
            probe_alias,
            probe_policy,
            probe_class_leaf,
            snapshot_arena,
            snapshots_in_live,
            dispatch_counts: None,
            prof_derive_ns: 0,
            prof_calls: 0,
            prof_on: false,
            reference: false,
            has_lazy_rep,
            has_viable,
            viable_dependent,
            cont_frames: Vec::new(),
            cont_hashes: Vec::new(),
            root_consume_all: false,
            viable_cache: std::collections::HashMap::new(),
            probe_memo: std::collections::HashMap::new(),
            probe_active: std::collections::HashSet::new(),
            probe_depth: 0,
            capture_sensitive,
            probe_capped: false,
            vm_front_door: false,
            vm_front_door_placeholder: false,
            vm_front_door_key: None,
            #[cfg(feature = "perf-counters")]
            perf: PerfCounters::default(),
        }
    }

    /// Create a new parser with custom limits
    #[inline]
    pub fn with_limits(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        max_input_size: usize,
        max_recursion_depth: usize,
    ) -> Self {
        Self::with_limits_and_analysis(
            grammar,
            input,
            arena,
            max_input_size,
            max_recursion_depth,
            None,
        )
    }

    #[inline]
    fn with_limits_and_analysis(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        max_input_size: usize,
        max_recursion_depth: usize,
        shared: Option<&Arc<ParserAnalysis>>,
    ) -> Self {
        Self::with_limits_and_analysis_facts(
            grammar,
            input,
            arena,
            max_input_size,
            max_recursion_depth,
            shared,
            None,
        )
    }

    #[inline]
    #[allow(clippy::too_many_arguments)] // mirrors the construction inputs
    fn with_limits_and_analysis_facts(
        grammar: &'a Grammar,
        input: &'a str,
        arena: &'a mut AstArena,
        max_input_size: usize,
        max_recursion_depth: usize,
        shared: Option<&Arc<ParserAnalysis>>,
        facts: Option<GrammarFacts>,
    ) -> Self {
        let analysis: Arc<ParserAnalysis> =
            shared.map_or_else(|| Arc::new(ParserAnalysis::compute(grammar)), Arc::clone);
        // rs#1040/rs#1209: the per-grammar constructor facts — a decoded
        // entry hands them in; every other caller computes them here.
        let facts = facts.unwrap_or_else(|| GrammarFacts::compute(grammar));
        // rs#1100: a plain parser of a grammar whose front-door program
        // is already cached is served by the VM, so the walker's
        // `for_input` memo cache (a 65536-slot table and its entry
        // buffer, ~5-10 µs) is deferred: the placeholder is replaced by
        // `ensure_walker_cache` the moment the walker actually runs.
        // rs#1176: the artifact lane (`with_analysis`) takes the same
        // door; its cache placeholder applies on the same condition.
        let placeholder =
            vm_front_door::cached_program_ready_with(facts.vm_fingerprint, facts.vm_static);
        let cache = if placeholder {
            DenseCache::new(1)
        } else {
            DenseCache::for_input(input.len(), grammar.atom_count())
        };

        let governor = ResourceGovernor::new()
            .with_max_input_size(max_input_size)
            .with_max_recursion_depth(max_recursion_depth);
        // The artifact layer's grammars (dynamic callbacks, ASCII
        // state-match atoms) and the recovery passes keep the collecting
        // note: their derivations feed recovery surfaces the deferral
        // would have to reproduce cold.
        let (deferrable, host_callback_free, has_lazy_rep) = (
            facts.defer_safe,
            facts.host_callback_free,
            facts.has_lazy_rep,
        );
        let has_viable = facts.has_viable;
        let viable_dependent = if has_viable {
            std::sync::Arc::new(ParserAnalysis::compute_viable_dependent(grammar))
        } else {
            std::sync::Arc::new(Vec::new())
        };

        let capture_sensitive = analysis.dynamic_dependent.iter().any(|&d| d)
            || analysis.state_write_dependent.iter().any(|&d| d)
            || grammar
                .atoms
                .iter()
                .any(|a| matches!(a, Atom::TriviaCapture { .. }));
        Self {
            grammar,
            input,
            input_bytes: input.as_bytes(),
            token_table: None,
            token_lexing: false,
            deepest_failure_pos: 0,
            track_max_end: false,
            max_end_pos: 0,
            read_reach: 0,
            probe: None,
            value_free: false,
            collect_partial: false,
            partial_stash: None,
            ranked_failures: empty_ranks_arc(),
            empty_legacy_failure: empty_legacy_failure(),
            label_buf: String::new(),
            pending_failure: pending::PendingFailure::default(),
            rule_names: None,
            rule_stack: Vec::new(),
            deepest_rule_path: Vec::new(),
            reporter_rule_path: Vec::new(),
            has_failure: false,
            expected_labels: empty_labels_arc(),
            expected_label_hashes: None,
            arena,
            cache,
            compatibility: ParserCompatibility::Strict,
            diagnostics_policy: DiagnosticsPolicy::Legacy,
            failure_reporter: FailureReporter::Default,
            deferrable,
            defer_labels: deferrable && deferred_failure_labels_default(),
            reporter_failure: pending::PendingFailure::default(),
            ascii_state_match_atoms: Vec::new(),
            legacy_cache: std::collections::HashMap::new(),
            legacy_memo_identity: Vec::new(),
            legacy_diagnostic_bytes: 0,
            governor,
            capture_state: CaptureState::new(),
            dyn_cache: std::collections::HashMap::new(),
            spine_watch: None,
            leaf_watch: false,
            read_marks: None,
            rep_body_attempts: Vec::new(),
            leaf_trace: Vec::new(),
            leaf_frames: Vec::new(),
            leaf_records: Vec::new(),
            leaf_marks: Vec::new(),
            spine_trace: Vec::new(),
            spine_watch_bodies: Vec::new(),
            spine_frames: Vec::new(),
            spine_records: Vec::new(),
            trivia_depth: 0,
            pending_trivia: Vec::new(),
            trivia_drained: false,
            string_span_rules: StringShapeMemo::default(),
            string_span_table: None,
            re_class: None,
            tag_sequence_idx: None,
            tag_repetition_idx: None,
            tag_maybe_idx: None,
            dynamic_outcomes: std::collections::HashMap::new(),
            rollback_on_failure: false,
            strict_rollback_on_failure: false,
            dbg_depth: 0,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH as u64,
            call_depth_limit_hit: false,
            stack_dispatch: StackDispatch::Auto,
            host_callback_free,
            dynamic_dependent: analysis.dynamic_dependent.clone(),
            terminal_direct: analysis.terminal_direct.clone(),
            state_write_dependent: analysis.state_write_dependent.clone(),
            capture_write_dependent: analysis.capture_write_dependent.clone(),
            named_atoms: analysis.named_atoms.clone(),
            probe_fixed: None,
            probe_alias: None,
            probe_policy: None,
            probe_class_leaf: None,
            snapshot_arena: None,
            snapshots_in_live: false,
            dispatch_counts: None,
            prof_derive_ns: 0,
            prof_calls: 0,
            prof_on: false,
            reference: false,
            has_lazy_rep,
            has_viable,
            viable_dependent,
            cont_frames: Vec::new(),
            cont_hashes: Vec::new(),
            root_consume_all: false,
            viable_cache: std::collections::HashMap::new(),
            probe_memo: std::collections::HashMap::new(),
            probe_active: std::collections::HashSet::new(),
            probe_depth: 0,
            capture_sensitive,
            probe_capped: false,
            vm_front_door: true,
            vm_front_door_placeholder: placeholder,
            vm_front_door_key: Some((facts.vm_fingerprint, facts.vm_static)),
            #[cfg(feature = "perf-counters")]
            perf: PerfCounters::default(),
        }
    }

    /// Test-only affordance: the direct-terminal table is shared from
    /// the grammar's cached analysis (immutable), so the direct-vs-memo
    /// parity test disables it with a fresh all-off table instead of
    /// mutating the shared one.
    #[cfg(test)]
    pub(crate) fn test_disable_terminal_direct(&mut self) {
        self.terminal_direct = std::sync::Arc::new(vec![false; self.grammar.atoms.len()]);
    }

    /// Select an explicit memo compatibility policy before parsing.
    ///
    /// Changing policy clears memoized values/failures and accumulated
    /// diagnostics and capture state, so a warmed strict result cannot leak
    /// into a legacy application or vice versa. Select the policy before
    /// seeding captures for a fragment. Legacy mode requires the memoized
    /// packrat walker; a reference walker cannot reproduce memo ordering.
    pub fn set_compatibility(
        &mut self,
        compatibility: ParserCompatibility,
    ) -> Result<(), ParseError> {
        if self.reference && compatibility == ParserCompatibility::Parslet {
            return Err(ParseError::InvalidGrammar {
                reason: "Parslet compatibility requires the memoized packrat walker".to_string(),
            });
        }
        if self.compatibility == compatibility {
            return Ok(());
        }
        self.compatibility = compatibility;
        self.legacy_memo_identity.clear();
        self.reset_policy_state(compatibility);
        Ok(())
    }

    /// The active diagnostics storage policy (rs#498).
    pub fn diagnostics_policy(&self) -> DiagnosticsPolicy {
        self.diagnostics_policy
    }

    /// Select the failure-diagnostics storage policy before parsing.
    ///
    /// [`DiagnosticsPolicy::Pending`] keeps note-ordered inline labels
    /// with hash-first dedup during the parse and materializes the
    /// legacy shapes (`failure_diagnostics` / `failure_wire` /
    /// `failure_ranks`) once at parse end, on the failure path only;
    /// observable output is identical to
    /// [`DiagnosticsPolicy::Legacy`]. Changing policy clears
    /// memoized values/failures and accumulated diagnostics, exactly
    /// like [`Self::set_compatibility`].
    pub fn set_diagnostics_policy(&mut self, policy: DiagnosticsPolicy) -> Result<(), ParseError> {
        if self.diagnostics_policy == policy {
            return Ok(());
        }
        self.diagnostics_policy = policy;
        self.pending_failure = pending::PendingFailure::default();
        self.reset_policy_state(self.compatibility);
        Ok(())
    }

    /// Select an explicit failure reporter before parsing. Changing it clears
    /// warmed memo outcomes and diagnostics, just like changing compatibility.
    /// The default reporter and Strict parsing remain unchanged.
    pub fn set_failure_reporter(&mut self, reporter: FailureReporter) {
        if self.failure_reporter != reporter {
            self.failure_reporter = reporter;
            self.reset_policy_state(self.compatibility);
        }
    }

    /// The explicitly selected failure reporter.
    pub fn failure_reporter(&self) -> FailureReporter {
        self.failure_reporter
    }

    /// #847: keep (or restore) the single collecting failure pass for
    /// this parser. The deferral gives successful parses the cheap path
    /// at the price of a second derivation when the root FAILS; a
    /// consumer that parses mostly-invalid input turns it off and pays
    /// the per-note bookkeeping instead, so a failure costs one pass.
    /// Turning it on is refused where construction withheld it (a
    /// grammar with dynamic or state-match atoms, a retained cache):
    /// those derivations are not reproducible cold and must collect.
    pub fn set_deferred_failure_labels(&mut self, deferred: bool) {
        self.defer_labels = deferred && self.deferrable;
    }

    /// Whether this parser defers its failure labels to a second pass.
    pub fn deferred_failure_labels(&self) -> bool {
        self.defer_labels
    }

    /// Install the rule-name table (rs#1010): `table[atom_id]` is the
    /// rule name for a grammar rule's root atom. Enables rule-path
    /// tracking; parsers without a table pay nothing and report an
    /// empty `rule_path`.
    pub fn set_rule_names(&mut self, table: std::sync::Arc<Vec<Option<String>>>) {
        self.rule_stack.clear();
        if table
            .get(self.grammar.root)
            .and_then(|name| name.as_deref())
            .is_some()
        {
            self.rule_stack.push(self.grammar.root);
        }
        self.deepest_rule_path.clear();
        self.deepest_rule_path.extend_from_slice(&self.rule_stack);
        self.reporter_rule_path.clear();
        self.reporter_rule_path.extend_from_slice(&self.rule_stack);
        self.rule_names = Some(table);
    }

    /// Whether rule-path tracking is active.
    pub fn tracks_rule_path(&self) -> bool {
        self.rule_names.is_some()
    }

    /// The grammar rule names active at the deepest recorded failure,
    /// outermost-first. Empty unless [`Self::set_rule_names`] was called.
    pub fn failure_rule_path(&self) -> Vec<String> {
        let ids = match self.failure_reporter {
            FailureReporter::Deepest => &self.reporter_rule_path,
            _ => &self.deepest_rule_path,
        };
        match self.rule_names.as_deref() {
            Some(table) => ids
                .iter()
                .filter_map(|&id| table.get(id).and_then(|name| name.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The structured diagnostic for a failed parse (rs#1010): code,
    /// offset, line, column, expected set (sorted), rule path, message.
    pub fn structured_diagnostic(
        &self,
        error: &ParseError,
    ) -> crate::portable::diagnostic::ParseDiagnostic {
        crate::portable::diagnostic::ParseDiagnostic::from_parse_error(
            error,
            self.input,
            self.failure_wire(),
            self.failure_rule_path(),
        )
    }

    #[inline]
    fn push_rule_if_named(&mut self, atom: usize) -> bool {
        let named = self
            .rule_names
            .as_deref()
            .and_then(|table| table.get(atom))
            .is_some_and(|name| name.is_some());
        if named {
            self.rule_stack.push(atom);
        }
        named
    }

    #[inline]
    fn capture_rule_path(&mut self) {
        if self.rule_names.is_some() {
            self.deepest_rule_path.clear();
            self.deepest_rule_path.extend_from_slice(&self.rule_stack);
        }
    }

    #[inline]
    fn capture_reporter_rule_path(&mut self) {
        if self.rule_names.is_some() {
            self.reporter_rule_path.clear();
            self.reporter_rule_path.extend_from_slice(&self.rule_stack);
        }
    }

    fn reset_policy_state(&mut self, compatibility: ParserCompatibility) {
        self.cache.clear();
        self.legacy_cache.clear();
        self.legacy_diagnostic_bytes = 0;
        self.dyn_cache.clear();
        self.dynamic_outcomes.clear();
        self.capture_state = CaptureState::new();
        self.deepest_failure_pos = 0;
        self.has_failure = false;
        self.expected_labels = self.empty_legacy_failure.labels.clone();
        self.expected_label_hashes = None;
        self.ranked_failures = self.empty_legacy_failure.ranks.clone();
        self.pending_failure = pending::PendingFailure::default();
        self.reporter_failure = pending::PendingFailure::default();
        self.deepest_rule_path.clear();
        self.reporter_rule_path.clear();
        self.rule_stack.clear();
        if let Some(name) = self
            .rule_names
            .as_deref()
            .and_then(|table| table.get(self.grammar.root))
            .and_then(|name| name.as_deref())
        {
            let _ = name;
            self.rule_stack.push(self.grammar.root);
        }
        self.max_end_pos = 0;
        self.partial_stash = None;
        self.spine_trace.clear();
        self.spine_watch = None;
        self.spine_frames.clear();
        self.leaf_frames.clear();
        self.leaf_records.clear();
        self.leaf_trace.clear();
        self.leaf_marks.clear();
        self.rep_body_attempts.clear();
        self.spine_records.clear();
        self.pending_trivia.clear();
        self.trivia_depth = 0;
        self.trivia_drained = false;
        self.rollback_on_failure = if compatibility == ParserCompatibility::Parslet {
            false // Legacy memo values must survive failed alternatives.
        } else {
            self.strict_rollback_on_failure
        };
    }

    /// Select ASCII-insensitive state comparisons for explicit atom indexes.
    /// Other StateMatch atoms retain exact byte comparison. Changing this policy
    /// resets memoized values, diagnostics and captures, just like compatibility.
    #[inline]
    pub fn set_ascii_state_match_atoms(&mut self, indexes: &[usize]) -> Result<(), ParseError> {
        // An empty (all-false) policy is the construction default: treat the
        // empty vec and an all-false vec as the same policy so installing the
        // default on a fresh parser does not wipe a caller-retained cache
        // (rs#955: the session oracle hands every probe a warm cache).
        if indexes.is_empty() {
            if !self.ascii_state_match_atoms.iter().any(|&m| m) {
                return Ok(());
            }
            self.ascii_state_match_atoms.clear();
            self.reset_policy_state(self.compatibility);
            return Ok(());
        }
        let mut modes = vec![false; self.grammar.atom_count()];
        for &index in indexes {
            if !matches!(self.grammar.get_atom(index), Some(Atom::StateMatch { .. })) {
                return Err(ParseError::InvalidGrammar {
                    reason: format!("ASCII state match atom {index} is not a StateMatch"),
                });
            }
            modes[index] = true;
        }
        if modes != self.ascii_state_match_atoms {
            self.ascii_state_match_atoms = modes;
            self.reset_policy_state(self.compatibility);
        }
        Ok(())
    }

    /// The currently selected parsing compatibility policy.
    pub fn compatibility(&self) -> ParserCompatibility {
        self.compatibility
    }

    fn legacy_cache_memory_usage(&self) -> usize {
        Self::legacy_cache_bytes(&self.legacy_cache, self.legacy_diagnostic_bytes)
    }

    fn legacy_cache_bytes(
        legacy_cache: &std::collections::HashMap<(usize, usize), LegacyCacheEntry>,
        diagnostic_bytes: usize,
    ) -> usize {
        // Include headroom for the hash table's load factor/control data.
        legacy_cache.capacity()
            * (std::mem::size_of::<(usize, usize)>()
                + std::mem::size_of::<LegacyCacheEntry>()
                + std::mem::size_of::<usize>())
            + if legacy_cache.capacity() == 0 { 0 } else { 64 }
            + diagnostic_bytes
    }

    /// Extract the cache
    #[inline]
    pub fn into_cache(mut self) -> DenseCache {
        self.ensure_walker_cache();
        self.cache
    }

    /// Set maximum input size
    #[inline]
    pub fn set_max_input_size(&mut self, size: usize) {
        self.governor.set_max_input_size(size);
    }

    /// Set maximum recursion depth
    #[inline]
    pub fn set_max_recursion_depth(&mut self, depth: usize) {
        self.governor.set_max_recursion_depth(depth);
    }

    /// Set the simultaneous VM atom-call budget (0 disables this guard).
    /// This is independent of the rule-reference recursion budget.
    pub fn set_max_call_depth(&mut self, depth: usize) {
        self.max_call_depth = depth as u64;
    }

    /// Keep this parser on the tree-walker (skip the compiled front
    /// door). The recovery-span lane reads the walker's raw derivation
    /// extents (rs#1176), and the failure rule-path re-derivation runs
    /// on the walker so it reuses the walker's failure surface.
    pub(crate) fn use_walker_only(&mut self) {
        self.vm_front_door = false;
    }

    /// Choose where this parser's derivations run their recursion
    /// (#905).
    ///
    /// The engine cannot see how much stack its caller has, so a
    /// caller parsing on a stack smaller than the depth budget needs
    /// — any default spawned thread, 2 MiB — asks for
    /// [`StackDispatch::Worker`]; one that provisioned a stack that
    /// holds it asks for [`StackDispatch::Caller`] and keeps the
    /// worker out of its measurements. The default
    /// [`StackDispatch::Auto`] is the worker on Windows, whose
    /// main-thread stack is 1 MiB, and the caller's stack elsewhere.
    ///
    /// A grammar with a dynamic callback always runs on the caller's
    /// own stack: the callback is host-affine and cannot follow the
    /// derivation onto the worker.
    #[inline]
    pub fn set_stack_dispatch(&mut self, policy: StackDispatch) {
        self.stack_dispatch = policy;
    }

    /// Where this parser's next derivation runs its recursion on this
    /// target: the policy resolved against it, and off for a grammar
    /// with a host callback.
    #[inline]
    pub fn stack_dispatch_uses_worker(&self) -> bool {
        // A grammar carrying the continuation-viability predicate nests
        // one probe per pending continuation unit (rs#1210), so its
        // recursion depth tracks the input length, not the grammar: the
        // engine's explicit worker stack holds it on every platform.
        self.host_callback_free && (self.stack_dispatch.uses_worker_stack() || self.has_viable)
    }

    /// Run one public derivation on the parser stack (#905): the
    /// scoped worker when the policy sends it there and this thread is
    /// not already on it, the caller's own stack otherwise.
    ///
    /// A panic keeps its payload — only its reported location moves to
    /// the re-raise. A worker that cannot be spawned runs the
    /// derivation on the caller's stack: the behavior every parse had
    /// before the dispatch existed, and still right for the shallow
    /// parses that never needed the worker.
    fn on_parser_stack<T: Send>(&mut self, derive: impl FnOnce(&mut Self) -> T + Send) -> T {
        if !self.stack_dispatch_uses_worker() || stack::on_parser_stack() {
            return derive(self);
        }
        let mut derive = Some(derive);
        let mut call = || derive.take().expect("the derivation runs once")(self);
        match stack::run_on_parser_stack(&mut call) {
            Ok(result) => result,
            Err(stack::ParserStackFailure::Panicked(payload)) => std::panic::resume_unwind(payload),
            Err(stack::ParserStackFailure::Unavailable(_)) => call(),
        }
    }

    /// Classify a resource error from the immediately preceding parser call.
    pub(crate) fn call_depth_limit_hit(&self) -> bool {
        self.call_depth_limit_hit
    }

    /// Set timeout in milliseconds
    #[inline]
    pub fn set_timeout_ms(&mut self, timeout_ms: u64) {
        self.governor.set_timeout_ms(timeout_ms);
    }

    /// Set maximum memory
    #[inline]
    pub fn set_max_memory(&mut self, max_memory: usize) {
        self.governor.set_max_memory(max_memory);
    }

    /// Get memory usage
    #[inline]
    pub fn memory_usage(&self) -> usize {
        self.arena.memory_usage()
            + self.cache.memory_usage()
            + self.legacy_cache_memory_usage()
            + self.reporter_failure.memory_usage()
    }

    /// Cache-only memory usage. The default dense tier is hard-bounded
    /// (see `DenseCache::for_input`); opt-in legacy entries are retained
    /// rather than evicted and count toward the memory governor limit.
    /// The arena is reported separately by `memory_usage`.
    #[inline]
    pub fn cache_memory_usage(&self) -> usize {
        self.cache.memory_usage() + self.legacy_cache_memory_usage()
    }

    /// Get a reference to the capture state
    #[inline]
    pub fn capture_state(&self) -> &CaptureState {
        &self.capture_state
    }

    /// Get a mutable reference to the capture state
    #[inline]
    pub fn capture_state_mut(&mut self) -> &mut CaptureState {
        &mut self.capture_state
    }

    /// Start counting dispatches per atom (parsanol-rs#100): one
    /// counter per grammar atom, incremented every time the atom is
    /// attempted at any position. Off by default; enabling allocates
    /// one zeroed u64 per atom and adds a single counted branch to
    /// the dispatch path.
    pub fn enable_profiling(&mut self) {
        let n = self.grammar.atom_count();
        self.dispatch_counts = Some(vec![0u64; n].into_boxed_slice());
    }

    /// Human-readable event counters (feature `perf-counters`).
    #[cfg(feature = "perf-counters")]
    pub fn perf_counters_report(&self) -> String {
        format!("{:#?}", self.perf)
    }

    /// Per-atom dispatch counts, indexed by atom id, when profiling
    /// is enabled.
    pub fn dispatch_counts(&self) -> Option<&[u64]> {
        self.dispatch_counts.as_deref()
    }

    /// Atom ids sorted by dispatch count, hottest first ( profiling
    /// must be enabled; empty otherwise).
    pub fn profile_summary(&self) -> Vec<(usize, u64)> {
        match &self.dispatch_counts {
            None => Vec::new(),
            Some(counts) => {
                let mut summary: Vec<(usize, u64)> = counts.iter().copied().enumerate().collect();
                summary.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
                summary
            }
        }
    }

    /// Parse from a specific position (for dynamic atom support)
    pub fn parse_from_pos(&mut self, pos: usize) -> Result<ParseResult, ParseError> {
        self.on_parser_stack(|this| this.parse_from_pos_inline(pos))
    }

    /// [`Self::parse_from_pos`]'s derivation, on whatever stack
    /// dispatched it.
    fn parse_from_pos_inline(&mut self, pos: usize) -> Result<ParseResult, ParseError> {
        self.ensure_walker_cache();
        let result = self.root_outcome(pos, false)?;
        Ok(ParseResult {
            value: result.value,
            end_pos: result.end_pos,
            capture_state: Some(self.capture_state.clone()),
        })
    }

    // ========================================================================
    // Resource Checking (delegated to governor)
    // ========================================================================

    /// Check input size against limit
    #[inline]
    fn check_input_size(&self) -> Result<(), ParseError> {
        self.governor.check_input_size(self.input.len())
    }

    /// Enter a recursive parsing context
    #[inline]
    fn enter_recursive(&mut self) -> Result<(), ParseError> {
        self.governor.enter_recursive()
    }

    /// Exit a recursive parsing context
    #[inline]
    fn exit_recursive(&mut self) {
        self.governor.exit_recursive()
    }

    /// Start the timeout timer
    #[inline]
    fn start_timeout_timer(&mut self) {
        self.governor.start_timeout_timer()
    }

    /// Check resources (timeout and memory)
    #[inline]
    fn check_resources(&mut self) -> Result<(), ParseError> {
        let (arena, cache, legacy) = (&self.arena, &self.cache, &self.legacy_cache);
        let legacy_bytes = self.legacy_diagnostic_bytes;
        let pending_bytes =
            self.pending_failure.memory_usage() + self.reporter_failure.memory_usage();
        self.governor.check_resources_lazy(|| {
            arena.memory_usage()
                + cache.memory_usage()
                + Self::legacy_cache_bytes(legacy, legacy_bytes)
                + pending_bytes
        })
    }

    // ========================================================================
    // Main Parse Methods
    // ========================================================================

    /// Deepest terminal failure collected during the last parse.
    #[inline]
    pub fn failure_diagnostics(&self) -> Option<(usize, Vec<String>)> {
        self.has_failure.then(|| {
            (
                self.deepest_failure_pos,
                self.expected_labels.as_ref().clone(),
            )
        })
    }

    /// Parse the input
    #[inline]
    /// Parse, returning the RAW tagged tree (parsanol-rs#100 item 4).
    ///
    /// # The raw tree shape (supported, stable API)
    ///
    /// The returned `AstNode` graph is the engine's own value model,
    /// readable against the arena this parser was built with:
    ///
    /// - `InputRef { offset, length }` — a matched input span; the
    ///   text is `&input[offset..offset + length]`. Zero-copy.
    /// - `Array { pool_index, length }` — a tagged envelope whose
    ///   first element is the tag `":sequence"` or `":repetition"`
    ///   (an interned `StringRef`), followed by the children, one per
    ///   matched child atom (sequences) or iteration (repetitions).
    ///   Fetch items with `arena.get_array(pool_index, length)`.
    /// - `Hash { pool_index, length }` — a named capture: one pair,
    ///   the key is the capture name. `arena.get_hash_items`.
    /// - `StringRef { pool_index }` — engine-generated literals
    ///   (e.g. an empty sequence flattening to `""`).
    /// - `Nil` — an ignored atom's contribution.
    ///
    /// Consumers that walk this shape directly skip the parslet
    /// normalization (`to_parslet_compatible`), which measures
    /// 12–14% of some pipelines. The parslet-compatible view remains
    /// available wherever the engine applies it (the Ruby bridge,
    /// `parse_with_builder`).
    ///
    /// The derivation runs on the engine's parser stack where the
    /// [`StackDispatch`] policy sends it (#905): a scoped worker with
    /// an explicit stack on Windows, whose 1 MiB main-thread stack is
    /// smaller than the depth budget, and this caller's own stack
    /// elsewhere.
    pub fn parse(&mut self) -> Result<AstNode, ParseError> {
        self.on_parser_stack(Self::parse_inline)
    }

    /// [`Self::parse`]'s derivation, on whatever stack dispatched it.
    fn parse_inline(&mut self) -> Result<AstNode, ParseError> {
        self.check_input_size()?;
        self.start_timeout_timer();
        // The interpreter tier's compiled front door (rs#1081, rs#1100):
        // a plain strict parse of a static grammar runs the memoized
        // bytecode program when the grammar's program is cached (or the
        // parse reaches the compile trigger: the 8 KiB threshold or the
        // per-grammar warm-up); a refusal (or a match that stopped
        // short) falls through to the walker for the error page.
        if let Some(result) = self.vm_front_door_result() {
            if result.end_pos == self.input.len() {
                log_debug!("Parse successful (VM front door)");
                self.arena.shrink_to_fit();
                return Ok(result.value);
            }
        }
        // The walker owns the error surface (a refusal, a short match or
        // a budget overrun): its memo cache must be the real one
        // (rs#1100 placeholder).
        self.ensure_walker_cache();

        log_debug!(
            "Starting parse: input_len={}, root_atom={}",
            self.input.len(),
            self.grammar.root
        );

        let outcome = self.root_outcome(0, true);
        match outcome {
            Ok(result) => {
                if result.end_pos == self.input.len() {
                    if let Some(p) = &mut self.probe {
                        p.mark_eof_all();
                    }
                    // Trim the growth reserve as the VM parse does: the
                    // arena outlives a plain parse with the tree it serves
                    // (rs#1170).
                    self.arena.shrink_to_fit();
                    log_debug!("Parse successful");
                    Ok(result.value)
                } else {
                    Err(ParseError::Incomplete {
                        expected: self.input.len(),
                        actual: result.end_pos,
                    })
                }
            }
            Err(mut e) => {
                if self.has_failure {
                    // The cause points at the deepest failure, not the
                    // outermost construct that propagated it — the
                    // position a reader actually wants to look at.
                    if let ParseError::Failed { position } = &mut e {
                        *position = self.deepest_failure_pos;
                    }
                }
                Err(e)
            }
        }
    }

    /// The pending-trivia checkpoint: a speculative re-lex (the splice's
    /// token attempts) must not drain the trivia the real derivation
    /// will fold into its node, nor flip `trivia_drained`.
    pub(crate) fn trivia_checkpoint(&self) -> (Vec<(String, String, u32)>, bool) {
        (self.pending_trivia.clone(), self.trivia_drained)
    }

    /// Restore a [`Self::trivia_checkpoint`].
    pub(crate) fn restore_trivia_checkpoint(&mut self, cp: (Vec<(String, String, u32)>, bool)) {
        self.pending_trivia = cp.0;
        self.trivia_drained = cp.1;
    }

    /// Parse with end position
    #[inline]
    pub fn parse_with_end_pos(&mut self) -> Result<ParseResult, ParseError> {
        self.on_parser_stack(Self::parse_with_end_pos_inline)
    }

    /// [`Self::parse_with_end_pos`]'s derivation, on whatever stack
    /// dispatched it.
    fn parse_with_end_pos_inline(&mut self) -> Result<ParseResult, ParseError> {
        self.check_input_size()?;
        self.start_timeout_timer();
        // The compiled front door (rs#1081): the VM returns the root's
        // match and end position, the walker's consume_all=false shape;
        // a refusal falls through to the walker for its error surface.
        if let Some(result) = self.vm_front_door_result() {
            return Ok(result);
        }
        self.ensure_walker_cache();
        self.root_outcome(0, false).map(Into::into)
    }

    /// Whether this parser may take the interpreter tier's compiled front
    /// door (rs#1081): a plain strict parse of a static grammar with
    /// every walker-configured surface (probe, value-free, recovery,
    /// limits, policies) at its default. The input-size gate lives in
    /// `vm_front_door::warm_vm_program` (rs#1100): a cached program
    /// serves any input size.
    #[inline]
    fn vm_front_door_eligible(&self) -> bool {
        self.vm_front_door
            && self.compatibility == ParserCompatibility::Strict
            && self.diagnostics_policy == DiagnosticsPolicy::Legacy
            && self.failure_reporter == FailureReporter::Default
            && !self.reference
            && self.probe.is_none()
            && !self.value_free
            && !self.collect_partial
            && !self.track_max_end
            && self.legacy_cache.is_empty()
            && self.legacy_memo_identity.is_empty()
            && !self.ascii_state_match_atoms.iter().any(|&m| m)
            && self.spine_watch.is_none()
            && !self.leaf_watch
            && self.read_marks.is_none()
            && self.spine_watch_bodies.is_empty()
            && !self.prof_on
            && self.max_call_depth == DEFAULT_MAX_CALL_DEPTH as u64
            && self.stack_dispatch == StackDispatch::Auto
            && self.governor.max_input_size() == DEFAULT_MAX_INPUT_SIZE
            && self.governor.max_recursion_depth() == DEFAULT_MAX_RECURSION_DEPTH
            && self.governor.timeout_ms() == 0
            && self.governor.max_memory() == 0
    }

    /// Try the compiled front door (rs#1081); `None` when the walker
    /// decides (ineligible parser/grammar, warm-up not reached, VM
    /// refusal or budget overrun). Callers that fall through to the
    /// walker call `ensure_walker_cache` first.
    #[inline]
    fn vm_front_door_result(&mut self) -> Option<ParseResult> {
        if !self.vm_front_door_eligible() {
            return None;
        }
        vm_front_door::run_vm_front_door_with(
            self.grammar,
            self.input,
            &mut *self.arena,
            self.vm_front_door_key,
        )
    }

    /// Replace the placeholder memo cache the plain constructor built
    /// because the grammar's front-door program was already cached
    /// (rs#1100): the walker gets its real `for_input` cache only when
    /// it actually runs.
    #[inline]
    fn ensure_walker_cache(&mut self) {
        if self.vm_front_door_placeholder {
            self.vm_front_door_placeholder = false;
            self.cache = DenseCache::for_input(self.input.len(), self.grammar.atom_count());
        }
    }

    /// The root outcome plus the failure surface: a failed root re-runs
    /// the derivation with the labels on (a cold sibling parser, the
    /// same modes), so only failing parses pay for the diagnostic
    /// bookkeeping that the single-pass engine charged every parse.
    fn root_outcome(&mut self, pos: usize, consume_all: bool) -> Result<AtomResult, ParseError> {
        self.root_consume_all = consume_all;
        // The read-reach frontier is per derivation (rs#1253).
        self.read_reach = 0;
        if self.has_viable {
            // The continuation stack and its memos belong to one root
            // derivation (rs#1210): a parser reused for a second parse
            // starts from an empty stack.
            self.cont_frames.clear();
            self.cont_hashes.clear();
            self.viable_cache.clear();
            self.probe_memo.clear();
            self.probe_active.clear();
        }
        let outcome = self.try_atom_impl(self.grammar.root, pos, consume_all);
        if outcome.is_err() && self.defer_labels && self.probe.is_none() {
            // The label pass is for ORDINARY failures: a runtime abort
            // (timeout, recursion/memory limit, invalid grammar) is not
            // retried — a second derivation would double the abort's
            // budget for no diagnostic.
            let aborted = matches!(&outcome, Err(error) if error.is_abort());
            if !aborted {
                self.collect_failure_surface(pos, consume_all);
            }
        }
        self.sync_failure_surface();
        outcome
    }

    /// The label pass (#836): a fresh sibling parser over the same
    /// grammar, input and arena runs the same root derivation with the
    /// deferred mode off; its failure surface — the labels, the ranked
    /// set, the legacy buffer, the recovery stash — replaces the light
    /// one. A cold cache keeps the derivation order deterministic (the
    /// same notes the single-pass engine would have taken).
    fn collect_failure_surface(&mut self, pos: usize, consume_all: bool) {
        let grammar = self.grammar;
        let input = self.input;
        let mut probe = PortableParser::with_limits_and_analysis(
            grammar,
            input,
            &mut *self.arena,
            self.governor.max_input_size(),
            self.governor.max_recursion_depth(),
            None,
        );
        probe.compatibility = self.compatibility;
        probe.diagnostics_policy = self.diagnostics_policy;
        probe.failure_reporter = self.failure_reporter;
        probe.defer_labels = false;
        probe.track_max_end = self.track_max_end;
        probe.collect_partial = self.collect_partial;
        probe.max_call_depth = self.max_call_depth;
        probe.reference = self.reference;
        probe.ascii_state_match_atoms = self.ascii_state_match_atoms.clone();
        probe.legacy_memo_identity = std::mem::take(&mut self.legacy_memo_identity);
        probe.legacy_diagnostic_bytes = self.legacy_diagnostic_bytes;
        if let Some(table) = self.rule_names.clone() {
            probe.set_rule_names(table);
        }
        probe.ensure_walker_cache();
        let _ = probe.try_atom_impl(grammar.root, pos, consume_all);
        probe.sync_failure_surface();
        self.has_failure = probe.has_failure;
        self.deepest_failure_pos = probe.deepest_failure_pos;
        self.expected_labels = std::mem::take(&mut probe.expected_labels);
        self.expected_label_hashes = probe.expected_label_hashes.take();
        self.ranked_failures = std::mem::take(&mut probe.ranked_failures);
        self.pending_failure = std::mem::take(&mut probe.pending_failure);
        self.reporter_failure = std::mem::take(&mut probe.reporter_failure);
        self.deepest_rule_path = std::mem::take(&mut probe.deepest_rule_path);
        self.reporter_rule_path = std::mem::take(&mut probe.reporter_rule_path);
        self.legacy_cache = std::mem::take(&mut probe.legacy_cache);
        self.legacy_memo_identity = std::mem::take(&mut probe.legacy_memo_identity);
        self.legacy_diagnostic_bytes = probe.legacy_diagnostic_bytes;
        self.empty_legacy_failure = std::mem::take(&mut probe.empty_legacy_failure);
        self.partial_stash = probe.partial_stash.take();
        self.max_end_pos = probe.max_end_pos;
    }

    /// Parse with custom config
    pub fn parse_with_config(&mut self, config: ParserConfig) -> Result<AstNode, ParseError> {
        self.governor.set_max_input_size(config.max_input_size);
        self.governor
            .set_max_recursion_depth(config.max_recursion_depth);
        self.governor.set_timeout_ms(config.timeout_ms);
        self.governor.set_max_memory(config.max_memory);
        self.parse()
    }

    /// Parse with streaming builder
    pub fn parse_with_builder<B: super::streaming_builder::StreamingBuilder>(
        &mut self,
        builder: &mut B,
    ) -> Result<B::Output, ParseError> {
        use super::parslet_transform::to_parslet_compatible_compact;
        use super::streaming_builder::walk_ast;

        builder
            .on_start(self.input)
            .map_err(|e| ParseError::BuilderError {
                message: e.to_string(),
            })?;

        let raw_ast = self.parse()?;
        let transformed = to_parslet_compatible_compact(&raw_ast, self.arena, self.input);

        walk_ast(&transformed, self.arena, self.input, builder).map_err(|e| {
            ParseError::BuilderError {
                message: e.to_string(),
            }
        })?;

        builder.on_success().map_err(|e| ParseError::BuilderError {
            message: e.to_string(),
        })?;

        builder.finish().map_err(|e| ParseError::BuilderError {
            message: e.to_string(),
        })
    }

    // ========================================================================
    // Core Parsing - Try Atom
    // ========================================================================

    /// Try to parse an atom at a given position.
    ///
    /// This is the core parsing method that attempts to match an atom
    /// at the specified position in the input. It uses packrat memoization
    /// to cache results and avoid redundant parsing.
    ///
    /// # Packrat Memoization
    ///
    /// Both successful AND failed parses are cached. Caching failures is
    /// crucial for PEG parsing performance, especially with grammars that
    /// have many alternatives (like EXPRESS with 2273 atoms).
    #[inline]
    pub fn try_atom(&mut self, atom_id: usize, pos: usize) -> Result<ParseResult, ParseError> {
        self.on_parser_stack(|this| {
            this.ensure_walker_cache();
            this.try_atom_impl(atom_id, pos, false).map(Into::into)
        })
    }

    /// consume_all-threading variant (crate-internal): mirrors the
    /// interpreter's Base#apply — every successful application must
    /// consume the whole input, else it is a failure.
    pub(crate) fn try_atom_impl(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        // Probe parses (constrain.rs) read outcome/end-position semantics
        // only: an Entity wrapper is a transparent alias with no semantics
        // of its own, so the probe path resolves the alias chain up front
        // — the wrapper's memo traffic and dispatch vanish from the
        // boundary-spanning spine (rs#982). Normal parses keep the
        // wrapper's memo entry unchanged. The bound keeps a malformed
        // cyclic Entity chain terminating in the ordinary depth guard.
        // rs#1079: a parser carrying the session's table resolves the
        // same chain by one index (the table was built by this very loop).
        let atom_id = if self.probe.is_some() {
            match &self.probe_alias {
                Some(alias) => alias[atom_id] as usize,
                None => {
                    let mut id = atom_id;
                    for _ in 0..self.grammar.atoms.len() {
                        match self.grammar.get_atom(id) {
                            Some(Atom::Entity { atom }) => id = *atom,
                            _ => break,
                        }
                    }
                    id
                }
            }
        } else {
            atom_id
        };
        if self.dbg_depth == 0 {
            self.call_depth_limit_hit = false;
        }
        if self.max_call_depth != 0 && self.dbg_depth >= self.max_call_depth {
            // Keep ParseError exhaustive and compatible. The parser tracks
            // the VM-specific origin until the caller classifies this abort.
            self.call_depth_limit_hit = true;
            return Err(ParseError::RecursionLimitExceeded {
                depth: (self.dbg_depth + 1) as usize,
                max_depth: self.max_call_depth as usize,
            });
        }
        self.dbg_depth += 1;
        if self.dbg_depth > 120 && vm_debug_enabled() {
            let dbg = format!("{:?}", self.grammar.get_atom(atom_id));
            eprintln!(
                "D{} id {} pos {} {}",
                self.dbg_depth,
                atom_id,
                pos,
                &dbg[..dbg.len().min(70)]
            );
            if self.dbg_depth > 150 {
                self.dbg_depth = 0;
                std::process::abort();
            }
        }
        // Read-reach accumulator (rs#1253): subtree-local, so the memo
        // inserts below see exactly the bytes this atom's derivation
        // read — unaffected by the earlier work of enclosing atoms.
        let saved_read_reach = std::mem::replace(&mut self.read_reach, 0);
        // Tree-style diagnostics follow only the selected failed subtree.
        // The strict reporter deliberately retains its global deepest policy.
        let parent_failure =
            (self.compatibility == ParserCompatibility::Parslet).then(|| self.take_failure());
        // EOF-dependence window (rs#972): a success whose own derivation
        // observed EOF is not memoized under `skip_eof_dependent` — a
        // longer probe input would invalidate its result.
        let probe_eof_start = self
            .probe
            .as_ref()
            .filter(|p| p.skip_eof_dependent)
            .map(|p| p.eof_events);
        let r = 'atom_body: {
            if self.probe.as_ref().is_some_and(|p| p.early_live) {
                break 'atom_body Err(ParseError::Failed { position: pos });
            }
            if let Some(counts) = &mut self.dispatch_counts {
                counts[atom_id] += 1;
            }
            perf_count!(self.dispatch);
            #[cfg(feature = "perf-counters")]
            match self.grammar.get_atom(atom_id) {
                Some(Atom::Str { .. }) => self.perf.dispatch_str += 1,
                Some(Atom::Re { .. }) => self.perf.dispatch_re += 1,
                Some(Atom::Sequence { .. }) => self.perf.dispatch_seq += 1,
                Some(Atom::Alternative { .. }) => self.perf.dispatch_alt += 1,
                Some(Atom::Repetition { .. }) => self.perf.dispatch_rep += 1,
                Some(Atom::Lookahead { .. }) => self.perf.dispatch_look += 1,
                _ => self.perf.dispatch_other += 1,
            }
            // `?` would early-return PAST the tail bookkeeping (the
            // dbg_depth decrement, the max-end tracking, the retry cache
            // clear): parsanol-ts#103 regression 2 — every failing
            // terminal dispatch leaked one depth unit and the next
            // dispatch sat one level deeper, so small refusing inputs
            // tripped the typed depth guard. Break the label instead;
            // the tail below owns every exit.
            if let Err(error) = self.check_resources() {
                break 'atom_body Err(error);
            }

            // Reference mode (TODO.sota/8 B1): the plain relation. Every
            // memo table is bypassed — the dense cache, the capture-keyed
            // dyn cache, and the dispatch-outcome cache below (which
            // returns before reaching here for `Atom::Dynamic`). Only
            // `parse_atom_uncached`'s atom evaluation runs.
            if self.reference {
                break 'atom_body self.parse_atom_uncached(atom_id, pos, consume_all);
            }

            // Skip cache for atoms that don't benefit from memoization
            // (terminals, pass-through wrappers). This saves significant memory
            // since most atoms in a grammar are Re/Str terminals.
            //
            // Dynamic-dependent atoms are context-dependent: their outcome
            // varies with capture state, which the memo key ignores (GH-76).
            //
            // rs#1079: a parser carrying the session's policy table reads the
            // same five facts from one byte instead of five table probes.
            // The values are the ones the branches below would compute — the
            // table is built from these very sources at open time.
            let (dynamic_dependent, no_cache, terminal_direct, state_write, capture_write) =
                match self.probe_policy.as_ref() {
                    Some(policy) => {
                        let p = policy[atom_id];
                        (
                            p & PROBE_DYNAMIC_DEPENDENT != 0,
                            p & PROBE_NO_CACHE != 0,
                            p & PROBE_TERMINAL_DIRECT != 0,
                            p & PROBE_STATE_WRITE_DEPENDENT != 0,
                            p & PROBE_CAPTURE_WRITE_DEPENDENT != 0,
                        )
                    }
                    None => (
                        self.dynamic_dependent.get(atom_id).is_some_and(|&dep| dep),
                        self.grammar.is_no_cache(atom_id),
                        self.terminal_direct.get(atom_id).is_some_and(|&d| d),
                        self.state_write_dependent
                            .get(atom_id)
                            .is_some_and(|&dep| dep),
                        self.capture_write_dependent
                            .get(atom_id)
                            .is_some_and(|&dep| dep),
                    ),
                };
            if self.compatibility == ParserCompatibility::Strict && no_cache {
                perf_count!(self.uncached_direct);
                break 'atom_body self.parse_atom_uncached(atom_id, pos, consume_all);
            }
            if self.compatibility == ParserCompatibility::Strict && terminal_direct {
                let result = match self.parse_atom_uncached(atom_id, pos, consume_all) {
                    Ok(result) => result,
                    Err(error) => break 'atom_body Err(error),
                };
                // consume_all is re-applied per application, as on a memo hit.
                if consume_all && result.end_pos != self.input.len() {
                    break 'atom_body Err(ParseError::Failed { position: pos });
                }
                break 'atom_body Ok(result);
            }
            if state_write {
                // A replay re-derives the value but skips the slot write
                // (parsanol-ruby#185): the reader after it would see a
                // stale slot. No memo at all for these atoms.
                break 'atom_body self.parse_atom_uncached(atom_id, pos, consume_all);
            }
            if capture_write {
                // A cached value cannot replay capture writes removed by an
                // earlier failed branch, scope, or lookahead. The pure inner
                // value may still be memoized; only its effects must run again.
                let result = self.parse_scoped_trivia_drain(atom_id, pos, consume_all);
                if self.compatibility == ParserCompatibility::Parslet {
                    break 'atom_body self.legacy_consumption_guard(result, consume_all);
                }
                if consume_all && result.as_ref().is_ok_and(|r| r.end_pos != self.input.len()) {
                    break 'atom_body Err(ParseError::Failed { position: pos });
                }
                break 'atom_body result;
            }
            let viable = self.viable_dependent.get(atom_id).is_some_and(|&v| v);
            if viable {
                // rs#1210: the atom's outcome reads the continuation frames
                // (Atom::Viable), so the dense cache key (pos, atom) is not
                // enough — memoize under the frames fingerprint instead (the
                // capture signature too when the atom is also context-
                // dependent). Two derivations with identical frames share a
                // continuation and therefore a result.
                let mut ctx = self.frames_hash();
                if dynamic_dependent {
                    ctx = mix64(ctx ^ super::dynamic::capture_signature(&self.capture_state));
                }
                let key = (pos as u32, atom_id as u16, ctx, consume_all);
                if self.viable_cache.len() > 2_000_000 {
                    self.viable_cache.clear();
                }
                if let Some(entry) = self.viable_cache.get(&key) {
                    let (success, end_pos, node) = (entry.success, entry.end_pos, entry.to_node());
                    // A replayed outcome carries the cached dependency
                    // bound (rs#1253): everything below `end_pos + 1`.
                    self.note_read(end_pos as usize + 1);
                    break 'atom_body if success {
                        if consume_all && end_pos as usize != self.input.len() {
                            break 'atom_body Err(ParseError::Failed { position: pos });
                        }
                        Ok(AtomResult {
                            value: node,
                            end_pos: end_pos as usize,
                            capture_state: None,
                        })
                    } else {
                        break 'atom_body Err(ParseError::Failed { position: pos });
                    };
                }
                let result = self.parse_scoped_trivia_drain(atom_id, pos, consume_all);
                match &result {
                    Ok(r) if !self.trivia_drained && self.memo_reachable(r.end_pos) => {
                        let mut entry = CacheEntry::from_node(
                            pos as u32,
                            atom_id as u16,
                            r.end_pos as u32,
                            &r.value,
                            self.arena.generation(),
                        );
                        entry.set_consume_all(consume_all);
                        self.viable_cache.insert(key, entry);
                    }
                    Ok(_) => {}
                    Err(ref e)
                        if matches!(
                            e,
                            ParseError::InvalidGrammar { .. }
                                | ParseError::RecursionLimitExceeded { .. }
                        ) => {}
                    Err(_) if self.memo_reachable(pos) => {
                        let mut entry = CacheEntry::failure(pos as u32, atom_id as u16);
                        entry.set_consume_all(consume_all);
                        self.viable_cache.insert(key, entry);
                    }
                    Err(_) => {}
                }
                if consume_all && result.as_ref().is_ok_and(|r| r.end_pos != self.input.len()) {
                    break 'atom_body Err(ParseError::Failed { position: pos });
                }
                break 'atom_body result;
            }

            if self.compatibility == ParserCompatibility::Parslet {
                // Capture/dynamic effects must execute rather than replay a
                // value-only entry. Pure children still share the eager legacy
                // memo. Scope itself is uncached in Parslet's protocol.
                if dynamic_dependent
                    || matches!(
                        self.grammar.get_atom(atom_id),
                        Some(Atom::Scope { .. } | Atom::Named { .. } | Atom::Ignore { .. })
                    )
                {
                    let result = self.parse_scoped_trivia_drain(atom_id, pos, consume_all);
                    break 'atom_body self.legacy_consumption_guard(result, consume_all);
                }
                break 'atom_body self.try_atom_legacy(atom_id, pos, consume_all);
            }
            if dynamic_dependent {
                // Capture-context-dependent (GH-76): memo keyed by the
                // capture-state version. Within a stretch with no capture
                // mutations the version is stable, so repeated exploration
                // of the same (atom, position) replays — the packrat
                // absorption the dense cache provides everywhere else.
                // rs#174 round 2: key on the capture-state CONTENT
                // signature, not the mutation-history counter. Backtracking
                // churns the version on every store while the visible
                // captures converge back to identical content, so a
                // counter key missed on every attempt and the table
                // grammar re-explored exponentially (97.9s / 2.4GB on the
                // coradoc 4-cell repro). Two states with identical visible
                // captures are indistinguishable to a deterministic block,
                // so replay is sound — the same argument as the
                // dispatch-outcome cache below (rs#184).
                let capture_fp = super::dynamic::capture_signature(&self.capture_state);
                let key = (pos as u32, atom_id as u16, capture_fp, consume_all);
                if self.dyn_cache.len() > 2_000_000 {
                    self.dyn_cache.clear();
                }
                if let Some(entry) = self.dyn_cache.get(&key) {
                    let (success, end_pos, node) = (entry.success, entry.end_pos, entry.to_node());
                    // A replayed outcome carries the cached dependency
                    // bound (rs#1253): everything below `end_pos + 1`.
                    self.note_read(end_pos as usize + 1);
                    break 'atom_body if success {
                        if consume_all && end_pos as usize != self.input.len() {
                            break 'atom_body Err(ParseError::Failed { position: pos });
                        }
                        Ok(AtomResult {
                            value: node,
                            end_pos: end_pos as usize,
                            capture_state: None,
                        })
                    } else {
                        break 'atom_body Err(ParseError::Failed { position: pos });
                    };
                }
                let result = self.parse_scoped_trivia_drain(atom_id, pos, consume_all);
                match &result {
                    Ok(r) if !self.trivia_drained && self.memo_reachable(r.end_pos) => {
                        let mut entry = CacheEntry::from_node(
                            pos as u32,
                            atom_id as u16,
                            r.end_pos as u32,
                            &r.value,
                            self.arena.generation(),
                        );
                        entry.set_consume_all(consume_all);
                        self.dyn_cache.insert(key, entry);
                    }
                    Ok(_) => {}
                    Err(ref e)
                        if matches!(
                            e,
                            ParseError::InvalidGrammar { .. }
                                | ParseError::RecursionLimitExceeded { .. }
                        ) =>
                    {
                        // Runtime-level abort: never memoized,
                        // never a branch outcome — see the dense-path note.
                    }
                    Err(_) if self.memo_reachable(pos) => {
                        let mut entry = CacheEntry::failure(pos as u32, atom_id as u16);
                        entry.set_consume_all(consume_all);
                        self.dyn_cache.insert(key, entry);
                    }
                    Err(_) => {}
                }
                // consume_all is re-applied per application (mirrors the
                // dense path's outside-the-memo check); the raw result is
                // what gets cached.
                if consume_all && result.as_ref().is_ok_and(|r| r.end_pos != self.input.len()) {
                    break 'atom_body Err(ParseError::Failed { position: pos });
                }
                break 'atom_body result;
            }

            perf_count!(self.cache_lookup);
            let cache_hit = self
                .cache
                .get_ca(
                    pos as u32,
                    atom_id as u16,
                    self.arena.generation(),
                    consume_all,
                )
                .map(|e| (e.success, e.end_pos, e.to_node(), e.is_arena_persistent()));

            if let Some((success, end_pos, cached_node, is_snapshot)) = cache_hit {
                #[cfg(feature = "perf-counters")]
                if success {
                    self.perf.cache_hit_ok += 1;
                } else {
                    self.perf.cache_hit_fail += 1;
                }
                // A replayed outcome carries the cached dependency bound
                // (rs#1253): everything below `end_pos + 1`.
                self.note_read(end_pos as usize + 1);
                break 'atom_body if success {
                    // consume_all (mirrors the interpreter's Base#apply):
                    // ANY successful application must consume the whole
                    // input, else it is a failure — this is what lets root
                    // alternatives retry prefix branches. The check lives
                    // OUTSIDE the memo: the cached raw result replays, the
                    // requirement is re-applied per application.
                    if consume_all && end_pos as usize != self.input.len() {
                        break 'atom_body Err(ParseError::Failed { position: pos });
                    }
                    let value = if is_snapshot {
                        if self.snapshots_in_live {
                            // Retained data lives in this parse's arena
                            // (session-owned persistent output arena).
                            cached_node
                        } else {
                            match (self.snapshot_arena, &cached_node) {
                                (
                                    Some(snap),
                                    AstNode::Array { .. }
                                    | AstNode::Hash { .. }
                                    | AstNode::StringRef { .. },
                                ) => self.arena.adopt_node(snap, &cached_node),
                                _ => cached_node,
                            }
                        }
                    } else {
                        cached_node
                    };
                    Ok(AtomResult {
                        value,
                        end_pos: end_pos as usize,
                        capture_state: None,
                    })
                } else {
                    // Cached failure - this is important for PEG performance!
                    // Without caching failures, we'd re-parse failed alternatives every time
                    Err(ParseError::Failed { position: pos })
                };
            }

            // Parse uncached
            match self.parse_scoped_trivia_drain(atom_id, pos, consume_all) {
                Ok(result) => {
                    // consume_all universal check (see the cache-hit path)
                    if consume_all && result.end_pos != self.input.len() {
                        break 'atom_body Err(ParseError::Failed { position: pos });
                    }

                    // Outcomes spanning a trivia drain are not stored: the
                    // replay would carry the attached comments while the
                    // pending channel refills on retry, attaching the same
                    // unit twice (mark_cache_unsafe parity).
                    let eof_dependent = probe_eof_start.is_some_and(|start| {
                        self.probe.as_ref().is_some_and(|p| p.eof_events != start)
                    });
                    if !self.trivia_drained
                        && !self.probe.as_ref().is_some_and(|p| p.early_live)
                        && !eof_dependent
                        // The session's prefix parse retains successes
                        // strictly below the boundary only, so an entry
                        // ending at the input end would be inserted and
                        // dropped by the post-parse retention (rs#1040).
                        && !(probe_eof_start.is_some() && result.end_pos == self.input.len())
                        // The read-reach gate (rs#1253): only an outcome
                        // whose derivation read no byte past its end
                        // position survives the retention's prune safely.
                        && self.memo_reachable(result.end_pos)
                    {
                        // Cache successful result with inlined node data
                        let mut entry = CacheEntry::from_node(
                            pos as u32,
                            atom_id as u16,
                            result.end_pos as u32,
                            &result.value,
                            self.arena.generation(),
                        );
                        entry.set_consume_all(consume_all);
                        perf_count!(self.cache_insert_ok);
                        self.cache.insert(entry);
                    }

                    Ok(result)
                }
                Err(e) => {
                    // InvalidGrammar is a property of the RUNTIME, not of
                    // this branch: reaching a CustomRef means no native
                    // runtime can parse this artifact, and letting the
                    // failure act as a branch outcome would silently
                    // diverge from the Ruby interpreter (which evaluates
                    // the custom atom). Propagate it unmemoized — the FFI
                    // layer's interpreter recovery handles it. Resource limits
                    // likewise abort parsing rather than representing a mismatch.
                    if matches!(
                        e,
                        ParseError::InvalidGrammar { .. }
                            | ParseError::RecursionLimitExceeded { .. }
                    ) {
                        break 'atom_body Err(e);
                    }
                    if !self.probe.as_ref().is_some_and(|p| p.early_live)
                        // The read-reach gate (rs#1253): a failure whose
                        // derivation read past the failing byte would be
                        // shadowed across a rewind; not memoized.
                        && self.memo_reachable(pos)
                    {
                        // CRITICAL: Cache failures too!
                        // Without this, failed alternatives are re-parsed exponentially
                        // This is the key to packrat parser performance
                        let mut entry = CacheEntry::failure(pos as u32, atom_id as u16);
                        entry.set_consume_all(consume_all);
                        // The definitive-failure retention (rs#988): a failure
                        // whose derivation never consulted the input end is
                        // decided by the bytes before it, so it stays a
                        // failure under any extension. Marking it
                        // retained-persistent lets the session's retention
                        // keep it (and skips the arena generation check: a
                        // failure entry holds no arena data).
                        if !e.is_abort()
                            && self.probe.as_ref().is_some_and(|p| {
                                p.retain_definitive_failures
                                    && probe_eof_start == Some(p.eof_events)
                            })
                        {
                            entry.generation |= crate::portable::cache::RETAINED_PERSISTENT_BIT;
                        }
                        perf_count!(self.cache_insert_fail);
                        self.cache.insert(entry);
                    }
                    Err(e)
                }
            }
        };
        let atom_read_reach = self.read_reach;
        self.read_reach = saved_read_reach.max(atom_read_reach);
        if let Some(parent_failure) = parent_failure {
            if let Err(ParseError::Failed { position }) = &r {
                self.ensure_legacy_failure(atom_id, *position);
            }
            let own_failure = self.take_failure();
            self.restore_failure(parent_failure);
            if matches!(&r, Err(ParseError::Failed { .. })) {
                self.merge_owned_failure(own_failure);
            }
        }
        if self.track_max_end {
            if let Ok(result) = &r {
                if result.end_pos > self.max_end_pos {
                    self.max_end_pos = result.end_pos;
                }
                if let Some(p) = &mut self.probe {
                    if consume_all && result.end_pos == self.input.len() {
                        p.mark_eof_all();
                    }
                    if result.end_pos > p.boundary
                        && !p.touched_eof
                        && self.dbg_depth + 128 < self.governor.max_recursion_depth() as u64
                    {
                        p.early_live = true;
                    }
                }
            }
        }
        if self.leaf_watch {
            if let Ok(result) = &r {
                if matches!(result.value, AstNode::InputRef { .. }) {
                    self.leaf_trace
                        .push((atom_id as u16, pos as u32, result.end_pos as u32));
                }
            }
        }
        self.dbg_depth -= 1;
        if self.dbg_depth == 0 && matches!(&r, Err(ParseError::RecursionLimitExceeded { .. })) {
            // Successful children may have cached values before their captures
            // were rolled back by the abort. A retry must execute those captures.
            self.cache.clear();
            self.legacy_cache.clear();
            self.legacy_diagnostic_bytes = 0;
            self.pending_failure.clear();
            self.dyn_cache.clear();
            self.dynamic_outcomes.clear();
        }
        r
    }

    /// Install identities witnessed by the PARG compiler, before parsing.
    /// Structural equality alone cannot establish source object identity.
    pub(crate) fn set_legacy_rule_identity(&mut self, identity: &[usize]) {
        debug_assert_eq!(identity.len(), self.grammar.atoms.len());
        debug_assert!(identity.iter().all(|&id| id < identity.len()));
        self.legacy_memo_identity = identity.to_vec();
    }

    /// Parslet-compatible raw-outcome memoization. The consumption check
    /// deliberately runs after both cache lookup and raw outcome storage.
    /// Incomplete success is not stored as a failed raw application.
    fn try_atom_legacy(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let identity = self
            .legacy_memo_identity
            .get(atom_id)
            .copied()
            .unwrap_or(atom_id);
        let key = (identity, pos);
        let cached = self.legacy_cache.get(&key).filter(|entry| {
            !entry.outcome.success || entry.outcome.generation == self.arena.generation()
        });
        let result = if let Some(entry) = cached {
            let outcome = entry.outcome;
            if outcome.success {
                Ok(AtomResult {
                    value: outcome.to_node(),
                    end_pos: outcome.end_pos as usize,
                    capture_state: None,
                })
            } else {
                let failure = entry.failure.clone();
                if let Some(failure) = failure {
                    self.merge_owned_failure(*failure);
                }
                Err(ParseError::Failed {
                    position: match self.diagnostics_policy {
                        DiagnosticsPolicy::Legacy => self.deepest_failure_pos,
                        DiagnosticsPolicy::Pending => self.pending_failure.deepest,
                    },
                })
            }
        } else {
            let result = self.parse_scoped_trivia_drain(atom_id, pos, consume_all);
            let entry = match &result {
                Ok(parsed) if !self.trivia_drained => Some(LegacyCacheEntry {
                    outcome: CacheEntry::from_node(
                        pos as u32,
                        atom_id as u16,
                        parsed.end_pos as u32,
                        &parsed.value,
                        self.arena.generation(),
                    ),
                    failure: None,
                }),
                Err(ParseError::Failed { position }) if !self.trivia_drained => {
                    self.ensure_legacy_failure(atom_id, *position);
                    Some(LegacyCacheEntry {
                        outcome: CacheEntry::failure(pos as u32, atom_id as u16),
                        failure: Some(Box::new(self.snapshot_failure())),
                    })
                }
                _ => None, // Runtime aborts and effect-spanning outcomes are not memoized.
            };
            if let Some(entry) = entry {
                self.legacy_diagnostic_bytes += entry.payload_memory_usage();
                if let Some(previous) = self.legacy_cache.insert(key, entry) {
                    self.legacy_diagnostic_bytes -= previous.payload_memory_usage();
                }
            }
            result
        };
        self.legacy_consumption_guard(result, consume_all)
    }

    fn legacy_consumption_guard(
        &mut self,
        result: Result<AtomResult, ParseError>,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        if let Ok(parsed) = &result {
            if consume_all && parsed.end_pos != self.input.len() {
                // Base#unconsumed_error points at the unconsumed suffix,
                // and its raw success remains reusable as a prefix.
                self.clear_failure_state();
                self.note_failure(parsed.end_pos, "end of input".to_string());
                return Err(ParseError::Failed {
                    position: parsed.end_pos,
                });
            }
        }
        result
    }

    fn snapshot_legacy_failure(&self) -> LegacyFailure {
        LegacyFailure {
            position: self.deepest_failure_pos,
            present: self.has_failure,
            labels: self.expected_labels.clone(),
            ranks: self.ranked_failures.clone(),
        }
    }

    fn take_legacy_failure(&mut self) -> LegacyFailure {
        LegacyFailure {
            position: std::mem::take(&mut self.deepest_failure_pos),
            present: std::mem::take(&mut self.has_failure),
            labels: std::mem::replace(
                &mut self.expected_labels,
                self.empty_legacy_failure.labels.clone(),
            ),
            ranks: std::mem::replace(
                &mut self.ranked_failures,
                self.empty_legacy_failure.ranks.clone(),
            ),
        }
    }

    fn restore_legacy_failure(&mut self, failure: LegacyFailure) {
        self.deepest_failure_pos = failure.position;
        self.has_failure = failure.present;
        self.expected_labels = failure.labels;
        self.expected_label_hashes = None;
        self.ranked_failures = failure.ranks;
    }

    fn clear_legacy_failure(&mut self) {
        self.deepest_failure_pos = 0;
        self.has_failure = false;
        self.expected_labels = self.empty_legacy_failure.labels.clone();
        self.expected_label_hashes = None;
        self.ranked_failures = self.empty_legacy_failure.ranks.clone();
        self.deepest_rule_path.clear();
    }

    /// Application frames and memo entries already own canonical diagnostics.
    /// An empty parent can take their buffers directly: replaying every label
    /// cloned the same large cause set at each enclosing failed application.
    fn merge_owned_legacy_failure(&mut self, failure: LegacyFailure) {
        if !self.has_failure && self.ranked_failures.is_empty() {
            self.restore_legacy_failure(failure);
        } else {
            self.merge_legacy_failure(&failure);
        }
    }

    fn merge_legacy_failure(&mut self, failure: &LegacyFailure) {
        for (position, labels) in failure.ranks.iter() {
            if labels.is_empty() {
                continue;
            }

            if !self.has_failure || *position > self.deepest_failure_pos {
                self.has_failure = true;
                self.deepest_failure_pos = *position;
                self.capture_rule_path();
                self.expected_labels = self.empty_legacy_failure.labels.clone();
                self.expected_label_hashes = None;
            }
            if *position == self.deepest_failure_pos {
                Self::extend_failure_labels(
                    std::sync::Arc::make_mut(&mut self.expected_labels),
                    labels,
                );
                self.expected_label_hashes = None;
            }
            let ranks = std::sync::Arc::make_mut(&mut self.ranked_failures);
            match ranks.iter_mut().find(|(p, _)| p == position) {
                Some((_, current)) => Self::extend_failure_labels(current, labels),
                None => {
                    let mut current = Vec::new();
                    Self::extend_failure_labels(&mut current, labels);
                    ranks.push((*position, current));
                    ranks.sort_by_key(|a| std::cmp::Reverse(a.0));
                    ranks.truncate(MAX_RANKED_FAILURES);
                }
            }
        }
    }

    // -- policy-dispatching frame ops (rs#498) --------------------------
    // Every diagnostics-state boundary crossing (application frames,
    // memo entries, dynamic fragments) goes through these; the variant
    // matches the parser's selected policy by construction.

    fn snapshot_failure(&self) -> FailureFrame {
        match self.diagnostics_policy {
            DiagnosticsPolicy::Legacy => FailureFrame::Legacy(self.snapshot_legacy_failure()),
            DiagnosticsPolicy::Pending => {
                FailureFrame::Pending(Box::new(self.pending_failure.clone()))
            }
        }
    }

    fn take_failure(&mut self) -> FailureFrame {
        match self.diagnostics_policy {
            DiagnosticsPolicy::Legacy => FailureFrame::Legacy(self.take_legacy_failure()),
            DiagnosticsPolicy::Pending => {
                FailureFrame::Pending(Box::new(self.pending_failure.take()))
            }
        }
    }

    fn restore_failure(&mut self, frame: FailureFrame) {
        match frame {
            FailureFrame::Legacy(failure) => self.restore_legacy_failure(failure),
            FailureFrame::Pending(failure) => {
                self.pending_failure = *failure;
                self.expected_label_hashes = None;
            }
        }
    }

    fn clear_failure_state(&mut self) {
        match self.diagnostics_policy {
            DiagnosticsPolicy::Legacy => self.clear_legacy_failure(),
            DiagnosticsPolicy::Pending => {
                self.pending_failure.clear();
                self.deepest_rule_path.clear();
            }
        }
    }

    fn merge_owned_failure(&mut self, frame: FailureFrame) {
        match frame {
            FailureFrame::Legacy(failure) => self.merge_owned_legacy_failure(failure),
            // The legacy move-into-empty fast path buys nothing here:
            // pending frames are inline labels, and the note path's
            // hash dedup makes replay as cheap as a move.
            FailureFrame::Pending(ref failure) => self.pending_failure.merge(failure),
        }
    }

    fn merge_failure(&mut self, frame: &FailureFrame) {
        match frame {
            FailureFrame::Legacy(failure) => self.merge_legacy_failure(failure),
            FailureFrame::Pending(ref failure) => self.pending_failure.merge(failure),
        }
    }

    /// Parse-end materialization under the pending policy: the legacy
    /// read shapes (`failure_diagnostics`, `failure_wire`,
    /// `failure_ranks`) and the deepest-position scalars populate from
    /// the pending store exactly once. A parse that noted nothing
    /// materializes nothing beyond empty vectors.
    fn sync_failure_surface(&mut self) {
        let failure = if self.failure_reporter == FailureReporter::Deepest {
            &self.reporter_failure
        } else if self.diagnostics_policy == DiagnosticsPolicy::Pending {
            &self.pending_failure
        } else {
            return;
        };
        self.has_failure = failure.present;
        self.deepest_failure_pos = failure.deepest;
        self.expected_labels = Arc::new(failure.deepest_labels());
        self.expected_label_hashes = None;
        self.ranked_failures = Arc::new(failure.materialize_ranks());
    }

    /// The deepest-set dedup probe: O(1) via the shadow index, with the
    /// linear verify only on a hash hit (collision safety). The shadow
    /// rebuilds lazily after any wholesale buffer replacement.
    fn label_seen(&mut self, label: &str) -> bool {
        if self.expected_label_hashes.is_none() {
            let mut shadow = LabelHashes::default();
            for existing in self.expected_labels.iter() {
                shadow.insert(existing);
            }
            self.expected_label_hashes = Some(Box::new(shadow));
        }
        let hit = self
            .expected_label_hashes
            .as_ref()
            .is_some_and(|shadow| shadow.contains(label));
        if !hit {
            return false;
        }
        self.expected_labels
            .iter()
            .any(|l| Self::same_label(l, label))
    }

    /// Merge speculative causes in their original order. Replaying one label
    /// at a time repeatedly scanned the growing vectors and cloned even labels
    /// already present, making large alternative sets quadratic on success too.
    fn extend_failure_labels(current: &mut Vec<String>, incoming: &[String]) {
        if incoming.len() <= 8 {
            for label in incoming {
                if !current.contains(label) {
                    current.push(label.clone());
                }
            }
            return;
        }

        let mut seen: std::collections::HashSet<&str> =
            current.iter().map(String::as_str).collect();
        let additions: Vec<_> = incoming
            .iter()
            .filter(|label| seen.insert(label.as_str()))
            .cloned()
            .collect();
        drop(seen);
        current.extend(additions);
    }

    fn ensure_legacy_failure(&mut self, atom_id: usize, position: usize) {
        let have = match self.diagnostics_policy {
            DiagnosticsPolicy::Legacy => self.has_failure,
            DiagnosticsPolicy::Pending => self.pending_failure.present,
        };
        if !have {
            self.note_failure(
                position,
                self.describe_atom_failure(self.grammar.get_atom(atom_id), position),
            );
        }
    }

    /// Runs the uncached parse with the trivia-drain flag scoped to
    /// this span: a nested frame ORs its drain upward, so every
    /// enclosing memo store whose outcome spans the drain is skipped
    /// too (the interpreter's storable_outcome? unsafe-events
    /// discipline, ported).
    #[inline]
    fn parse_scoped_trivia_drain(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let saved = self.trivia_drained;
        self.trivia_drained = false;
        let result = self.parse_atom_uncached(atom_id, pos, consume_all);
        let drained = self.trivia_drained;
        self.trivia_drained = saved || drained;
        result
    }

    #[inline]
    fn parse_atom_uncached(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        if !self.prof_on {
            return self.parse_atom_uncached_inner(atom_id, pos, consume_all);
        }
        let t0 = std::time::Instant::now();
        self.prof_calls += 1;
        let r = self.parse_atom_uncached_inner(atom_id, pos, consume_all);
        self.prof_derive_ns += t0.elapsed().as_nanos() as u64;
        r
    }

    /// The derivation diagnostic: nanoseconds accumulated inside
    /// parse_atom_uncached while `prof_on` (the deep-probe decompose
    /// instrument).
    pub fn prof_derive_ns(&self) -> u64 {
        self.prof_derive_ns
    }

    /// parse_atom_uncached calls accumulated while `prof_on`.
    pub fn prof_calls(&self) -> u64 {
        self.prof_calls
    }

    /// Arm the derivation-ns accumulator (diagnostics only).
    pub fn set_prof(&mut self, on: bool) {
        self.prof_on = on;
        if on {
            self.prof_derive_ns = 0;
            self.prof_calls = 0;
        }
    }

    fn parse_atom_uncached_inner(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        match self.grammar.get_atom(atom_id) {
            Some(atom) => match atom {
                Atom::Str { pattern } => self.parse_str(pattern, pos),
                Atom::Re { pattern } => self.parse_re(atom_id, pattern, pos),
                Atom::Sequence { atoms } => self.parse_sequence(atom_id, atoms, pos, consume_all),
                Atom::Alternative { atoms } => self.parse_alternative(atoms, pos, consume_all),
                Atom::Repetition {
                    atom,
                    min,
                    max,
                    tag,
                } => {
                    // `atom` is the repetition's BODY id — the spine
                    // watch keys on bodies (Spine::body), since the
                    // general loop itself receives the body id.
                    let watched = self.spine_watch_bodies.contains(atom);
                    if !watched {
                        return self.parse_repetition(
                            *atom,
                            *min,
                            *max,
                            *tag,
                            pos,
                            consume_all,
                            false,
                        );
                    }
                    self.spine_frames.push(Vec::new());
                    if self.leaf_watch {
                        self.leaf_frames.push(Vec::new());
                        self.leaf_marks.push(self.leaf_trace.len());
                    }
                    let result =
                        self.parse_repetition(*atom, *min, *max, *tag, pos, consume_all, true);
                    let frame = self.spine_frames.pop().unwrap_or_default();
                    let leaf_frame = if self.leaf_watch {
                        self.leaf_marks.pop();
                        self.leaf_frames.pop().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    if result.is_ok() && !frame.is_empty() {
                        let depth = 1 + self.spine_frames.len();
                        self.spine_records.push((*atom, pos as u32, depth, frame));
                        if self.leaf_watch {
                            // 1:1 parallel with spine_records (the
                            // session pairs by run index): pushed even
                            // when empty.
                            self.leaf_records.push((*atom, leaf_frame));
                        }
                    }
                    result
                }
                Atom::LazyRepetition {
                    atom,
                    min,
                    max,
                    tag,
                } => {
                    // Standalone minimal match: exactly `min` iterations
                    // (parsanol-ruby#641). Continuation-aware expansion is
                    // driven by the enclosing Sequence.
                    let _ = max;
                    self.parse_repetition(*atom, *min, Some(*min), *tag, pos, consume_all, false)
                }
                Atom::Named { name, atom } => {
                    self.parse_named(atom_id, name, *atom, pos, consume_all)
                }
                Atom::Entity { atom } => {
                    self.enter_recursive()?;
                    let pushed = self.push_rule_if_named(*atom);
                    let result = self.try_atom_impl(*atom, pos, consume_all);
                    if pushed {
                        self.rule_stack.pop();
                    }
                    self.exit_recursive();
                    result
                }
                Atom::Lookahead { atom, positive } => {
                    self.parse_lookahead(*atom, *positive, pos, consume_all)
                }
                Atom::Viable {} => self.parse_viable(pos),
                Atom::Cut => Ok(AtomResult {
                    value: AstNode::Nil,
                    end_pos: pos,
                    capture_state: None,
                }),
                Atom::Ignore { atom } => {
                    let result = self.try_atom_impl(*atom, pos, consume_all)?;
                    Ok(AtomResult {
                        value: AstNode::Nil,
                        end_pos: result.end_pos,
                        capture_state: None,
                    })
                }
                Atom::Trivia { atom } => {
                    // rs#172: failures inside injected trivia never
                    // surface — note_failure is suppressed while the
                    // depth is positive, so deepest-failure positions
                    // and expected sets point at real content.
                    self.trivia_depth += 1;
                    let result = self.try_atom_impl(*atom, pos, consume_all);
                    self.trivia_depth -= 1;
                    let result = result?;
                    Ok(AtomResult {
                        value: AstNode::Nil,
                        end_pos: result.end_pos,
                        capture_state: None,
                    })
                }
                Atom::TriviaCapture {
                    atom,
                    rules,
                    whitespace,
                } => {
                    // parsanol-ruby#152: Trivia semantics plus a
                    // recording pass — comment-shaped units (matched
                    // text leading with a declared marker) go to the
                    // pending channel for the next Named capture.
                    // parsanol-ruby#180: a declared whitespace kind
                    // records marker-less units verbatim (the
                    // source-preserving mode).
                    self.trivia_depth += 1;
                    let result = self.try_atom_impl(*atom, pos, consume_all);
                    self.trivia_depth -= 1;
                    let result = result?;
                    if result.end_pos > pos {
                        let text = self.input_span(pos, result.end_pos);
                        let stripped = text.trim_start();
                        if let Some((_, label)) = rules
                            .iter()
                            .find(|(marker, _)| stripped.starts_with(marker.as_str()))
                        {
                            // The offset must agree with the recorded
                            // content as a slice of the input: trimmed
                            // marker text starts after the unit's
                            // leading whitespace, not at the wrapper.
                            let trimmed = stripped.trim();
                            let unit_start = pos + (text.len() - stripped.len());
                            self.pending_trivia.push((
                                label.clone(),
                                trimmed.to_string(),
                                unit_start as u32,
                            ));
                        } else if let Some(kind) = whitespace {
                            self.pending_trivia
                                .push((kind.clone(), text.to_string(), pos as u32));
                        }
                    }
                    Ok(AtomResult {
                        value: AstNode::Nil,
                        end_pos: result.end_pos,
                        capture_state: None,
                    })
                }
                Atom::Constant { value } => {
                    // coradoc-markdown Output parity: empty match that
                    // yields the wire constant.
                    let node = if self.value_free {
                        AstNode::Nil
                    } else {
                        self.store_constant(value)
                    };
                    Ok(AtomResult {
                        value: node,
                        end_pos: pos,
                        capture_state: None,
                    })
                }
                Atom::Lookbehind { look, positive } => {
                    // coradoc-markdown precedes?/does_not_precede?
                    // parity: the behind-window test, consume nothing.
                    // Literal compares a fixed byte window; Regex is
                    // searched in the preceding text and must end at
                    // the position (class-based, multibyte,
                    // variable-length — the flanking form).
                    // Read-reach (rs#1253): the behind-window reads the
                    // bytes before `pos` (all below it).
                    self.note_read(pos.min(self.input.len()));
                    let matched = match look {
                        LookSpec::Literal { count, pattern } => {
                            let count = *count as usize;
                            pos >= count
                                && &self.input_bytes[pos - count..pos] == pattern.as_bytes()
                        }
                        LookSpec::Regex { source } => {
                            let anchored = format!("(?:{})\\z", source);
                            match crate::portable::regex_cache::get_or_compile(&anchored) {
                                // `pos` inside a multi-byte character (a
                                // recovery-scan probe offset, rs#1111) has
                                // no preceding text to end at: no match.
                                Some(re) => self.input.get(..pos).is_some_and(|b| re.is_match(b)),
                                None => false,
                            }
                        }
                    };
                    if matched == *positive {
                        Ok(AtomResult {
                            value: AstNode::Nil,
                            end_pos: pos,
                            capture_state: None,
                        })
                    } else {
                        Err(ParseError::Failed { position: pos })
                    }
                }
                Atom::WordBoundary { positive } => {
                    // parsanol-ruby#642: the zero-width word-boundary
                    // predicate. Same definition as the Ruby atom and
                    // the VM instruction: the documented `\w` set, both
                    // neighbouring code points, out-of-input = non-word.
                    // Read-reach (rs#1253): the predicate inspects the
                    // codepoint at `pos` (and the one before it).
                    let end = match self.input_bytes.get(pos) {
                        Some(&b) => pos + utf8_char_len(b),
                        None => pos,
                    }
                    .min(self.input.len());
                    self.note_read(end);
                    let matched = crate::portable::char_class::parg_word_boundary(self.input, pos);
                    if matched == *positive {
                        Ok(AtomResult {
                            value: AstNode::Nil,
                            end_pos: pos,
                            capture_state: None,
                        })
                    } else {
                        Err(ParseError::Failed { position: pos })
                    }
                }
                Atom::Custom { id } => self.parse_custom(*id, pos),
                Atom::Capture { name, atom } => self.parse_capture(name, *atom, pos, consume_all),
                Atom::Scope { atom } => self.parse_scope(*atom, pos, consume_all),
                Atom::Dynamic { callback_id } => self.parse_dynamic(*callback_id, pos),
                Atom::StateSet { slot, value, expr } => {
                    self.parse_state_set(slot, value, expr, pos, consume_all)
                }
                Atom::StatePush { slot, value, expr } => {
                    self.parse_state_push(slot, value, expr, pos, consume_all)
                }
                Atom::StatePop { slot } => self.parse_state_stack_op(slot, pos, StackOp::Pop),
                Atom::StatePeek { slot } => self.parse_state_stack_op(slot, pos, StackOp::Peek),
                Atom::StateShift { slot } => self.parse_state_stack_op(slot, pos, StackOp::Shift),
                Atom::StateInc { slot } => self.parse_state_counter(slot, 1, pos),
                Atom::StateDec { slot } => self.parse_state_counter(slot, -1, pos),
                Atom::StateCount { slot, value } => self.parse_state_count(slot, *value, pos),
                Atom::StateCopy { src, dst } => self.parse_state_copy(src, dst, pos),
                Atom::StateEq { slot, value } => self.parse_state_eq(slot, value, pos),
                Atom::StateMatch { slot } => self.parse_state_match(
                    slot,
                    pos,
                    self.ascii_state_match_atoms
                        .get(atom_id)
                        .copied()
                        .unwrap_or(false),
                ),
                Atom::StateSwitch {
                    slot,
                    arms,
                    default,
                    arm_targets,
                    default_target,
                } => self.parse_state_switch(
                    slot,
                    arms,
                    default,
                    arm_targets,
                    default_target,
                    pos,
                    consume_all,
                ),
                Atom::StateMapSet {
                    slot,
                    key,
                    value,
                    expr,
                } => self.parse_state_map_set(slot, key, value, expr, pos, consume_all),
                Atom::StateMapMatch { slot, key } => self.parse_state_map_match(slot, key, pos),
                Atom::StateMapEq { slot, key, value } => {
                    self.parse_state_map_eq(slot, key, value, pos)
                }
                Atom::StateSwitchCond {
                    slot,
                    key,
                    arms,
                    default,
                    default_target,
                } => self.parse_state_switch_cond(
                    slot,
                    key,
                    arms,
                    default,
                    default_target,
                    pos,
                    consume_all,
                ),
                Atom::StateSeed { defaults, atom } => {
                    self.parse_state_seed(defaults, *atom, pos, consume_all)
                }
                Atom::Tokens { layer, atom } => self.parse_tokens(layer, *atom, pos, consume_all),
                Atom::Token { name } => self.parse_token(name, pos),
                Atom::CustomRef { .. } => Err(ParseError::InvalidGrammar {
                    reason: "PARG custom atoms are Ruby-tier: this artifact \
                             carries a `dynamic` flag and parses on a \
                             Ruby runtime (parsanol-ruby#129)"
                        .to_string(),
                }),
            },
            None => Err(ParseError::Internal {
                message: "Invalid atom ID".to_string(),
            }),
        }
    }

    // ========================================================================
    // Atom Parsers
    // ========================================================================

    #[inline]
    /// Record a terminal failure for cause diagnostics. Only the
    /// deepest position's expectations are kept, mirroring how the
    /// Ruby engine's reporter collects the expected set.
    /// The structured failure wire (F7): the deepest position any
    /// terminal failed at, with the expected-set collected there.
    /// C4: all distinct failure positions (deepest first), each with its
    /// expected-set — ranked multi-error reporting.
    pub fn failure_ranks(&self) -> &[(usize, Vec<String>)] {
        &self.ranked_failures
    }

    /// The structured failure wire (F7/C11): the deepest failure position
    /// with its expected-set, when the parse failed.
    /// Enable furthest-success tracking for a recovery pass.
    #[inline]
    pub fn set_track_max_end(&mut self, on: bool) {
        self.track_max_end = on;
        if !on {
            self.max_end_pos = 0;
        }
    }

    /// Enable partial-tree collection for a recovery pass (TODO.sota/1
    /// R1.5). Failure paths only — success paths never touch the stash.
    #[inline]
    pub fn set_collect_partial(&mut self, on: bool) {
        self.collect_partial = on;
        if !on {
            self.partial_stash = None;
        }
    }

    /// The deepest repetition prefix matched before the failure, as
    /// `(end_pos, items, tag)` — valid only after a parse run with
    /// [`Self::set_collect_partial`] enabled.
    pub fn take_partial_stash(&mut self) -> Option<(usize, Vec<AstNode>, RepetitionTag)> {
        self.partial_stash.take()
    }

    /// Stash a ROOT-LEVEL repetition's matched prefix on a failure
    /// path (`start == 0`: the MVP scope is the root-level partial
    /// tree — inner repetitions win on depth but are not roots), and
    /// only when it reaches further than the current stash.
    fn stash_partial(&mut self, start: usize, end: usize, items: &[AstNode], tag: RepetitionTag) {
        if !self.collect_partial || start != 0 {
            return;
        }
        let better = match &self.partial_stash {
            Some((best_end, _, _)) => end > *best_end,
            None => !items.is_empty(),
        };
        if better {
            self.partial_stash = Some((end, items.to_vec(), tag));
        }
    }

    /// Session/probe parsers keep their callers' retained memo entries
    /// across an incomplete parse: a failed-branch arena rollback bumps
    /// the arena generation, which invalidates the pool-backed successes
    /// the retention keeps (rs#982). With this set, failed alternatives
    /// leave their arena cells for the caller's checkpoint rollback
    /// instead (the cache protects against stale pool indices).
    #[inline]
    pub(crate) fn disable_arena_rollback(&mut self) {
        self.rollback_on_failure = false;
        self.strict_rollback_on_failure = false;
    }

    /// Switch to outcome-only derivation (rs#1040). The parser keeps
    /// every success/failure, end position and probe observation the
    /// same, but composites return `AstNode::Nil` without storing tag
    /// arrays, named hashes or capture scopes. Only for pure-combinator
    /// grammars whose result value the caller ignores (`leaf_certificate`
    /// in the constrained-decoding session oracle).
    #[inline]
    pub(crate) fn set_value_free(&mut self, on: bool) {
        self.value_free = on;
    }

    /// Whether a capture scope is needed for the work being done: never
    /// in value-free mode, and inside a continuation probe only when the
    /// grammar can observe the capture store (rs#1210).
    #[inline]
    fn capture_scopes_needed(&self) -> bool {
        !self.value_free && !(self.probe_depth > 0 && !self.capture_sensitive)
    }

    /// Capture-scope push, skipped in value-free mode (the pure
    /// combinators that enable it carry no capture/state atom) and
    /// inside a capture-inert continuation probe (rs#1210).
    fn push_value_scope(&mut self) -> Result<(), ParseError> {
        if !self.capture_scopes_needed() {
            Ok(())
        } else {
            self.capture_state.try_push_scope()
        }
    }

    /// The furthest position any successful atom match ended (valid
    /// only while `track_max_end` was enabled for the parse).
    #[inline]
    pub fn max_end_pos(&self) -> usize {
        self.max_end_pos
    }

    /// Record that the current derivation observed the input bytes up
    /// to `end` (exclusive) — the read-reach frontier (rs#1253). Only
    /// probe parses (the constrained-decoding session's prefix and
    /// probe parses) keep a cache across inputs, so only they pay the
    /// accounting; an ordinary or incremental parse leaves it at zero.
    #[inline]
    fn note_read(&mut self, end: usize) {
        if self.probe.is_some() && end > self.read_reach {
            self.read_reach = end;
        }
    }

    /// The memo-insert gate (rs#1253): an outcome ending at `end_pos`
    /// may be memoized only when its derivation read no byte past
    /// `end_pos` itself (read extent `<= end_pos + 1`). The session
    /// retention's prune keeps entries with `end_pos < lcp`, so the
    /// read extent `<= end_pos + 1 <= lcp` is exactly what keeps the
    /// entry sound when the next step's prefix diverges: every byte
    /// the outcome depended on lies below the common prefix. An
    /// outcome that read further (a repetition body that consumed
    /// bytes before failing, an alternative's long failed branch, a
    /// zero-width predicate that inspected ahead) is simply not
    /// memoized, so no stale entry can shadow the re-derived parse.
    ///
    /// The gate applies to probe parses only: the session oracle's
    /// retention (`retain_prefix_successes` + `prune_before(lcp)`) is
    /// the one consumer that reuses a cache across different inputs.
    /// Ordinary parses have a fresh cache per input and the incremental
    /// parser edits its own cache through the pre-parse splice passes,
    /// so their memo behavior is unchanged.
    #[inline]
    fn memo_reachable(&self, end_pos: usize) -> bool {
        self.probe.is_none() || self.read_reach <= end_pos + 1
    }

    /// The deepest failure position and its expected labels, when the
    /// last parse attempt recorded a failure.
    pub fn failure_wire(&self) -> Option<(usize, Vec<String>)> {
        if self.has_failure {
            Some((
                self.deepest_failure_pos,
                self.expected_labels.as_ref().clone(),
            ))
        } else {
            None
        }
    }

    fn note_failure(&mut self, pos: usize, label: String) {
        self.note_failure_ref(pos, &label);
    }

    /// Record a terminal failure from a borrowed label. Allocates only
    /// when the failure is kept: most failures (a negative lookahead's
    /// probe, an alternative's first branch) land at or behind positions
    /// already recorded, and a position that cannot enter the bounded
    /// ranked list is dropped before any label is copied.
    /// A TERMINAL atom failure's note (the hot path). Under the
    /// deferred mode only the deepest position is tracked — an integer
    /// compare per failed attempt — and the labels, ranks and recovery
    /// stash are collected by `collect_failure_surface` when the root
    /// fails. The direct `note_failure`/`note_failure_ref` APIs keep
    /// the full bookkeeping (the legacy replay and the diagnostics
    /// tests drive them).
    fn note_terminal_failure(&mut self, pos: usize, label: &str) {
        if self.probe.is_some() {
            return;
        }
        if self.defer_labels {
            perf_count!(self.note_failure);
            if self.failure_reporter == FailureReporter::Deepest && self.trivia_depth == 0 {
                let new_deepest =
                    !self.reporter_failure.present || pos > self.reporter_failure.deepest;
                self.reporter_failure.note_position(pos);
                if new_deepest {
                    self.capture_reporter_rule_path();
                }
            }
            if self.diagnostics_policy == DiagnosticsPolicy::Pending {
                let new_deepest =
                    !self.pending_failure.present || pos > self.pending_failure.deepest;
                self.pending_failure.note_position(pos);
                if new_deepest {
                    self.capture_rule_path();
                }
            } else if !self.has_failure || pos > self.deepest_failure_pos {
                self.has_failure = true;
                self.deepest_failure_pos = pos;
                self.capture_rule_path();
            }
            return;
        }
        self.note_failure_ref(pos, label);
    }

    fn note_failure_ref(&mut self, pos: usize, label: &str) {
        perf_count!(self.note_failure);
        // The Ruby Context does not call its reporter for injected trivia.
        // These notes survive successful speculative frames. Cached failures
        // were already observed when first evaluated in this same pass.
        if self.failure_reporter == FailureReporter::Deepest && self.trivia_depth == 0 {
            let new_deepest = !self.reporter_failure.present || pos > self.reporter_failure.deepest;
            self.reporter_failure.note(pos, label);
            if new_deepest {
                self.capture_reporter_rule_path();
            }
        }
        // rs#498: the pending policy keeps note-ordered inline labels
        // with hash-first per-position dedup; the legacy buffer work
        // below runs only under the legacy policy.
        if self.diagnostics_policy == DiagnosticsPolicy::Pending {
            let new_deepest = !self.pending_failure.present || pos > self.pending_failure.deepest;
            self.pending_failure.note(pos, label);
            if new_deepest {
                self.capture_rule_path();
            }
            return;
        }
        // rs#171: the deepest POSITION is tracked regardless of trivia
        // nesting — the ruby engine's deepest-failure reporting sees
        // failures inside injected trivia (their terminals fail at
        // real positions after leading trivia matched), and gating the
        // position collapsed native reports to the root sequence
        // (parsanol-ruby#171). Trivia still affects rendering
        // downstream.
        // The deepest set decides ONCE whether the label is new there; the
        // ranked list's deepest entry mirrors that set (note, merge,
        // restore and clear keep them paired), so it must not rescan its
        // labels. A keyword grammar notes every alternative at one
        // position: the rescans made the note quadratic in the
        // alternative count (a 1,024-way choice: 26x the deferred pass).
        let mut deepest_new = false;
        if !self.has_failure || pos > self.deepest_failure_pos {
            self.has_failure = true;
            self.deepest_failure_pos = pos;
            self.capture_rule_path();
            match std::sync::Arc::get_mut(&mut self.expected_labels) {
                Some(labels) => Self::replace_with_label(labels, label),
                None => self.expected_labels = std::sync::Arc::new(vec![label.to_owned()]),
            }
            self.expected_label_hashes = None;
            deepest_new = true;
        } else if pos == self.deepest_failure_pos && !self.label_seen(label) {
            std::sync::Arc::make_mut(&mut self.expected_labels).push(label.to_owned());
            if let Some(shadow) = self.expected_label_hashes.as_mut() {
                shadow.insert(label);
            }
            deepest_new = true;
        }
        if pos == self.deepest_failure_pos && !deepest_new {
            // Already held by the set and by its mirror.
            return;
        }
        // C4: keep every distinct position for ranked multi-error
        // reporting; the deepest entry mirrors failure_wire.
        let ranks = std::sync::Arc::make_mut(&mut self.ranked_failures);
        // A full list whose last entry is deeper cannot hold `pos` (entries
        // are descending) and would drop it: skip the scan.
        if ranks.len() >= MAX_RANKED_FAILURES && ranks.last().is_some_and(|(p, _)| *p > pos) {
            return;
        }
        match ranks.iter_mut().find(|(p, _)| *p == pos) {
            Some((_, labels)) => {
                let new = if pos == self.deepest_failure_pos {
                    deepest_new
                } else {
                    !labels.iter().any(|l| Self::same_label(l, label))
                };
                if new {
                    labels.push(label.to_owned());
                }
            }
            None => {
                // Descending by position: a full list whose last entry is
                // already deeper would truncate this one straight away.
                if ranks.len() >= MAX_RANKED_FAILURES && ranks.last().is_some_and(|(p, _)| *p > pos)
                {
                    return;
                }
                // The entry about to fall off the end donates its buffers.
                let mut labels = if ranks.len() >= MAX_RANKED_FAILURES {
                    ranks.pop().map(|(_, l)| l).unwrap_or_default()
                } else {
                    Vec::new()
                };
                Self::replace_with_label(&mut labels, label);
                let at = ranks.partition_point(|(p, _)| *p > pos);
                ranks.insert(at, (pos, labels));
            }
        }
    }

    /// Label equality without a memcmp call for the short labels that
    /// dominate (`'x'`, `[0-9]`): the call outweighs the compare.
    #[inline(always)]
    fn same_label(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        if a.len() > 16 {
            return a == b;
        }
        let mut diff = 0u8;
        for i in 0..a.len() {
            diff |= a[i] ^ b[i];
        }
        diff == 0
    }

    /// Make `labels` exactly `[label]`, reusing its existing allocations.
    fn replace_with_label(labels: &mut Vec<String>, label: &str) {
        labels.truncate(1);
        match labels.first_mut() {
            Some(first) => {
                first.clear();
                first.push_str(label);
            }
            None => labels.push(label.to_owned()),
        }
    }

    /// A failed terminal's read extent (stage 3): the bytes this
    /// attempt looked at, so a leaf whose interior a failed attempt
    /// ever read stays contested for the fast path (obligation O5).
    #[inline]
    fn mark_failed_read(&mut self, start: usize, end: usize) {
        let body = self.rep_body_attempts.last().copied();
        if let Some(marks) = &mut self.read_marks {
            match body {
                Some((atom, bpos)) if start == bpos => marks.record_body(start, end, atom),
                _ => marks.record(start, end),
            }
        }
    }

    /// `'pattern'` failure label for a literal, built in a reusable buffer.
    fn note_str_failure(&mut self, pos: usize, pattern: &str) {
        if self.probe.is_some() {
            return;
        }
        let mut label = std::mem::take(&mut self.label_buf);
        label.clear();
        label.push('\'');
        label.push_str(pattern);
        label.push('\'');
        self.note_terminal_failure(pos, &label);
        self.label_buf = label;
    }

    #[inline]
    fn parse_str(&mut self, pattern: &str, pos: usize) -> Result<AtomResult, ParseError> {
        let pattern_bytes = pattern.as_bytes();
        let pattern_len = pattern_bytes.len();
        let end = pos + pattern_len;

        if end > self.input.len() {
            if let Some(p) = &mut self.probe {
                let avail = self.input.len().saturating_sub(pos);
                if self.input_bytes[pos..self.input.len()] == pattern_bytes[..avail] {
                    p.mark_eof_byte(pattern_bytes[avail]);
                    // The next byte completes the literal iff one remains.
                    if avail + 1 == pattern_len {
                        p.mark_complete_byte(pattern_bytes[avail]);
                    }
                }
            }
            // The attempt wanted the whole pattern span: it reads to the
            // input's end (clamped by the marks array).
            self.note_read(self.input.len());
            self.mark_failed_read(pos, self.input.len());
            self.note_str_failure(pos, pattern);
            return Err(ParseError::Failed { position: pos });
        }

        let slice = &self.input_bytes[pos..end];
        // Read-reach accounting (rs#1253): the first-byte probe reads one
        // byte, a matching first byte pays for the whole span's memcmp.
        if pattern_len == 0 {
            self.note_read(pos);
        } else if slice[0] != pattern_bytes[0] {
            self.note_read(pos + 1);
        } else {
            self.note_read(end);
        }
        // Most literal probes fail on the first byte: reject there before
        // paying for a memcmp call (an empty pattern has no first byte).
        if (pattern_len == 0 || slice[0] == pattern_bytes[0]) && slice == pattern_bytes {
            Ok(AtomResult {
                value: self.arena.input_ref(pos, pattern_len),
                end_pos: end,
                capture_state: None,
            })
        } else {
            // The memcmp compared the whole pattern span.
            self.mark_failed_read(pos, end);
            self.note_str_failure(pos, pattern);
            Err(ParseError::Failed { position: pos })
        }
    }

    #[inline]
    fn parse_re(
        &mut self,
        atom_id: usize,
        pattern: &str,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        // rs#1111: a class/regex cannot start inside a multi-byte
        // character. The recovery scan (parg/suite.rs) probes spine
        // atoms at raw byte offsets, so `pos` can sit on a UTF-8
        // continuation byte — an ordinary mismatch (the scan moves to
        // the next byte), never the `&self.input[pos..]` slice below
        // (which panicked on a non-boundary) and never the one-byte
        // step the `.`/`\D` fast paths would take off a continuation.
        if self
            .input_bytes
            .get(pos)
            .is_some_and(|&b| is_utf8_continuation(b))
        {
            self.note_read(pos + 1);
            self.mark_failed_read(pos, pos + 1);
            self.note_terminal_failure(pos, pattern);
            return Err(ParseError::Failed { position: pos });
        }
        // rs#955: a fixed-length pattern has a per-position character
        // predicate, so a probe can decide the outcome without the regex
        // engine and observe the exact EOF continuation set instead of the
        // conservative all-bytes mark. Non-probe parses never take this path.
        // rs#988: the session hands every parser its per-atom analysis
        // table, so the lookup is an index, not a thread-local
        // pattern-string hash probe (the fallback keeps the parses that
        // have no table).
        if self.probe.is_some() && !self.reference {
            'probe_fixed: {
                let fallback;
                let fixed = match &self.probe_fixed {
                    Some(table) => table.get(atom_id).and_then(|entry| entry.as_deref()),
                    None => {
                        fallback = crate::portable::probe_regex::fixed_for(pattern);
                        fallback.as_deref()
                    }
                };
                if let Some(fixed) = fixed {
                    let fixed_len = fixed.len();
                    let remaining = self.input.len().saturating_sub(pos);
                    if remaining == 0 {
                        if let Some((ascii, non_ascii)) = fixed.start_set() {
                            if let Some(p) = &mut self.probe {
                                p.mark_eof_set(ascii, non_ascii);
                                if fixed_len == 1 {
                                    p.mark_complete_ascii(ascii);
                                }
                            }
                        }
                        self.note_terminal_failure(pos, pattern);
                        return Err(ParseError::Failed { position: pos });
                    }
                    let (verdict, read_end) = fixed.classify_read(self.input_bytes, pos, remaining);
                    match verdict {
                        crate::portable::probe_regex::FixedMatch::Match => {
                            self.note_read(read_end);
                            return Ok(AtomResult {
                                value: self.arena.input_ref(pos, fixed_len),
                                end_pos: pos + fixed_len,
                                capture_state: None,
                            });
                        }
                        crate::portable::probe_regex::FixedMatch::Partial { ascii, non_ascii } => {
                            self.note_read(read_end);
                            if let Some(p) = &mut self.probe {
                                p.mark_eof_set(ascii, non_ascii);
                                if remaining + 1 == fixed_len {
                                    p.mark_complete_ascii(ascii);
                                }
                            }
                        }
                        crate::portable::probe_regex::FixedMatch::Mismatch => {
                            self.note_read(read_end);
                        }
                        crate::portable::probe_regex::FixedMatch::Unknown => {
                            // A non-ASCII input byte: run the real regex below.
                            break 'probe_fixed;
                        }
                    }
                    self.mark_failed_read(pos, self.input.len());
                    self.note_terminal_failure(pos, pattern);
                    return Err(ParseError::Failed { position: pos });
                }
            }
        }
        if pos >= self.input.len() {
            if self.probe.is_some() {
                if !self.reference {
                    // The class's precomputed ASCII bitmap and non-ASCII
                    // flag (rs#1168): the EOF observation is the class
                    // membership the old per-evaluation 128-byte scan
                    // derived. `ReClass::classify` reproduces the table's
                    // entry for parsers built without a session table.
                    let owned;
                    let entry: Option<&ReClass> = match self.re_class.as_ref() {
                        Some(table) => table.get(atom_id).and_then(|entry| entry.as_ref()),
                        None => {
                            owned = ReClass::classify(pattern);
                            owned.as_ref()
                        }
                    };
                    if let Some(rc) = entry {
                        if let Some(p) = &mut self.probe {
                            p.mark_eof_set(rc.ascii, rc.non_ascii);
                            p.mark_complete_ascii(rc.ascii);
                        }
                    } else if let Some(p) = &mut self.probe {
                        p.mark_eof_all();
                    }
                } else if let Some(p) = &mut self.probe {
                    p.mark_eof_all();
                }
            }
            self.note_terminal_failure(pos, pattern);
            return Err(ParseError::Failed { position: pos });
        }

        let b = self.input_bytes[pos];

        // Fast path for character classes (B1: reference mode runs the
        // plain regex evaluation below instead, so the fast classifier
        // is itself under test).
        if !self.reference {
            if let Some(char_pattern) = self.char_pattern_for(atom_id, pattern) {
                if char_pattern.matches(b) {
                    let char_len = match char_pattern {
                        CharacterPattern::Any
                        | CharacterPattern::NonDigit
                        | CharacterPattern::NonSpace
                        | CharacterPattern::NonWord => utf8_char_len(b),
                        _ => 1,
                    };
                    self.note_read(pos + char_len);
                    return Ok(AtomResult {
                        value: self.arena.input_ref(pos, char_len),
                        end_pos: pos + char_len,
                        capture_state: None,
                    });
                } else {
                    self.note_read(pos + utf8_char_len(b));
                    self.mark_failed_read(pos, pos + utf8_char_len(b));
                    self.note_terminal_failure(pos, pattern);
                    return Err(ParseError::Failed { position: pos });
                }
            }

            // General pure-class fast path: any pattern whose HIR is a single
            // Unicode class matches by direct membership test — the regex
            // engine's lazy-DFA determinization is catastrophic when a
            // repetition drives this per character.
            let fallback;
            let class: Option<&crate::portable::char_class::CharRanges> =
                match self.re_class.as_ref() {
                    Some(table) => match table.get(atom_id) {
                        Some(Some(ReClass {
                            kind: ReClassKind::Ranges(ranges),
                            ..
                        })) => Some(ranges.as_ref()),
                        _ => None,
                    },
                    None => {
                        fallback = regex_cache::get_or_decode_class(pattern);
                        fallback.as_deref()
                    }
                };
            if let Some(class) = class {
                let matched = class.match_at(self.input_bytes, pos);
                return match matched {
                    Some(char_len) => {
                        self.note_read(pos + char_len);
                        Ok(AtomResult {
                            value: self.arena.input_ref(pos, char_len),
                            end_pos: pos + char_len,
                            capture_state: None,
                        })
                    }
                    None => {
                        self.note_read(pos + utf8_char_len(b));
                        self.mark_failed_read(pos, pos + utf8_char_len(b));
                        self.note_terminal_failure(pos, pattern);
                        Err(ParseError::Failed { position: pos })
                    }
                };
            }
        }

        // General case: anchored at `pos` (an unanchored search scans to
        // the end of the input whenever the pattern does not match here).
        // Both the scan and the probe observation depend on the whole
        // remaining input (rs#1253 read reach).
        self.note_read(self.input.len());
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        if regex_cache::get_or_compile(pattern).is_none() {
            return Err(ParseError::Internal {
                message: format!("Invalid regex: {}", pattern),
            });
        }

        if let Some(match_len) = regex_cache::match_end_at(pattern, &self.input[pos..], 0) {
            return Ok(AtomResult {
                value: self.arena.input_ref(pos, match_len),
                end_pos: pos + match_len,
                capture_state: None,
            });
        }

        // The anchored lazy-DFA scan may read anywhere in the rest of
        // the input: mark to the end (an over-mark only refuses; the
        // stage-1 certificate refuses general-regex leaves anyway).
        self.mark_failed_read(pos, self.input.len());
        self.note_terminal_failure(pos, pattern);
        Err(ParseError::Failed { position: pos })
    }

    #[inline]
    fn parse_sequence(
        &mut self,
        seq_atom: usize,
        atoms: &[usize],
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        if self.has_lazy_rep && atoms.iter().any(|&a| self.lazy_spine(a).is_some()) {
            return self.parse_sequence_lazy(atoms, pos, consume_all);
        }
        let mut current_pos = pos;
        // Lazy: sequences that fail at their first element — the common
        // case under alternative exploration — never touch the heap.
        let mut items = Vec::new();

        // A failed element discards the captures of every earlier
        // element: the sequence never matched (GH-76 follow-up —
        // capture writes must not leak across failed branches).
        let scoped = self.capture_scopes_needed();
        if scoped {
            self.capture_state.try_push_scope()?;
        }
        let last = atoms.len().saturating_sub(1);
        let track_cont = self.has_viable;
        for (idx, &atom_id) in atoms.iter().enumerate() {
            if track_cont {
                self.push_cont(ContFrame::Seq {
                    atom_id: seq_atom as u32,
                    next: (idx + 1) as u32,
                    consume_all,
                });
            }
            let outcome = self.try_atom_impl(atom_id, current_pos, consume_all && idx == last);
            if track_cont {
                self.pop_cont();
            }
            let result = match outcome {
                Ok(r) => r,
                Err(e) => {
                    if scoped {
                        self.capture_state.pop_scope();
                    }
                    return Err(e);
                }
            };
            if !self.value_free {
                items.push(result.value);
            }
            current_pos = result.end_pos;
        }
        if self.value_free {
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: current_pos,
                capture_state: None,
            });
        }
        if scoped {
            self.capture_state.commit_scope();
        }

        // Tag the array with :sequence for proper transformation
        let (pool_idx, len) = self.store_tagged_cached(TagKind::Sequence, &items);
        Ok(AtomResult {
            value: AstNode::Array {
                pool_index: pool_idx,
                length: len,
            },
            end_pos: current_pos,
            capture_state: None,
        })
    }

    /// Resolve an element's lazy-repetition spine (parsanol-ruby#641):
    /// walk Entity/Named wrappers to an `Atom::LazyRepetition`. Returns
    /// the body atom id, bounds, tag, and the Named wrapper names
    /// (outermost first). `None` when the element holds no lazy spine.
    fn lazy_spine(&self, atom_id: usize) -> Option<LazySpine> {
        let mut id = atom_id;
        let mut names: Vec<String> = Vec::new();
        for _ in 0..64 {
            match self.grammar.get_atom(id)? {
                Atom::Entity { atom } => id = *atom,
                Atom::Named { name, atom } => {
                    names.push(name.clone());
                    id = *atom;
                }
                Atom::LazyRepetition {
                    atom,
                    min,
                    max,
                    tag,
                } => {
                    return Some(LazySpine {
                        body: *atom,
                        min: *min,
                        max: *max,
                        tag: *tag,
                        names,
                    });
                }
                _ => return None,
            }
        }
        None
    }

    /// Build the repetition value node for a lazy candidate's iteration
    /// values (matching parse_repetition's value law, without consuming
    /// the values — expansion still needs them).
    fn build_lazy_rep_value(&mut self, tag: RepetitionTag, items: &[AstNode]) -> AstNode {
        if tag == RepetitionTag::Maybe && items.len() == 1 {
            return items[0].clone();
        }
        let (pool_idx, len) = match tag {
            RepetitionTag::Maybe => self.store_tagged_cached(TagKind::Maybe, items),
            RepetitionTag::Repetition => self.store_tagged_cached(TagKind::Repetition, items),
        };
        AstNode::Array {
            pool_index: pool_idx,
            length: len,
        }
    }

    /// Wrap a value through a chain of Named capture names (outermost
    /// first, applied inner-to-outer), mirroring parse_named's
    /// `{name: value}` node. Shared by the lazy-repetition spine and the
    /// token layer's lifted token-rule captures (rs#1171).
    pub(crate) fn wrap_named_chain(&mut self, names: &[String], mut value: AstNode) -> AstNode {
        for name in names.iter().rev() {
            let (pool_idx, len) = self.arena.store_hash(&[(name.as_str(), value)]);
            value = AstNode::Hash {
                pool_index: pool_idx,
                length: len,
            };
        }
        value
    }

    /// Continuation-aware lazy sequence execution (parsanol-ruby#641):
    /// each lazy element matches minimal-first (k = min, min+1, …) and
    /// expands when the remainder fails.
    fn parse_sequence_lazy(
        &mut self,
        atoms: &[usize],
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        self.capture_state.try_push_scope()?;
        match self.parse_lazy_range(atoms, 0, pos, consume_all) {
            Ok((values, end_pos)) => {
                self.capture_state.commit_scope();
                let (pool_idx, len) = self.store_tagged_cached(TagKind::Sequence, &values);
                Ok(AtomResult {
                    value: AstNode::Array {
                        pool_index: pool_idx,
                        length: len,
                    },
                    end_pos,
                    capture_state: None,
                })
            }
            Err(e) => {
                self.capture_state.pop_scope();
                Err(e)
            }
        }
    }

    /// Parse atoms[idx..], returning `(values, end_pos)`.
    fn parse_lazy_range(
        &mut self,
        atoms: &[usize],
        idx: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<(Vec<AstNode>, usize), ParseError> {
        if idx >= atoms.len() {
            if consume_all && pos != self.input.len() {
                return Err(ParseError::Failed { position: pos });
            }
            return Ok((Vec::new(), pos));
        }
        if let Some(spine) = self.lazy_spine(atoms[idx]) {
            return self.parse_lazy_element(atoms, idx, &spine, pos, consume_all);
        }
        let last = idx + 1 == atoms.len();
        let result = self.try_atom_impl(atoms[idx], pos, consume_all && last)?;
        let (mut rest, end_pos) =
            self.parse_lazy_range(atoms, idx + 1, result.end_pos, consume_all)?;
        let mut values = Vec::with_capacity(rest.len() + 1);
        values.push(result.value);
        values.append(&mut rest);
        Ok((values, end_pos))
    }

    #[allow(clippy::too_many_arguments, unused_assignments)]
    fn parse_lazy_element(
        &mut self,
        atoms: &[usize],
        idx: usize,
        spine: &LazySpine,
        pos: usize,
        consume_all: bool,
    ) -> Result<(Vec<AstNode>, usize), ParseError> {
        let body = spine.body;
        let min = spine.min;
        let max = spine.max;
        let start_pos = pos;
        let mut values: Vec<AstNode> = Vec::new();
        let mut positions: Vec<usize> = vec![pos];
        let mut zero_width_stopped = false;
        let mut body_error: Option<ParseError> = None;

        while values.len() < min {
            let iteration_start = *positions.last().unwrap_or(&pos);
            self.capture_state.try_push_scope()?;
            match self.try_repetition_body(body, iteration_start) {
                Ok(result) => {
                    self.capture_state.commit_scope();
                    let progressed = result.end_pos != iteration_start;
                    values.push(result.value);
                    positions.push(result.end_pos);
                    if !progressed {
                        zero_width_stopped = true;
                        break;
                    }
                }
                Err(e) => {
                    self.capture_state.pop_scope();
                    return Err(e);
                }
            }
        }
        if values.len() < min {
            return Err(body_error.unwrap_or(ParseError::Failed {
                position: start_pos,
            }));
        }

        let mut k = values.len();
        let mut last_error: Option<ParseError> = None;
        loop {
            let rep_value = self.build_lazy_rep_value(spine.tag, &values);
            let wrapped = self.wrap_named_chain(&spine.names, rep_value);
            let attempt_pos = positions[k];
            self.capture_state.try_push_scope()?;
            match self.parse_lazy_range(atoms, idx + 1, attempt_pos, consume_all) {
                Ok((mut rest_values, end_pos)) => {
                    self.capture_state.commit_scope();
                    let mut out = Vec::with_capacity(rest_values.len() + 1);
                    out.push(wrapped);
                    out.append(&mut rest_values);
                    return Ok((out, end_pos));
                }
                Err(e)
                    if matches!(
                        e,
                        ParseError::InvalidGrammar { .. }
                            | ParseError::RecursionLimitExceeded { .. }
                    ) || (self.compatibility == ParserCompatibility::Parslet
                        && e.is_abort()) =>
                {
                    self.capture_state.pop_scope();
                    return Err(e);
                }
                Err(e) => {
                    self.capture_state.pop_scope();
                    last_error = Some(e);
                }
            }

            if max.is_some_and(|m| k >= m) {
                break;
            }
            if zero_width_stopped {
                break;
            }

            let prev = positions[k];
            self.capture_state.try_push_scope()?;
            match self.try_repetition_body(body, prev) {
                Ok(result) => {
                    self.capture_state.commit_scope();
                    let progressed = result.end_pos != prev;
                    values.push(result.value);
                    positions.push(result.end_pos);
                    k += 1;
                    if !progressed {
                        zero_width_stopped = true;
                    }
                }
                Err(e)
                    if matches!(
                        e,
                        ParseError::InvalidGrammar { .. }
                            | ParseError::RecursionLimitExceeded { .. }
                    ) || (self.compatibility == ParserCompatibility::Parslet
                        && e.is_abort()) =>
                {
                    self.capture_state.pop_scope();
                    return Err(e);
                }
                Err(e) => {
                    self.capture_state.pop_scope();
                    body_error = Some(e);
                    break;
                }
            }
        }

        Err(last_error.or(body_error).unwrap_or(ParseError::Failed {
            position: start_pos,
        }))
    }

    #[inline]
    fn parse_alternative(
        &mut self,
        atoms: &[usize],
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let scoped = self.capture_scopes_needed();
        // When rollback_on_failure is true (parse_fresh scenario), we checkpoint
        // before each atom and rollback on failure. This keeps arena clean since
        // there's no cache to corrupt.
        //
        // When rollback_on_failure is false (normal parse with cache), we don't
        // rollback because failed branches may have valid cache entries that
        // reference arena data - rollback would invalidate those references.
        if self.rollback_on_failure {
            for &atom_id in atoms {
                let cp = self.arena.checkpoint();
                if scoped {
                    self.capture_state.try_push_scope()?;
                }
                match self.try_atom_impl(atom_id, pos, consume_all) {
                    Ok(result) => {
                        if scoped {
                            self.capture_state.commit_scope();
                        }
                        return Ok(result);
                    }
                    Err(e)
                        if matches!(
                            e,
                            ParseError::InvalidGrammar { .. }
                                | ParseError::RecursionLimitExceeded { .. }
                        ) || (self.compatibility == ParserCompatibility::Parslet
                            && e.is_abort()) =>
                    {
                        // Runtime abort or resource limit: not a branch
                        // outcome. Propagating keeps the native pass
                        // from silently skipping a custom atom the Ruby
                        // interpreter would evaluate.
                        if scoped {
                            self.capture_state.pop_scope();
                        }
                        self.arena.rollback(cp);
                        return Err(e);
                    }
                    Err(_) => {
                        if scoped {
                            self.capture_state.pop_scope();
                        }
                        self.arena.rollback(cp);
                    }
                }
            }
            return Err(ParseError::Failed { position: pos });
        }

        // Normal path: no arena rollback (cache protects against
        // corruption), but captures made in a failed branch are still
        // discarded — they belong to a branch that never matched.
        for &atom_id in atoms {
            if scoped {
                self.capture_state.try_push_scope()?;
            }
            match self.try_atom_impl(atom_id, pos, consume_all) {
                Ok(result) => {
                    if scoped {
                        self.capture_state.commit_scope();
                    }
                    return Ok(result);
                }
                Err(e)
                    if matches!(
                        e,
                        ParseError::InvalidGrammar { .. }
                            | ParseError::RecursionLimitExceeded { .. }
                    ) || (self.compatibility == ParserCompatibility::Parslet
                        && e.is_abort()) =>
                {
                    if scoped {
                        self.capture_state.pop_scope();
                    }
                    return Err(e);
                }
                Err(_) => {
                    if scoped {
                        self.capture_state.pop_scope();
                    }
                }
            }
        }
        Err(ParseError::Failed { position: pos })
    }

    /// Read access to the output arena (splice tree surgery reads the
    /// previous tree's containers mid-derivation, while the parser
    /// holds the arena mutably between its own parse calls).
    pub(crate) fn arena(&self) -> &AstArena {
        self.arena
    }

    /// Memo hit/miss counters (the splice-phase instrument reads the
    /// delta around a probe parse).
    pub(crate) fn cache_hit_miss(&self) -> (u64, u64) {
        self.cache.hit_miss()
    }

    /// Arm/disarm the miss trace (diagnostics only).
    pub(crate) fn set_cache_trace(&mut self, on: bool) {
        self.cache.trace_misses = on;
    }

    /// Count/dump cache entries in a pos range (diagnostics only).
    pub(crate) fn dump_cache_range(&self, lo: usize, hi: usize, limit: usize) -> usize {
        self.cache.dump_range(lo, hi, limit)
    }

    /// Histogram cache entry positions (diagnostics only).
    pub(crate) fn dump_cache_histogram(&self) {
        self.cache.dump_histogram();
    }

    /// (capacity, max_entries) — diagnostics only.
    pub(crate) fn cache_geometry(&self) -> (usize, usize) {
        self.cache.geometry()
    }

    /// Derive one repetition-body iteration, recording the active body
    /// attempt so a failed terminal at the iteration's start attributes
    /// its mark to this body (the read-marks provenance).
    #[inline]
    fn try_repetition_body(
        &mut self,
        atom_id: usize,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        let tracked = self.read_marks.is_some();
        if tracked {
            self.rep_body_attempts.push((atom_id, pos));
        }
        let result = self.try_atom_impl(atom_id, pos, false);
        if tracked {
            self.rep_body_attempts.pop();
        }
        result
    }

    #[allow(clippy::too_many_arguments)] // mirrors the packed atom shape
    #[inline]
    fn parse_repetition(
        &mut self,
        atom_id: usize,
        min: usize,
        max: Option<usize>,
        tag: RepetitionTag,
        pos: usize,
        consume_all: bool,
        spine_watched_body: bool,
    ) -> Result<AtomResult, ParseError> {
        // Reference mode (B1) runs the general loop below: the bulk and
        // fused scans are optimizations whose tree equivalence is part
        // of what the reference path exists to check.
        if !self.reference && self.compatibility == ParserCompatibility::Strict {
            // Check for SIMD optimization
            if let Some(Atom::Re { pattern }) = self.grammar.get_atom(atom_id) {
                if let Some(char_pattern) = CharacterPattern::from_pattern(pattern) {
                    // The failure label is grammar data (`&'a str`, not tied to
                    // the parser borrow), so the error path builds it lazily —
                    // a successful bulk scan (the common case) allocates nothing.
                    return self
                        .parse_repetition_bulk(
                            atom_id,
                            pattern,
                            char_pattern.predicate(),
                            min,
                            max,
                            tag,
                            pos,
                            consume_all,
                        )
                        .map_err(|e| {
                            if matches!(e, ParseError::Failed { .. }) {
                                self.note_terminal_failure(pos, pattern);
                            }
                            e
                        });
                }
            }

            // Fused maximal-run scan for the quoted-string idiom: a repetition
            // whose body is `Sequence[Lookahead(negative, delimiters), terminal]`
            // (e.g. `1*(!("\" / "\\") any_char)`, one captured char per
            // iteration). Running the full VM per char — dispatch, memo, failure
            // bookkeeping — costs hundreds of ns/char for what is a byte test.
            // The scan inlines the iteration: per position, a delimiter
            // starts_with test and the terminal's match, building each
            // iteration's tree with the same arena helpers the general loop's
            // body uses, so the shape is identical. When the scan cannot
            // satisfy `min`, fall through to the general loop: its failure
            // bookkeeping (deepest-position labels) stays exact.
            if let Some((delims, term)) = self.neg_scan_body(atom_id) {
                if let Some(result) =
                    self.parse_neg_scan(atom_id, &delims, &term, min, max, tag, pos, consume_all)
                {
                    return result;
                }
            }
        }

        let scoped = self.capture_scopes_needed();
        let mut current_pos = pos;
        let mut count = 0;
        // Lazy: zero-iteration runs (optional elements) never touch the heap.
        let mut items: Vec<AstNode> = Vec::new();
        let input_len = self.input.len();
        let spine_watched = self.spine_watch == Some((atom_id, pos));
        if spine_watched {
            self.spine_trace.clear();
        }

        // The whole repetition owns its captures: below-min failure
        // discards them, and each optional iteration that fails to
        // match discards only its own (the successful prefix keeps
        // its captures — a partial run is a successful repetition).
        if scoped {
            self.capture_state.try_push_scope()?;
        }
        if let Some(max_count) = max {
            while count < max_count {
                if let Err(error) = self.push_value_scope() {
                    if scoped {
                        self.capture_state.pop_scope();
                    }
                    return Err(error);
                }
                if self.has_viable {
                    self.push_cont(ContFrame::Rep {
                        body: atom_id as u32,
                        min: min as u32,
                        max: max.map(|m| m as u32),
                        consume_all,
                        done: clamp_done(count as u32, min as u32, max.map(|m| m as u32)),
                    });
                }
                let body_outcome = self.try_repetition_body(atom_id, current_pos);
                if self.has_viable {
                    self.pop_cont();
                }
                match body_outcome {
                    Ok(result) => {
                        if scoped {
                            self.capture_state.commit_scope();
                        }
                        let progressed = result.end_pos != current_pos;
                        if spine_watched {
                            self.spine_trace
                                .push((current_pos as u32, result.end_pos as u32));
                        }
                        if spine_watched_body {
                            if let Some(frame) = self.spine_frames.last_mut() {
                                frame.push((current_pos as u32, result.end_pos as u32));
                            }
                            if self.leaf_watch {
                                if let Some(lf) = self.leaf_frames.last_mut() {
                                    let mark = self.leaf_marks.last().copied().unwrap_or(0);
                                    lf.push(self.leaf_trace[mark..].to_vec());
                                }
                                if let Some(mark) = self.leaf_marks.last_mut() {
                                    *mark = self.leaf_trace.len();
                                }
                            }
                        }
                        if !self.value_free {
                            items.push(result.value);
                        }
                        current_pos = result.end_pos;
                        count += 1;
                        if !progressed {
                            break;
                        }
                    }
                    Err(error)
                        if matches!(error, ParseError::RecursionLimitExceeded { .. })
                            || (self.compatibility == ParserCompatibility::Parslet
                                && error.is_abort()) =>
                    {
                        if scoped {
                            self.capture_state.pop_scope();
                            self.capture_state.pop_scope();
                        }
                        return Err(error);
                    }
                    Err(_) => {
                        if scoped {
                            self.capture_state.pop_scope();
                        }
                        self.stash_partial(pos, current_pos, &items, tag);
                        break;
                    }
                }
            }
        } else {
            loop {
                if let Err(error) = self.push_value_scope() {
                    if scoped {
                        self.capture_state.pop_scope();
                    }
                    return Err(error);
                }
                if self.has_viable {
                    self.push_cont(ContFrame::Rep {
                        body: atom_id as u32,
                        min: min as u32,
                        max: max.map(|m| m as u32),
                        consume_all,
                        done: clamp_done(count as u32, min as u32, max.map(|m| m as u32)),
                    });
                }
                let body_outcome = self.try_repetition_body(atom_id, current_pos);
                if self.has_viable {
                    self.pop_cont();
                }
                match body_outcome {
                    Ok(result) => {
                        if scoped {
                            self.capture_state.commit_scope();
                        }
                        // A body match that consumes nothing can never
                        // make progress: stop instead of allocating
                        // forever. Invalid grammars (empty-matchable
                        // unbounded bodies) are rejected at compile time;
                        // this is the engine's last line of defense.
                        let progressed = result.end_pos != current_pos;
                        if spine_watched {
                            self.spine_trace
                                .push((current_pos as u32, result.end_pos as u32));
                        }
                        if spine_watched_body {
                            if let Some(frame) = self.spine_frames.last_mut() {
                                frame.push((current_pos as u32, result.end_pos as u32));
                            }
                            if self.leaf_watch {
                                if let Some(lf) = self.leaf_frames.last_mut() {
                                    let mark = self.leaf_marks.last().copied().unwrap_or(0);
                                    lf.push(self.leaf_trace[mark..].to_vec());
                                }
                                if let Some(mark) = self.leaf_marks.last_mut() {
                                    *mark = self.leaf_trace.len();
                                }
                            }
                        }
                        if !self.value_free {
                            items.push(result.value);
                        }
                        current_pos = result.end_pos;
                        count += 1;
                        if !progressed {
                            break;
                        }
                    }
                    Err(error)
                        if matches!(error, ParseError::RecursionLimitExceeded { .. })
                            || (self.compatibility == ParserCompatibility::Parslet
                                && error.is_abort()) =>
                    {
                        if scoped {
                            self.capture_state.pop_scope();
                            self.capture_state.pop_scope();
                        }
                        return Err(error);
                    }
                    Err(_) => {
                        if scoped {
                            self.capture_state.pop_scope();
                        }
                        self.stash_partial(pos, current_pos, &items, tag);
                        break;
                    }
                }
            }
        }

        if count < min {
            if scoped {
                self.capture_state.pop_scope();
            }
            self.stash_partial(pos, current_pos, &items, tag);
            return Err(ParseError::Failed { position: pos });
        }
        if scoped {
            self.capture_state.commit_scope();
        }

        // consume_all mirrors Repetition#try_general: a repetition that
        // leaves input unparsed fails entirely (so root-level
        // alternatives re-try their later branches).
        let legacy_bounded_success = self.compatibility == ParserCompatibility::Parslet
            && max.is_some_and(|max_count| count >= max_count);
        if consume_all && current_pos != input_len && !legacy_bounded_success {
            self.stash_partial(pos, current_pos, &items, tag);
            return Err(ParseError::Failed { position: pos });
        }

        // A PRESENT optional flattens to its value in every context
        // ([:maybe, v] -> v), so only the absent case needs the tag
        if self.value_free {
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: current_pos,
                capture_state: None,
            });
        }
        if tag == RepetitionTag::Maybe && items.len() == 1 {
            let value = items.pop().unwrap_or(AstNode::Nil);
            return Ok(AtomResult {
                value,
                end_pos: current_pos,
                capture_state: None,
            });
        }

        // Tag the array for proper transformation: :maybe flattens to
        // nil-or-value, :repetition flattens to an array. A zero-match
        // repetition builds the TAGGED EMPTY array (rs#574's ruby
        // marker): the flatten layers apply the named-vs-unnamed law —
        // ruby's flatten_repetition returns [] under a Named wrapper
        // and "" (the plain empty string) elsewhere.
        let (pool_idx, len) = match tag {
            RepetitionTag::Maybe => self.store_tagged_cached(TagKind::Maybe, &items),
            RepetitionTag::Repetition => self.store_tagged_cached(TagKind::Repetition, &items),
        };
        Ok(AtomResult {
            value: AstNode::Array {
                pool_index: pool_idx,
                length: len,
            },
            end_pos: current_pos,
            capture_state: None,
        })
    }

    #[inline]
    #[allow(clippy::too_many_arguments)] // mirrors the packed atom shape
    fn parse_repetition_bulk(
        &mut self,
        body_atom: usize,
        pattern: &str,
        predicate: fn(u8) -> bool,
        min: usize,
        max: Option<usize>,
        tag: RepetitionTag,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        // One plan per distinct class pattern (TODO.perf/2): the
        // comparison-shaped scan replaces the per-byte skip loop.
        let plan = scan_plan_for(pattern, predicate);

        // rs#297 U1: a run over multibyte input counts CODEPOINTS and
        // its max clip lands on a char boundary — `.` matches a whole
        // character (ruby parity), so min/max are iteration counts and
        // no span may split a codepoint. scan_run steps whole characters
        // when the class reaches non-ASCII and vectorizes otherwise.
        let end_pos = plan.scan_run(self.input_bytes, pos);
        // Read-reach accounting (rs#1253): the scan examined every matched
        // byte plus the byte that stopped it (or reached the input end).
        self.note_read((end_pos + 1).min(self.input.len()));
        let non_ascii = self.input_bytes[pos..end_pos].iter().any(|&b| b >= 0x80);
        let (count, clipped_end) = if non_ascii {
            let text = &self.input[pos..end_pos];
            let clipped = match max {
                Some(m) => text
                    .char_indices()
                    .nth(m)
                    .map(|(offset, _)| pos + offset)
                    .unwrap_or(end_pos),
                None => end_pos,
            };
            (self.input[pos..clipped].chars().count(), clipped)
        } else {
            (end_pos - pos, end_pos)
        };

        if end_pos == self.input.len() && max.is_none_or(|m| count < m) {
            if let Some(p) = &mut self.probe {
                p.eof_events = p.eof_events.wrapping_add(1);
                p.touched_eof = true;
                if p.collect_frontier {
                    let mut set = [0u64; 2];
                    for b in 0u8..128 {
                        if predicate(b) {
                            p.frontier_ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
                            set[(b >> 6) as usize] |= 1u64 << (b & 63);
                        }
                    }
                    if (128u8..=255).any(predicate) {
                        p.frontier_all = true;
                    }
                    // A matching byte extends the run past the boundary,
                    // reaching the minimum count when one byte remains.
                    if count + 1 >= min {
                        p.mark_complete_ascii(set);
                    }
                }
            }
        }

        if count < min {
            return Err(ParseError::Failed { position: pos });
        }

        let actual_end = if let Some(max_count) = max {
            if count > max_count {
                // Clip to the max-th member; on the multibyte path the
                // clip above already produced the boundary.
                if non_ascii {
                    clipped_end
                } else {
                    pos + max_count
                }
            } else {
                clipped_end
            }
        } else {
            clipped_end
        };

        let actual_count = actual_end - pos;
        if consume_all && actual_end != self.input.len() {
            return Err(ParseError::Failed { position: pos });
        }
        let value = if self.value_free {
            AstNode::Nil
        } else if tag == RepetitionTag::Maybe {
            if actual_count == 1 {
                // Present optional flattens to its value: no tag needed
                self.arena.input_ref(pos, actual_count)
            } else {
                // Absent optional keeps the tag so downstream flattening
                // yields nil (named) or "" (unnamed), never an empty match
                let (pool_idx, len) = self.store_tagged_cached(TagKind::Maybe, &[]);
                AstNode::Array {
                    pool_index: pool_idx,
                    length: len,
                }
            }
        } else if actual_count == 0 {
            // The ruby zero-match marker (rs#574): the TAGGED EMPTY
            // array — the general loop's shape. The flatten layers
            // apply the named-vs-unnamed law off it ([] under a Named
            // wrapper, "" elsewhere). The bare zero-length span this
            // path used to deliver broke the named law (ruby []).
            let (pool_idx, len) = self.store_tagged_cached(TagKind::Repetition, &[]);
            AstNode::Array {
                pool_index: pool_idx,
                length: len,
            }
        } else {
            self.arena.input_ref(pos, actual_count)
        };
        // The scan bypasses the dispatch tail: record the run's leaf
        // itself, keyed by the body atom (the leaf-recording surface).
        if self.leaf_watch && matches!(value, AstNode::InputRef { .. }) {
            self.leaf_trace
                .push((body_atom as u16, pos as u32, actual_end as u32));
        }
        Ok(AtomResult {
            value,
            end_pos: actual_end,
            capture_state: None,
        })
    }

    // ------------------------------------------------------------------
    // Fused maximal-run scan: shape recognition and execution
    // ------------------------------------------------------------------

    /// Resolve a chain of `Entity` wrappers down to the real atom.
    fn resolve_entity(&self, mut atom_id: usize) -> Option<&'a Atom> {
        for _ in 0..16 {
            match self.grammar.get_atom(atom_id) {
                Some(Atom::Entity { atom }) => atom_id = *atom,
                other => return other,
            }
        }
        None
    }

    /// The negative lookahead's delimiter alternatives as literal strings.
    fn delim_strings(&self, atom_id: usize) -> Option<Vec<String>> {
        match self.resolve_entity(atom_id)? {
            Atom::Str { pattern } => Some(vec![pattern.clone()]),
            Atom::Alternative { atoms } => {
                let mut out = Vec::with_capacity(atoms.len());
                for &a in atoms {
                    match self.resolve_entity(a)? {
                        Atom::Str { pattern } => out.push(pattern.clone()),
                        _ => return None,
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// The per-iteration terminal: a literal, a decoded class, or a
    /// well-known ASCII class — matched with `parse_re`'s exact fast-path
    /// semantics.
    fn neg_scan_terminal(&self, atom_id: usize) -> Option<NegScanTerm> {
        match self.resolve_entity(atom_id)? {
            Atom::Str { pattern } => Some(NegScanTerm::Lit(pattern.clone())),
            Atom::Re { pattern } => {
                if let Some(p) = CharacterPattern::from_pattern(pattern) {
                    Some(NegScanTerm::CharPat(p))
                } else {
                    Some(NegScanTerm::Ranges(regex_cache::get_or_decode_class(
                        pattern,
                    )?))
                }
            }
            _ => None,
        }
    }

    /// Recognize `Sequence[Lookahead(negative, Str…), terminal]` (the
    /// quoted-string idiom's body); `None` means the general loop runs.
    fn neg_scan_body(&self, atom_id: usize) -> Option<(Vec<String>, NegScanTerm)> {
        let body = match self.grammar.get_atom(atom_id)? {
            Atom::Sequence { atoms } if atoms.len() == 2 => atoms,
            _ => return None,
        };
        match self.grammar.get_atom(body[0])? {
            Atom::Lookahead {
                atom: la,
                positive: false,
            } => {
                let delims = self.delim_strings(*la)?;
                let term = self.neg_scan_terminal(body[1])?;
                Some((delims, term))
            }
            _ => None,
        }
    }

    /// Execute the fused scan. `None` = the shape could not satisfy `min`
    /// here; the caller falls through to the general loop for exact
    /// failure bookkeeping.
    #[allow(clippy::too_many_arguments)] // mirrors the packed atom shape
    fn parse_neg_scan(
        &mut self,
        body_atom: usize,
        delims: &[String],
        term: &NegScanTerm,
        min: usize,
        max: Option<usize>,
        tag: RepetitionTag,
        pos: usize,
        consume_all: bool,
    ) -> Option<Result<AtomResult, ParseError>> {
        // rs#1111: the fused scan steps whole characters, so a start
        // inside a multi-byte character (the recovery scan probes raw
        // byte offsets) falls through to the general loop, whose
        // leaves refuse the offset.
        if self
            .input_bytes
            .get(pos)
            .is_some_and(|&b| is_utf8_continuation(b))
        {
            self.note_read((pos + 1).min(self.input.len()));
            return None;
        }
        let input_len = self.input.len();
        let bytes = self.input_bytes;
        let mut items: Vec<AstNode> = Vec::new();
        let mut cur = pos;
        let mut count = 0usize;
        let mut neg_touched_eof = false;
        loop {
            if let Some(mx) = max {
                if count >= mx {
                    break;
                }
            }
            if cur >= input_len {
                neg_touched_eof = true;
                break;
            }
            if delims.iter().any(|d| {
                let db = d.as_bytes();
                let rem = input_len - cur;
                // Read-reach accounting (rs#1253): the delimiter compare
                // looked at up to this many bytes.
                self.note_read((cur + db.len()).min(input_len));
                if db.len() > rem && bytes[cur..] == db[..rem] {
                    neg_touched_eof = true;
                }
                // The literal compare is byte-wise; slicing `&str` at
                // `cur` (the old form) panicked off a char boundary.
                bytes[cur..].starts_with(db)
            }) {
                break;
            }
            let len = match term {
                NegScanTerm::Lit(s) => {
                    let sb = s.as_bytes();
                    let rem = input_len - cur;
                    self.note_read((cur + sb.len()).min(input_len));
                    if sb.len() > rem && bytes[cur..] == sb[..rem] {
                        neg_touched_eof = true;
                    }
                    if bytes[cur..].starts_with(sb) {
                        s.len()
                    } else {
                        break;
                    }
                }
                NegScanTerm::Ranges(r) => match r.match_at(bytes, cur) {
                    Some(l) => {
                        self.note_read((cur + l).min(input_len));
                        l
                    }
                    None => {
                        self.note_read((cur + utf8_char_len(bytes[cur])).min(input_len));
                        break;
                    }
                },
                NegScanTerm::CharPat(p) => {
                    let b = bytes[cur];
                    if p.matches(b) {
                        let len = match p {
                            CharacterPattern::Any
                            | CharacterPattern::NonDigit
                            | CharacterPattern::NonSpace
                            | CharacterPattern::NonWord => utf8_char_len(b),
                            _ => 1,
                        };
                        self.note_read((cur + len).min(input_len));
                        len
                    } else {
                        self.note_read((cur + 1).min(input_len));
                        break;
                    }
                }
            };
            // Each iteration's tree is the body sequence's tagged array of
            // [lookahead => Nil, terminal => input ref] — exactly what the
            // general loop's body produces.
            let t = self.arena.input_ref(cur, len);
            let (pool_idx, slen) = self.store_tagged_cached(TagKind::Sequence, &[AstNode::Nil, t]);
            items.push(AstNode::Array {
                pool_index: pool_idx,
                length: slen,
            });
            // The scan bypasses the dispatch tail: record the iteration's
            // leaf keyed by the body atom — its re-lex rebuilds this
            // very wrapper item (the leaf-recording surface).
            if self.leaf_watch {
                self.leaf_trace
                    .push((body_atom as u16, cur as u32, (cur + len) as u32));
            }
            cur += len;
            count += 1;
        }
        if neg_touched_eof {
            if let Some(p) = &mut self.probe {
                p.mark_eof_all();
            }
        }
        if count < min {
            return None;
        }
        // Terminals capture nothing and the negative lookahead's captures
        // never persist, so there are no per-iteration capture scopes.
        if consume_all && cur != input_len {
            return Some(Err(ParseError::Failed { position: pos }));
        }
        if tag == RepetitionTag::Maybe && items.len() == 1 {
            let value = items.pop().unwrap_or(AstNode::Nil);
            return Some(Ok(AtomResult {
                value,
                end_pos: cur,
                capture_state: None,
            }));
        }
        let (pool_idx, len) = match tag {
            RepetitionTag::Maybe => self.store_tagged_cached(TagKind::Maybe, &items),
            RepetitionTag::Repetition => self.store_tagged_cached(TagKind::Repetition, &items),
        };
        Some(Ok(AtomResult {
            value: AstNode::Array {
                pool_index: pool_idx,
                length: len,
            },
            end_pos: cur,
            capture_state: None,
        }))
    }

    #[inline]
    fn store_constant(&mut self, value: &ConstantValue) -> AstNode {
        match value {
            ConstantValue::Nil => AstNode::Nil,
            ConstantValue::Bool(b) => AstNode::Bool(*b),
            ConstantValue::Int(i) => AstNode::Int(*i),
            ConstantValue::Str(s) => self.arena.intern_string(s),
            ConstantValue::Array(items) => {
                let nodes: Vec<AstNode> = items.iter().map(|v| self.store_constant(v)).collect();
                let (idx, len) = self.arena.store_array(&nodes);
                AstNode::Array {
                    pool_index: idx,
                    length: len,
                }
            }
            ConstantValue::Hash(pairs) => {
                let nodes: Vec<AstNode> =
                    pairs.iter().map(|(_, v)| self.store_constant(v)).collect();
                let (arr_idx, arr_len) = self.arena.store_array(&nodes);
                let comments = AstNode::Array {
                    pool_index: arr_idx,
                    length: arr_len,
                };
                let _ = comments; // pairs flatten via sequence-shaped hash below
                let keys: Vec<(&str, AstNode)> = pairs
                    .iter()
                    .zip(nodes)
                    .map(|((k, _), v)| (k.as_str(), v))
                    .collect();
                let (idx, len) = self.arena.store_hash(&keys);
                AstNode::Hash {
                    pool_index: idx,
                    length: len,
                }
            }
        }
    }

    fn parse_named(
        &mut self,
        named_atom: usize,
        name: &str,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        // The string-scan shape (rs#574 option A): the whole-string
        // kernel owns quote-delimited rules on this engine too — the
        // trees carry ONE span, matching the VM.
        if let Some(spec) = self.string_span_spec_for(atom_id) {
            return self.parse_named_string_span(named_atom, name, &spec, pos);
        }
        // Full snapshot/restore (take_pending_trivia_snapshot parity):
        // an inner Named that succeeded empty can have drained pending
        // units; when THIS capture fails, the drained units must come
        // back — a truncate-only rollback cannot resurrect them and
        // the units die with the failed branch (expressir keyword
        // alternatives ate the trivia before the next token).
        let pending_snapshot = self.pending_trivia.clone();
        let result = match self.try_atom_impl(atom_id, pos, consume_all) {
            Ok(r) => r,
            Err(e) => {
                self.pending_trivia = pending_snapshot;
                return Err(e);
            }
        };
        if self.value_free {
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: result.end_pos,
                capture_state: None,
            });
        }
        if !self.pending_trivia.is_empty() {
            // take_pending_trivia parity (parsanol-ruby#152): ALL
            // pending units attach to the next successful Named
            // capture, including ones recorded by earlier sequence
            // siblings — not only those recorded during the inner
            // parse. pending_before above remains the restore point
            // for the failure path only.
            self.trivia_drained = true;
            let taken: Vec<(String, String, u32)> = std::mem::take(&mut self.pending_trivia);
            let units: Vec<AstNode> = taken
                .into_iter()
                .map(|(label, text, offset)| {
                    // The recorded offset rides the node so the unit's
                    // slice replays at its true input position — a
                    // pool-only intern decodes as a position-0 slice
                    // and breaks source replay (parsanol-ruby#180).
                    let text_node = self.arena.intern_string_with_offset(&text, offset);
                    let (pool_idx, len) = self.arena.store_hash(&[(&label, text_node)]);
                    AstNode::Hash {
                        pool_index: pool_idx,
                        length: len,
                    }
                })
                .collect();
            // A `:repetition`-tagged array of hash units survives the
            // host-side flattening as an array (flatten_repetition
            // selects hash items), matching the Ruby engine's
            // comments list shape (parsanol-ruby#152 differential).
            let (arr_idx, arr_len) = self.store_tagged_cached(TagKind::Repetition, &units);
            let comments = AstNode::Array {
                pool_index: arr_idx,
                length: arr_len,
            };
            let (pool_idx, len) = self
                .arena
                .store_hash(&[(name, result.value), ("comments", comments)]);
            return Ok(AtomResult {
                value: AstNode::Hash {
                    pool_index: pool_idx,
                    length: len,
                },
                end_pos: result.end_pos,
                capture_state: None,
            });
        }
        let (pool_idx, len) = self.arena.store_hash(&[(name, result.value)]);
        Ok(AtomResult {
            value: AstNode::Hash {
                pool_index: pool_idx,
                length: len,
            },
            end_pos: result.end_pos,
            capture_state: None,
        })
    }

    /// The cached tag store: the internd index per tag, the store
    /// via the indexed variant (no per-call hash). The tag dispatch
    /// lives INSIDE so each branch borrows its own field once.
    #[inline]
    fn store_tagged_cached(&mut self, tag: TagKind, items: &[AstNode]) -> (u32, u32) {
        match tag {
            TagKind::Sequence => {
                let interned = match self.tag_sequence_idx {
                    Some(i) => i,
                    None => {
                        let i = self.arena.intern_string_index(":sequence");
                        self.tag_sequence_idx = Some(i);
                        i
                    }
                };
                self.arena
                    .store_tagged_array_indexed_canonical(interned, items)
            }
            TagKind::Repetition => {
                let interned = match self.tag_repetition_idx {
                    Some(i) => i,
                    None => {
                        let i = self.arena.intern_string_index(":repetition");
                        self.tag_repetition_idx = Some(i);
                        i
                    }
                };
                self.arena
                    .store_tagged_array_indexed_canonical(interned, items)
            }
            TagKind::Maybe => {
                let interned = match self.tag_maybe_idx {
                    Some(i) => i,
                    None => {
                        let i = self.arena.intern_string_index(":maybe");
                        self.tag_maybe_idx = Some(i);
                        i
                    }
                };
                self.arena
                    .store_tagged_array_indexed_canonical(interned, items)
            }
        }
    }

    /// The atom's `CharacterPattern` (rs#1168 floor): the session's
    /// precomputed classification when present, else the shared map.
    #[inline]
    pub(crate) fn char_pattern_for(
        &self,
        atom_id: usize,
        pattern: &str,
    ) -> Option<crate::portable::char_class::CharacterPattern> {
        match self.re_class.as_ref() {
            Some(table) => match table.get(atom_id) {
                Some(Some(ReClass {
                    kind: ReClassKind::Pattern(cp),
                    ..
                })) => Some(*cp),
                _ => None,
            },
            None => crate::portable::char_class::CharacterPattern::from_pattern(pattern),
        }
    }

    /// The string-shape memo lookup (lazily populated per rule body).
    /// The Arc'd spec: the clone is a pointer, not the struct -- the
    /// parse_named frame carries 8 bytes instead of the spec's
    /// quote+interior+escape fields (the deep-input frames grew when
    /// this landed inline; parsanol-ts#103's depth-guard race lost to
    /// the native stack at 1.5.21 because of it).
    fn string_span_spec_for(
        &mut self,
        atom_id: usize,
    ) -> Option<std::sync::Arc<crate::portable::string_shape::StringSpanSpec>> {
        if let Some(table) = &self.string_span_table {
            return table.get(atom_id).cloned().flatten();
        }
        {
            let memo = self
                .string_span_rules
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(spec) = memo.get(&atom_id) {
                return spec.clone();
            }
        }
        let spec =
            crate::portable::string_shape::detect(self.grammar, atom_id).map(std::sync::Arc::new);
        self.string_span_rules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(atom_id, spec.clone());
        spec
    }

    /// Hand the parser a session-shared string-shape memo (see
    /// [`Self::string_span_spec_for`]).
    pub(crate) fn share_string_span_rules(&mut self, memo: StringShapeMemo) {
        self.string_span_rules = memo;
    }

    /// The whole-string named capture (rs#574 option A): the kernel
    /// scans `quote interior* quote`; the value is ONE span, quotes
    /// included. The trivia discipline mirrors `parse_named` — the
    /// pending snapshot restores on failure, the drain attaches on
    /// success.
    fn parse_named_string_span(
        &mut self,
        atom_id: usize,
        name: &str,
        spec: &crate::portable::string_shape::StringSpanSpec,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        self.parse_named_string_span_resumed(atom_id, name, spec, pos, None)
            .0
    }

    /// `parse_named_string_span` with an optional resume checkpoint
    /// (rs#1168): `from` is a position an earlier scan reached in the
    /// clean interior state (a previous step's clean EOF stop), so the
    /// scan continues from there instead of re-scanning the span from
    /// `pos`. Returns the result and the new checkpoint — `Some(len)`
    /// when this call failed because the input ended in the clean
    /// interior state, the position a later step may resume from.
    fn parse_named_string_span_resumed(
        &mut self,
        atom_id: usize,
        name: &str,
        spec: &crate::portable::string_shape::StringSpanSpec,
        pos: usize,
        from: Option<usize>,
    ) -> (Result<AtomResult, ParseError>, Option<usize>) {
        let pending_snapshot = self.pending_trivia.clone();
        let resume_from = match from {
            Some(f) if f > pos && f <= self.input.len() => Some(f),
            _ => None,
        };
        let (scanned, clean_stop): (Result<usize, usize>, Option<usize>) = match resume_from {
            Some(f) => match spec.scan_tail(self.input_bytes, f) {
                Ok(end) => (Ok(end), None),
                Err((p, clean)) => (Err(p), clean.then_some(self.input.len())),
            },
            None => match spec.scan_checkpoint(self.input_bytes, pos) {
                Ok(end) => (Ok(end), None),
                Err((p, clean)) => (Err(p), clean.then_some(self.input.len())),
            },
        };
        // Read-reach accounting (rs#1253): a successful scan read up to
        // its closing quote; a failed one inspected the breaking
        // codepoint (at least its lead byte, `p` itself on EOF).
        match &scanned {
            Ok(end) => self.note_read(*end),
            Err(p) => {
                let end = if *p < self.input.len() {
                    (*p + crate::portable::char_class::utf8_char_len(self.input_bytes[*p]))
                        .min(self.input.len())
                } else {
                    self.input.len()
                };
                self.note_read(end);
            }
        }
        match scanned {
            Ok(end) => {
                if self.value_free {
                    return (
                        Ok(AtomResult {
                            value: AstNode::Nil,
                            end_pos: end,
                            capture_state: None,
                        }),
                        clean_stop,
                    );
                }
                let value = self.arena.input_ref(pos, end - pos);
                // The kernel emits the whole-string leaf inside the
                // capture, bypassing the dispatch tail: record it keyed
                // by the named atom — its re-lex reproduces this very
                // leaf (the leaf-recording surface).
                if self.leaf_watch {
                    self.leaf_trace
                        .push((atom_id as u16, pos as u32, end as u32));
                }
                if !self.pending_trivia.is_empty() {
                    self.trivia_drained = true;
                    let taken: Vec<(String, String, u32)> =
                        std::mem::take(&mut self.pending_trivia);
                    let units: Vec<AstNode> = taken
                        .into_iter()
                        .map(|(label, text, offset)| {
                            let text_node = self.arena.intern_string_with_offset(&text, offset);
                            let (pool_idx, len) = self.arena.store_hash(&[(&label, text_node)]);
                            AstNode::Hash {
                                pool_index: pool_idx,
                                length: len,
                            }
                        })
                        .collect();
                    let (arr_idx, arr_len) = self.store_tagged_cached(TagKind::Repetition, &units);
                    let comments = AstNode::Array {
                        pool_index: arr_idx,
                        length: arr_len,
                    };
                    let (pool_idx, len) = self
                        .arena
                        .store_hash(&[(name, value), ("comments", comments)]);
                    return (
                        Ok(AtomResult {
                            value: AstNode::Hash {
                                pool_index: pool_idx,
                                length: len,
                            },
                            end_pos: end,
                            capture_state: None,
                        }),
                        clean_stop,
                    );
                }
                let (pool_idx, len) = self.arena.store_hash(&[(name, value)]);
                (
                    Ok(AtomResult {
                        value: AstNode::Hash {
                            pool_index: pool_idx,
                            length: len,
                        },
                        end_pos: end,
                        capture_state: None,
                    }),
                    clean_stop,
                )
            }
            Err(break_pos) => {
                // rs#1241: the scan's reach is what the per-char lowering
                // recorded as successful atom ends — every interior
                // character was its own match — so record it into the
                // recovery bound the failure bypassed the dispatch tail
                // for: the recovery envelope's `consumed_upto` and the
                // probe's `max_end > boundary` test both read it.
                // A scan that starts at or before the probe boundary and
                // breaks past it consumed the candidate text: every token
                // continuing down the trie path shares the class-equivalent
                // characters the scan accepted, so the scan reaches past
                // the boundary for the whole subtree — the probe's
                // `early_live` certificate marks it without re-probing.
                if self.track_max_end && break_pos > self.max_end_pos {
                    self.max_end_pos = break_pos;
                }
                if self.dbg_depth + 128 < self.governor.max_recursion_depth() as u64 {
                    if let Some(p) = &mut self.probe {
                        if pos <= p.boundary && break_pos > p.boundary {
                            p.early_live = true;
                        }
                    }
                }
                if break_pos >= self.input.len() {
                    // Single-byte completion certificate (rs#982): does
                    // appending the quote at the input end close this
                    // string? Decided by rescanning the suffix plus the
                    // quote (an escape state at the break — trailing
                    // backslash, mid `\uXXXX` — makes the answer no).
                    let complete_quote = self.probe.as_ref().is_some_and(|p| p.collect_frontier)
                        && spec.quote < 0x80
                        && pos <= self.input.len()
                        && match resume_from {
                            // A resumed scan already stands in the clean
                            // interior state at `from`: the suffix from
                            // there decides the certificate (rs#1168).
                            Some(f) => {
                                let mut tmp = Vec::with_capacity(self.input.len() - f + 1);
                                tmp.extend_from_slice(&self.input_bytes[f..]);
                                tmp.push(spec.quote as u8);
                                spec.scan_tail(&tmp, 0).is_ok()
                            }
                            None => {
                                let mut tmp = Vec::with_capacity(self.input.len() - pos + 1);
                                tmp.extend_from_slice(&self.input_bytes[pos..]);
                                tmp.push(spec.quote as u8);
                                spec.scan(&tmp, 0).is_ok()
                            }
                        };
                    if let Some(p) = &mut self.probe {
                        if pos >= self.input.len() {
                            if spec.quote < 128 {
                                p.mark_eof_byte(spec.quote as u8);
                                // rs#1241: appending the quote opens the
                                // span and advances the scan past the
                                // boundary — part of the single-byte
                                // exact_live set (the completion
                                // certificate).
                                p.mark_complete_byte(spec.quote as u8);
                            } else {
                                p.mark_eof_all();
                            }
                        } else {
                            p.mark_eof_string_interior();
                            if clean_stop.is_some() {
                                // rs#1241: clean interior state at the
                                // input end — a single appended byte
                                // advances the scan past the boundary iff
                                // it is the quote, the escape byte or an
                                // interior character (the per-char
                                // lowering's exact_live set). Record it
                                // as the probe's completion certificate.
                                p.mark_complete_ascii(spec.eof_continuation_ascii());
                                if spec.eof_continuation_all_non_ascii() {
                                    p.mark_complete_non_ascii_all();
                                }
                            } else if p.collect_frontier {
                                // Broken inside an escape form at the
                                // input end: the single-byte
                                // continuation set is state-dependent,
                                // so no leaf may be certified.
                                p.complete_unknown = true;
                            }
                            if complete_quote {
                                p.mark_complete_byte(spec.quote as u8);
                            }
                        }
                    }
                }
                self.pending_trivia = pending_snapshot;
                let mut label = std::mem::take(&mut self.label_buf);
                label.clear();
                label.push_str("string literal");
                self.note_terminal_failure(break_pos, &label);
                self.label_buf = label;
                (
                    Err(ParseError::Failed {
                        position: break_pos,
                    }),
                    clean_stop,
                )
            }
        }
    }

    #[inline]
    fn frames_hash(&self) -> u64 {
        self.cont_hashes.last().copied().unwrap_or(0)
    }

    #[inline]
    fn push_cont(&mut self, frame: ContFrame) {
        let h = cont_frame_hash(self.frames_hash(), &frame);
        self.cont_frames.push(frame);
        self.cont_hashes.push(h);
    }

    #[inline]
    fn pop_cont(&mut self) -> Option<ContFrame> {
        self.cont_hashes.pop();
        self.cont_frames.pop()
    }

    /// `Atom::Viable` (rs#1210): the continuation-viability predicate.
    /// Succeeds (zero-width) iff the active continuation — the frames of
    /// every enclosing sequence and repetition up to the root — can
    /// complete the parse from `pos`. Mirrors the lookahead discipline
    /// for side effects: the probe runs inside a capture scope popped
    /// before either exit, so captures and state-slot writes never
    /// survive it. The probe is a pure function of the continuation
    /// (position, enclosing frames, visible captures), so its outcome is
    /// memoized under that key and shared by the nested probes the
    /// continuation parse itself triggers.
    fn parse_viable(&mut self, pos: usize) -> Result<AtomResult, ParseError> {
        if self.probe_depth >= MAX_VIABLE_PROBE_DEPTH {
            // Past the chain cap: accept provisionally; the outermost
            // probe drops the context-keyed memos when it returns.
            self.probe_capped = true;
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            });
        }
        let ctx = self.frames_hash();
        let sig = super::dynamic::capture_signature(&self.capture_state);
        let key = (pos as u32, ctx, sig);
        let ok = if let Some(&cached) = self.probe_memo.get(&key) {
            cached
        } else if !self.probe_active.insert(key) {
            // A probe that re-enters its own continuation is a zero-width
            // cycle: the coinductive reading accepts.
            true
        } else {
            let scoped = self.probe_depth == 0 || self.capture_sensitive;
            self.probe_depth += 1;
            if scoped {
                if let Err(error) = self.capture_state.try_push_scope() {
                    self.probe_depth -= 1;
                    self.probe_active.remove(&key);
                    return Err(error);
                }
            }
            let depth = self.cont_frames.len();
            // The continuation parse is a speculative derivation nested
            // inside the one being checked (rs#1210): it is charged to its
            // own recursion budget, not the enclosing derivation's, so a
            // probe whose continuation runs through the rest of the input
            // cannot exhaust the user's recursion limit. The probe's own
            // budget still bounds its rule recursion.
            let saved_dbg_depth = self.dbg_depth;
            let saved_recursion_depth = self.governor.current_depth();
            let saved_limit_hit = self.call_depth_limit_hit;
            self.dbg_depth = 0;
            self.governor.set_current_depth(0);
            let ok = self.probe_from(depth, pos);
            self.dbg_depth = saved_dbg_depth;
            self.governor.set_current_depth(saved_recursion_depth);
            self.call_depth_limit_hit = saved_limit_hit;
            if scoped {
                self.capture_state.pop_scope();
            }
            self.probe_depth -= 1;
            self.probe_active.remove(&key);
            if self.probe_capped {
                // Some nested probe along this continuation was truncated
                // by the chain cap: its results must not replay, and this
                // probe's own verdict rests on the truncated values.
                if self.probe_depth == 0 {
                    self.viable_cache.clear();
                    self.probe_memo.clear();
                    self.probe_capped = false;
                }
            } else {
                if self.probe_memo.len() > 2_000_000 {
                    self.probe_memo.clear();
                }
                self.probe_memo.insert(key, ok);
            }
            ok
        };
        if ok {
            Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            })
        } else {
            Err(ParseError::Failed { position: pos })
        }
    }

    /// Probe the continuation `cont_frames[..idx]` from `pos` (rs#1210):
    /// invariantly `self.cont_frames.len() == idx`. `Seq` frames run the
    /// pending tail of the sequence (with the same `consume_all`
    /// threading `parse_sequence` applies) and continue into the outer
    /// frames; `Rep` frames try the loop exit (minimum met; a
    /// consume-all shape requires the end of input) and another body
    /// iteration; the chain ends at the root's consume-all contract.
    fn probe_from(&mut self, idx: usize, pos: usize) -> bool {
        if idx == 0 {
            return !self.root_consume_all || pos == self.input.len();
        }
        let frame = match self.cont_frames.get(idx - 1) {
            Some(frame) => *frame,
            None => return false,
        };
        match frame {
            ContFrame::Seq {
                atom_id,
                next,
                consume_all,
            } => {
                let atoms: Vec<usize> = match self.grammar.get_atom(atom_id as usize) {
                    Some(Atom::Sequence { atoms }) => atoms.clone(),
                    _ => return false,
                };
                // The remainder runs with the outer frames only; each
                // remainder element is itself guarded by a frame for the
                // rest after it, so a nested viability guard sees the
                // full continuation.
                self.pop_cont();
                let mut cur = pos;
                let last = atoms.len().saturating_sub(1);
                let mut ok = true;
                for (i, atom) in atoms.iter().enumerate().skip(next as usize) {
                    self.push_cont(ContFrame::Seq {
                        atom_id,
                        next: (i + 1) as u32,
                        consume_all,
                    });
                    let outcome = self.try_atom_impl(*atom, cur, consume_all && i == last);
                    self.pop_cont();
                    match outcome {
                        Ok(r) => cur = r.end_pos,
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                self.push_cont(frame);
                if !ok {
                    return false;
                }
                self.pop_cont();
                let r = self.probe_from(idx - 1, cur);
                self.push_cont(frame);
                r
            }
            ContFrame::Rep {
                body,
                min,
                max,
                consume_all,
                done,
            } => {
                let mut p = pos;
                let mut done_so_far = done;
                loop {
                    let completed = done_so_far + 1;
                    if completed >= min && (!consume_all || p == self.input.len()) {
                        self.pop_cont();
                        let r = self.probe_from(idx - 1, p);
                        self.push_cont(frame);
                        if r {
                            return true;
                        }
                    }
                    let can_iter = max.is_none_or(|m| completed < m);
                    if !can_iter {
                        return false;
                    }
                    // Another body iteration: the active continuation for
                    // a nested guard inside the body is the loop frame
                    // with the incremented iteration count.
                    self.pop_cont();
                    self.push_cont(ContFrame::Rep {
                        body,
                        min,
                        max,
                        consume_all,
                        done: clamp_done(completed, min, max),
                    });
                    let outcome = self.try_atom_impl(body as usize, p, false);
                    self.pop_cont();
                    self.push_cont(frame);
                    match outcome {
                        Ok(r) if r.end_pos > p => {
                            done_so_far = completed;
                            p = r.end_pos;
                        }
                        _ => return false,
                    }
                }
            }
        }
    }

    fn parse_lookahead(
        &mut self,
        atom_id: usize,
        positive: bool,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        // A lookahead inspects without consuming: nothing its body did
        // may persist. Captures made inside it never survive, positive
        // or negative — and neither do state-slot writes (rs#1104):
        // PARG state slots live in the capture store (parsanol-ruby#129),
        // so the scope pushed here IS the predicate's state savepoint:
        // `pop_scope` runs before either exit (success and failure) and
        // restores every slot the body wrote through the generational
        // undo log — a `StateSwitch` reached through `!( dispatcher )`
        // (the ANTLR lexer-mode lowering, parsanol/grammars#57) leaves
        // the mode exactly as the guard found it. No separate savepoint
        // is taken: a grammar without state atoms pays nothing beyond the
        // capture scope it already needed.
        //
        // Memoization keeps its half of the contract (GH-76): the probe
        // of a state-writing atom must not become cacheable, so
        // `state_write_dependent` (parser_analysis.rs) still routes the
        // predicate and every state-writing atom under it past every
        // memo table — a replay would re-derive the outcome without the
        // slot write.
        perf_count!(self.scope_push);
        self.capture_state.try_push_scope()?;
        let inner = self.try_atom_impl(atom_id, pos, consume_all);
        self.capture_state.pop_scope();
        if self.compatibility == ParserCompatibility::Parslet
            && inner.as_ref().is_err_and(ParseError::is_abort)
        {
            return inner;
        }
        if matches!(&inner, Err(ParseError::RecursionLimitExceeded { .. })) {
            return inner;
        }
        if let Err(ParseError::InvalidGrammar { .. }) = inner {
            // Runtime-level abort (CustomRef): a lookahead must not
            // swallow it into "does not match" — see parse_alternative.
            return Err(ParseError::InvalidGrammar {
                reason: "runtime-level abort inside lookahead".to_string(),
            });
        }
        let matches = inner.is_ok();
        if matches == positive {
            Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            })
        } else {
            Err(ParseError::Failed { position: pos })
        }
    }

    /// PARG runtime-state write (parsanol-ruby#129): slots live in the
    /// capture store, so branch failure rolls writes back through the
    /// same undo discipline as captures. Literal form always succeeds
    /// and consumes nothing; the inline-expression form stores the
    /// expression's consumed text (the block_open pattern).
    #[inline]
    fn parse_state_set(
        &mut self,
        slot: &str,
        value: &Option<String>,
        expr: &Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        if let Some(literal) = value {
            self.capture_state.store(
                slot,
                super::capture_state::CaptureValue::text(literal.as_str()),
            );
            // State atoms never contribute to enclosing composites
            // (the interpreter's flatten drops them — the #129 spec
            // pins `((set m = "a") (state m) 1*alpha) as t` on "ab"
            // yielding "b").
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: Some(Box::new(self.capture_state.clone())),
            });
        }
        let expr_id = expr.ok_or_else(|| ParseError::InvalidGrammar {
            reason: "StateSet carries neither a literal value nor an expression".to_string(),
        })?;
        let result = self.try_atom_impl(expr_id, pos, consume_all)?;
        let span = self.input_span(pos, result.end_pos);
        self.capture_state
            .store(slot, super::capture_state::CaptureValue::text(span));
        // The expression form KEEPS the sub-atom's outcome — the Ruby
        // StateSet returns it (`outcome`), and captures on the set
        // (`(set fence = ...) as delimiter`) bind the matched fence
        // text through it.
        Ok(AtomResult {
            value: result.value,
            end_pos: result.end_pos,
            // rs#270: intermediate results carry no capture-state
            // clone — a full CaptureState clone per composite result
            // made cold parses quadratic on capture-heavy documents.
            // Consumers read the parser's state after the parse.
            capture_state: None,
        })
    }

    /// PARG runtime-state stack write (#994): appends a literal or the
    /// inline expression's consumed text onto the slot's list. Mirrors
    /// StateSet's two forms and return-value conventions (literal form
    /// is zero-width; the expression form keeps the sub-atom outcome).
    #[inline]
    fn parse_state_push(
        &mut self,
        slot: &str,
        value: &Option<String>,
        expr: &Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let current = self.capture_state.get(slot);
        let base: Vec<String> = match &current {
            None => Vec::new(),
            Some(v) => match v.as_stack() {
                Some(items) => items.to_vec(),
                None => {
                    self.note_failure(pos, format!("push({slot})"));
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        if let Some(literal) = value {
            let mut items = base;
            items.push(literal.clone());
            self.capture_state
                .store(slot, super::capture_state::CaptureValue::Stack(items));
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: Some(Box::new(self.capture_state.clone())),
            });
        }
        let expr_id = expr.ok_or_else(|| ParseError::InvalidGrammar {
            reason: "StatePush carries neither a literal value nor an expression".to_string(),
        })?;
        let result = self.try_atom_impl(expr_id, pos, consume_all)?;
        let span = self.input_span(pos, result.end_pos);
        let mut items = base;
        items.push(span.to_string());
        self.capture_state
            .store(slot, super::capture_state::CaptureValue::Stack(items));
        Ok(AtomResult {
            value: result.value,
            end_pos: result.end_pos,
            capture_state: None,
        })
    }

    /// PARG runtime-state stack operation (#994): matches a list slot's
    /// value verbatim at the position and returns the matched slice.
    /// `Pop` matches and removes the top (last pushed), `Shift` matches
    /// and removes the front (oldest — FIFO queue order), `Peek`
    /// matches the top without removing it. A missing/empty slot or a
    /// slot of another kind fails the atom without mutating.
    #[inline]
    fn parse_state_stack_op(
        &mut self,
        slot: &str,
        pos: usize,
        op: StackOp,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let label = |slot: &str| match op {
            StackOp::Pop => format!("pop({slot})"),
            StackOp::Peek => format!("peek({slot})"),
            StackOp::Shift => format!("shift({slot})"),
        };
        let value = self.capture_state.get(slot);
        let items: Vec<String> = match value.as_ref().and_then(|v| v.as_stack()) {
            Some(items) if !items.is_empty() => items.to_vec(),
            _ => {
                self.note_failure(pos, label(slot));
                return Err(ParseError::Failed { position: pos });
            }
        };
        let expected = match op {
            StackOp::Pop | StackOp::Peek => items.last().cloned().unwrap_or_default(),
            StackOp::Shift => items.first().cloned().unwrap_or_default(),
        };
        if !self.input_bytes[pos..].starts_with(expected.as_bytes()) {
            self.note_failure(pos, label(slot));
            return Err(ParseError::Failed { position: pos });
        }
        let len = expected.len();
        match op {
            StackOp::Pop => {
                let mut remaining = items;
                remaining.pop();
                self.capture_state
                    .store(slot, super::capture_state::CaptureValue::Stack(remaining));
            }
            StackOp::Shift => {
                let mut remaining = items;
                remaining.remove(0);
                self.capture_state
                    .store(slot, super::capture_state::CaptureValue::Stack(remaining));
            }
            StackOp::Peek => {}
        }
        Ok(AtomResult {
            value: self.arena.input_ref(pos, len),
            end_pos: pos + len,
            capture_state: None,
        })
    }

    /// PARG runtime-state counter write (#994): `StateInc`/`StateDec`
    /// add `delta` to the integer slot (absent reads as zero) and
    /// consume nothing. A slot of another kind fails the atom.
    #[inline]
    fn parse_state_counter(
        &mut self,
        slot: &str,
        delta: i64,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        let current = match self.capture_state.get(slot) {
            None => 0,
            Some(v) => match v.as_counter() {
                Some(n) => n,
                None => {
                    let label = if delta >= 0 { "inc" } else { "dec" };
                    self.note_failure(pos, format!("{label}({slot})"));
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        let next = current
            .checked_add(delta)
            .ok_or_else(|| ParseError::InvalidGrammar {
                reason: format!("state counter {slot:?} overflowed"),
            })?;
        self.capture_state
            .store(slot, super::capture_state::CaptureValue::Counter(next));
        Ok(AtomResult {
            value: AstNode::Nil,
            end_pos: pos,
            capture_state: None,
        })
    }

    /// PARG runtime-state counter test (#994): zero-width assertion
    /// that the integer slot equals `value` (absent reads as zero).
    #[inline]
    fn parse_state_count(
        &mut self,
        slot: &str,
        value: i64,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let current = match self.capture_state.get(slot) {
            None => 0,
            Some(v) => match v.as_counter() {
                Some(n) => n,
                None => {
                    self.note_failure(pos, format!("count({slot})"));
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        if current == value {
            Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            })
        } else {
            self.note_failure(pos, format!("count({slot})={value}"));
            Err(ParseError::Failed { position: pos })
        }
    }

    /// PARG runtime-state slot copy (#1002): copies the source slot's
    /// value verbatim into the destination slot, zero-width. A missing
    /// source fails the atom without mutating the destination.
    #[inline]
    fn parse_state_copy(
        &mut self,
        src: &str,
        dst: &str,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        let Some(value) = self.capture_state.get(src) else {
            self.note_failure(pos, format!("copy({src})"));
            return Err(ParseError::Failed { position: pos });
        };
        self.capture_state.store(dst, value);
        Ok(AtomResult {
            value: AstNode::Nil,
            end_pos: pos,
            capture_state: None,
        })
    }

    /// PARG runtime-state text equality (#1002): zero-width assertion
    /// that the scalar text slot equals `value`. A missing slot or a
    /// slot of another kind fails without mutating state.
    #[inline]
    fn parse_state_eq(
        &mut self,
        slot: &str,
        value: &str,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let current = self.capture_state.get(slot);
        let text = current
            .as_ref()
            .and_then(|v| v.state_text(self.input))
            .map(|text| text.into_owned());
        match text {
            Some(actual) if actual == value => Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            }),
            _ => {
                self.note_failure(pos, format!("eq({slot})={value:?}"));
                Err(ParseError::Failed { position: pos })
            }
        }
    }

    /// PARG runtime-state comparison: matches the slot's current value
    /// verbatim at the position (the block-delimiter close).
    #[inline]
    fn parse_state_match(
        &mut self,
        slot: &str,
        pos: usize,
        ascii_case_insensitive: bool,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let expected = self
            .capture_state
            .get(slot)
            .and_then(|v| v.state_text(self.input))
            .map(|text| text.into_owned());
        let Some(expected) = expected else {
            self.note_failure(pos, format!("state({slot})"));
            return Err(ParseError::Failed { position: pos });
        };
        let matches = if ascii_case_insensitive {
            pos.checked_add(expected.len())
                .and_then(|end| self.input_bytes.get(pos..end))
                .is_some_and(|actual| actual.eq_ignore_ascii_case(expected.as_bytes()))
        } else {
            self.input_bytes[pos..].starts_with(expected.as_bytes())
        };
        if matches {
            let len = expected.len();
            Ok(AtomResult {
                // The Ruby StateMatch atom returns the matched slice
                // (`[true, actual]`); valueing it as an input span keeps
                // enclosing sequences contiguous so named-capture spans
                // (and token coverage) include the state-matched text.
                value: self.arena.input_ref(pos, len),
                end_pos: pos + len,
                capture_state: None, // rs#270: no per-result state clone
            })
        } else {
            self.note_failure(pos, format!("state({slot})"));
            Err(ParseError::Failed { position: pos })
        }
    }

    /// PARG runtime-state dispatch: routes to the arm (or default)
    /// named by the slot's current value. A nil resolution fails the
    /// atom — native dynamic-callback parity.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn parse_state_switch(
        &mut self,
        slot: &str,
        arms: &std::collections::BTreeMap<String, String>,
        default: &Option<String>,
        arm_targets: &std::collections::BTreeMap<String, usize>,
        default_target: &Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let current = self
            .capture_state
            .get(slot)
            .and_then(|v| v.state_text(self.input))
            .map(|text| text.into_owned());
        let selected = current.as_deref().and_then(|c| arms.get(c));
        let rule_name = match selected {
            Some(rule) => Some(rule),
            None => default.as_ref(),
        };
        let Some(rule_name) = rule_name else {
            self.note_failure(pos, format!("switch({slot})"));
            return Err(ParseError::Failed { position: pos });
        };
        // #1001: prefer the resolved target atom id the wire carries
        // (works for capture-bearing targets that are never Named);
        // older artifacts carry no target ids and fall back to the
        // Named-atom name index.
        let target = match selected {
            Some(_) => arm_targets.get(rule_name).copied(),
            None => default_target.or_else(|| arm_targets.get(rule_name).copied()),
        };
        match target.or_else(|| self.named_atoms.get(rule_name.as_str()).copied()) {
            Some(atom_id) => self.try_atom_impl(atom_id, pos, consume_all),
            None => Err(ParseError::InvalidGrammar {
                reason: format!("StateSwitch references unknown rule {rule_name:?}"),
            }),
        }
    }

    /// PARG map-slot write (#644): stores a literal or an inline
    /// expression's consumed text under `key` (absent reads as the empty
    /// map). A slot of another kind fails the atom without mutating.
    #[inline]
    fn parse_state_map_set(
        &mut self,
        slot: &str,
        key: &str,
        value: &Option<String>,
        expr: &Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let mut map = match self.capture_state.get(slot) {
            None => std::collections::BTreeMap::new(),
            Some(current) => match current.as_map() {
                Some(map) => map.clone(),
                None => {
                    self.note_failure(pos, format!("set({slot}.{key})"));
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        if let Some(literal) = value {
            map.insert(key.to_string(), literal.clone());
            self.capture_state
                .store(slot, super::capture_state::CaptureValue::Map(map));
            return Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: Some(Box::new(self.capture_state.clone())),
            });
        }
        let expr_id = expr.ok_or_else(|| ParseError::InvalidGrammar {
            reason: "StateMapSet carries neither a literal value nor an expression".to_string(),
        })?;
        let result = self.try_atom_impl(expr_id, pos, consume_all)?;
        let span = self.input_span(pos, result.end_pos);
        map.insert(key.to_string(), span.to_string());
        self.capture_state
            .store(slot, super::capture_state::CaptureValue::Map(map));
        Ok(AtomResult {
            value: result.value,
            end_pos: result.end_pos,
            capture_state: None,
        })
    }

    /// PARG map-slot entry match (#644): matches the stored value for
    /// `key` verbatim at the position and consumes it.
    #[inline]
    fn parse_state_map_match(
        &mut self,
        slot: &str,
        key: &str,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let expected = match self.capture_state.get(slot) {
            None => None,
            Some(current) => match current.as_map() {
                Some(map) => map.get(key).cloned(),
                None => {
                    self.note_failure(pos, format!("state({slot}.{key})"));
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        let Some(expected) = expected else {
            self.note_failure(pos, format!("state({slot}.{key})"));
            return Err(ParseError::Failed { position: pos });
        };
        if !self.input_bytes[pos..].starts_with(expected.as_bytes()) {
            self.note_failure(pos, format!("state({slot}.{key})"));
            return Err(ParseError::Failed { position: pos });
        }
        let len = expected.len();
        Ok(AtomResult {
            value: self.arena.input_ref(pos, len),
            end_pos: pos + len,
            capture_state: None,
        })
    }

    /// PARG map-slot entry equality (#644): zero-width assertion that
    /// `slot.key` holds the literal text value.
    #[inline]
    fn parse_state_map_eq(
        &mut self,
        slot: &str,
        key: &str,
        value: &str,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        let current = self.capture_state.get(slot);
        let actual = match current.as_ref().and_then(|v| v.as_map()) {
            Some(map) => map.get(key),
            None => {
                self.note_failure(pos, format!("eq({slot}.{key})"));
                return Err(ParseError::Failed { position: pos });
            }
        };
        match actual {
            Some(text) if text == value => Ok(AtomResult {
                value: AstNode::Nil,
                end_pos: pos,
                capture_state: None,
            }),
            _ => {
                self.note_failure(pos, format!("eq({slot}.{key})={value:?}"));
                Err(ParseError::Failed { position: pos })
            }
        }
    }

    /// The base value a conditional switch evaluates against (#644):
    /// the slot's scalar text/counter, or the map entry for a keyed
    /// switch.
    fn state_cond_base(
        &mut self,
        slot: &str,
        key: Option<&str>,
        pos: usize,
    ) -> Result<StateCondBase, ParseError> {
        if let Some(key) = key {
            return match self.capture_state.get(slot) {
                None => Ok(StateCondBase::Absent),
                Some(current) => match current.as_map() {
                    Some(map) => match map.get(key) {
                        Some(text) => Ok(StateCondBase::Text(text.clone())),
                        None => Ok(StateCondBase::Absent),
                    },
                    None => {
                        self.note_failure(pos, format!("switch({slot}.{key})"));
                        Err(ParseError::Failed { position: pos })
                    }
                },
            };
        }
        match self.capture_state.get(slot) {
            None => Ok(StateCondBase::Absent),
            Some(current) => {
                if let Some(text) = current.state_text(self.input) {
                    Ok(StateCondBase::Text(text.into_owned()))
                } else if let Some(n) = current.as_counter() {
                    Ok(StateCondBase::Int(n))
                } else {
                    self.note_failure(pos, format!("switch({slot})"));
                    Err(ParseError::Failed { position: pos })
                }
            }
        }
    }

    /// Whether one condition arm matches the switched value (#644).
    fn state_cond_matches(
        &self,
        base: &StateCondBase,
        arm: &crate::portable::grammar::StateConditionArm,
    ) -> bool {
        let (left, right) = if let Some(text) = &arm.text {
            match base {
                StateCondBase::Text(current) => (
                    StateCondValue::Text(current.clone()),
                    StateCondValue::Text(text.clone()),
                ),
                _ => return false,
            }
        } else if let Some(int) = arm.int {
            let current = match base {
                StateCondBase::Int(n) => *n,
                StateCondBase::Absent => 0,
                StateCondBase::Text(_) => return false,
            };
            (StateCondValue::Int(current), StateCondValue::Int(int))
        } else if let Some(other) = &arm.slot {
            let other_base = match self.capture_state.get(other) {
                None => return false,
                Some(value) => {
                    if let Some(text) = value.state_text(self.input) {
                        StateCondBase::Text(text.into_owned())
                    } else if let Some(n) = value.as_counter() {
                        StateCondBase::Int(n)
                    } else {
                        return false;
                    }
                }
            };
            match (base, &other_base) {
                (StateCondBase::Text(l), StateCondBase::Text(r)) => (
                    StateCondValue::Text(l.clone()),
                    StateCondValue::Text(r.clone()),
                ),
                (StateCondBase::Int(l), StateCondBase::Int(r)) => {
                    (StateCondValue::Int(*l), StateCondValue::Int(*r))
                }
                (StateCondBase::Absent, StateCondBase::Int(r)) => {
                    (StateCondValue::Int(0), StateCondValue::Int(*r))
                }
                _ => return false,
            }
        } else {
            return false;
        };
        match arm.op.as_str() {
            "eq" => left == right,
            "ne" => left != right,
            "lt" => matches!(
                (&left, &right),
                (StateCondValue::Int(a), StateCondValue::Int(b)) if a < b
            ),
            "le" => matches!(
                (&left, &right),
                (StateCondValue::Int(a), StateCondValue::Int(b)) if a <= b
            ),
            "gt" => matches!(
                (&left, &right),
                (StateCondValue::Int(a), StateCondValue::Int(b)) if a > b
            ),
            "ge" => matches!(
                (&left, &right),
                (StateCondValue::Int(a), StateCondValue::Int(b)) if a >= b
            ),
            _ => false,
        }
    }

    /// PARG conditional state switch (#644): the first matching arm
    /// dispatches to its rule; `default` when none matches.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn parse_state_switch_cond(
        &mut self,
        slot: &str,
        key: &Option<String>,
        arms: &[crate::portable::grammar::StateConditionArm],
        default: &Option<String>,
        default_target: &Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let base = self.state_cond_base(slot, key.as_deref(), pos)?;
        let mut chosen: Option<(String, Option<usize>)> = None;
        for arm in arms {
            if self.state_cond_matches(&base, arm) {
                chosen = Some((arm.rule.clone(), arm.target));
                break;
            }
        }
        let (rule_name, arm_target) = match chosen {
            Some(found) => found,
            None => match default {
                Some(rule) => (rule.clone(), *default_target),
                None => {
                    let label = match key {
                        Some(k) => format!("switch({slot}.{k})"),
                        None => format!("switch({slot})"),
                    };
                    self.note_failure(pos, label);
                    return Err(ParseError::Failed { position: pos });
                }
            },
        };
        let target = arm_target.or_else(|| self.named_atoms.get(rule_name.as_str()).copied());
        match target {
            Some(atom_id) => self.try_atom_impl(atom_id, pos, consume_all),
            None => Err(ParseError::InvalidGrammar {
                reason: format!("StateSwitchCond references unknown rule {rule_name:?}"),
            }),
        }
    }

    /// PARG state-slot defaults seed (#644): installs the declared
    /// initial values into the fresh parse's capture state, then
    /// delegates to the entry root atom.
    #[inline]
    fn parse_state_seed(
        &mut self,
        defaults: &std::collections::BTreeMap<String, crate::portable::grammar::StateDefaultValue>,
        atom: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        use crate::portable::grammar::StateDefaultValue;
        for (slot, value) in defaults {
            let stored = match value {
                StateDefaultValue::Text(text) => {
                    super::capture_state::CaptureValue::text(text.as_str())
                }
                StateDefaultValue::Counter(n) => super::capture_state::CaptureValue::Counter(*n),
                StateDefaultValue::Stack(items) => {
                    super::capture_state::CaptureValue::Stack(items.clone())
                }
                StateDefaultValue::Map(map) => super::capture_state::CaptureValue::Map(map.clone()),
            };
            self.capture_state.store(slot, stored);
        }
        self.try_atom_impl(atom, pos, consume_all)
    }

    /// rs#1105: mark this parser as the lex pass's scratch parser.
    #[inline]
    pub(crate) fn set_token_lexing(&mut self, on: bool) {
        self.token_lexing = on;
    }

    /// PARG lexer token layer (rs#1105): lex this input under `layer`
    /// (the table is built once per parser) and parse the entry root.
    fn parse_tokens(
        &mut self,
        layer: &super::grammar::TokenLayer,
        atom: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        if self.token_table.is_none() {
            if self.token_lexing {
                return Err(ParseError::InvalidGrammar {
                    reason: "a Tokens wrapper inside a token rule body".to_string(),
                });
            }
            let table = super::token_layer::lex_into(self.grammar, layer, self.input, self.arena)?;
            self.token_table = Some(Box::new(table));
        }
        self.try_atom_impl(atom, pos, consume_all)
    }

    /// PARG token reference (rs#1105): match the token at the position
    /// (hidden tokens before it are walked over) when the named token
    /// rule — or its `type()` — produced it; the match consumes through
    /// the hidden tokens that follow. `"EOF"` is the reserved
    /// end-of-stream token: zero-width, it succeeds after any trailing
    /// hidden tokens.
    ///
    /// When the producing token rule body carried captures (rs#1171),
    /// the token's value is the captured body value the lex pass
    /// retained, so the capture binds exactly like a classic capture
    /// (`{ NAME: value }`); otherwise the value is the token's text span.
    fn parse_token(&mut self, name: &str, pos: usize) -> Result<AtomResult, ParseError> {
        if self.token_table.is_none() {
            if self.token_lexing {
                return Err(ParseError::InvalidGrammar {
                    reason: format!(
                        "Token({name:?}) inside a lexer token rule body: a token rule is \
                         character-level"
                    ),
                });
            }
            let layer = self.grammar.atoms.iter().find_map(|a| match a {
                Atom::Tokens { layer, .. } => Some(&**layer),
                _ => None,
            });
            let Some(layer) = layer else {
                return Err(ParseError::InvalidGrammar {
                    reason: format!(
                        "Token({name:?}) reached without a lexer token layer: the grammar \
                         carries no Tokens wrapper"
                    ),
                });
            };
            let table = super::token_layer::lex_into(self.grammar, layer, self.input, self.arena)?;
            self.token_table = Some(Box::new(table));
        }
        let lookup = match self.token_table.as_deref() {
            Some(table) => match table.visible_start(pos) {
                None => Err(pos),
                Some(start) => match table.token_at(start) {
                    Some((tok_name, end)) if tok_name == name => Ok((
                        start,
                        end,
                        table.visible_start(end).unwrap_or(end),
                        table.token_capture_at(start).cloned(),
                    )),
                    _ => Err(start),
                },
            },
            None => Err(pos),
        };
        let (start, end, after, capture) = match lookup {
            Ok(found) => found,
            Err(fail_pos) => {
                // A probe prefix that fails on a token reference can be
                // extended in ways the local byte-set model cannot name
                // (a longer lexer match, a new visible token, hidden
                // spans walked before the next one): record the
                // conservative frontier so the mask does not treat the
                // extension as dead (rs#1154).
                if let Some(p) = &mut self.probe {
                    p.mark_eof_all();
                }
                self.note_terminal_failure(fail_pos, name);
                return Err(ParseError::Failed { position: fail_pos });
            }
        };
        let value = if self.value_free {
            AstNode::Nil
        } else if let Some(captured) = capture {
            captured
        } else {
            self.arena.input_ref(start, end - start)
        };
        Ok(AtomResult {
            value,
            end_pos: after,
            capture_state: None,
        })
    }

    #[inline]
    fn parse_custom(&mut self, id: u64, pos: usize) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        use super::custom;
        match custom::parse_custom_atom(id, self.input, pos) {
            Some(result) => {
                let value = match result.value {
                    Some(node) => node,
                    None => self.arena.input_ref(pos, result.end_pos - pos),
                };
                Ok(AtomResult {
                    value,
                    end_pos: result.end_pos,
                    capture_state: None,
                })
            }
            None => Err(ParseError::Failed { position: pos }),
        }
    }

    /// Parse a capture atom
    ///
    /// Captures the result of parsing the inner atom under the given name.
    #[inline]
    fn parse_capture(
        &mut self,
        name: &str,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        let result = self.try_atom_impl(atom_id, pos, consume_all)?;

        // Store the capture: the span keeps text access cheap; the
        // parsed subtree travels with it because capture semantics
        // expose the TREE to dynamic blocks (Capture#apply parity,
        // coradoc block_style_exact verbatim cast). The subtree is
        // materialized to a self-contained portable value here so it
        // survives fragment-parser crossings without arena ties.
        let capture_value = super::capture_state::CaptureValue::new(pos, result.end_pos - pos);
        let shaped =
            super::parslet_transform::to_parslet_compatible(&result.value, self.arena, self.input);
        let node_value = super::transform::ast_to_value(&shaped, self.arena, self.input);
        let fingerprint = super::capture_state::value_fingerprint(&node_value);
        self.capture_state
            .store_with_node(name, capture_value, node_value, fingerprint);

        // rs#270: intermediate results carry no capture-state clone
        // (a full clone per capture atom made cold parses quadratic);
        // consumers read the parser's state after the parse.
        Ok(AtomResult {
            value: result.value,
            end_pos: result.end_pos,
            capture_state: None,
        })
    }

    /// Parse a scope atom
    ///
    /// Creates an isolated scope for captures. Any captures made inside
    /// will be discarded when the scope exits (unless explicitly promoted).
    #[inline]
    fn parse_scope(
        &mut self,
        atom_id: usize,
        pos: usize,
        consume_all: bool,
    ) -> Result<AtomResult, ParseError> {
        // Push a new scope
        self.capture_state.try_push_scope()?;

        // Parse the inner atom
        let result = self.try_atom_impl(atom_id, pos, consume_all);

        // Pop the scope (discards inner captures)
        self.capture_state.pop_scope();

        result.map(|r| AtomResult {
            value: r.value,
            end_pos: r.end_pos,
            capture_state: None, // rs#270: no per-result state clone
        })
    }

    /// Parse a dynamic atom
    ///
    /// Invokes a registered callback to determine which atom to parse.
    #[inline]
    fn parse_dynamic(&mut self, callback_id: u64, pos: usize) -> Result<AtomResult, ParseError> {
        if let Some(p) = &mut self.probe {
            p.mark_eof_all();
        }
        use super::dynamic::{with_dynamic_callback, DynamicContext};

        // Fragment recursion guard: a grammar whose dispatch never
        // converges (e.g. captures that stay invisible to the block)
        // recurses through nested fragment parses forever. Hard-fail
        // loudly instead of hanging (GH-76 follow-up). Depth and call
        // budget live in `dynamic` so both engines share one policy;
        // the RAII guard decrements on every exit path.
        let _guard = super::dynamic::enter_dynamic().ok_or(ParseError::Failed { position: pos })?;

        // Outcome replay (rs#174): the same dispatch at the same
        // position under the same captures replays its recorded end
        // position and subtree (None = failed dispatch) instead of
        // re-running a fresh-memo fragment parse. The key uses the
        // capture-state CONTENT signature, not a mutation counter:
        // backtracking churns the counter on every store while the
        // visible captures converge back to identical content, and a
        // counter key would miss on every attempt (the table-grammar
        // blowup). Two states with identical visible captures are
        // indistinguishable to a deterministic block.
        let capture_fp = super::dynamic::capture_signature(&self.capture_state);
        let outcome_key = (callback_id, pos, capture_fp);

        // B1 reference mode: dispatch caches are memoization too — the
        // block runs every time, exactly as the semantics state.
        if !self.reference && self.compatibility == ParserCompatibility::Strict {
            if std::env::var("PARSANOL_CACHE_TRACE").is_ok() {
                eprintln!(
                    "OUTCOME-LOOKUP cb={} pos={} fp={:016x} hit={}",
                    callback_id,
                    pos,
                    capture_fp,
                    self.dynamic_outcomes.contains_key(&outcome_key)
                );
            }
            if let Some(outcome) = self.dynamic_outcomes.get(&outcome_key) {
                return match outcome {
                    Some((end_pos, value)) => {
                        let value = value.clone();
                        Ok(AtomResult {
                            value,
                            end_pos: *end_pos,
                            capture_state: None,
                        })
                    }
                    None => Err(ParseError::Failed { position: pos }),
                };
            }

            // Dispatch cache (parsanol-ruby#80): a deterministic block's
            // fragment is a pure function of (input, pos, captures) — the
            // exact key below. A hit skips the host round-trip (block
            // call, atom JSON, grammar rebuild) and replays the recorded
            // capture writes — no context materialization at all.
            if let Some((fragment, root, writes)) =
                super::dynamic::cached_fragment(callback_id, pos, &self.capture_state, self.input)
            {
                for (name, value) in writes {
                    let cv = match value {
                        super::dynamic::WriteValue::Text(t) => {
                            super::capture_state::CaptureValue::text(t)
                        }
                        super::dynamic::WriteValue::Opaque(handle) => {
                            super::capture_state::CaptureValue::opaque(handle)
                        }
                    };
                    self.capture_state.store(&name, cv);
                }
                return self.parse_fragment(&fragment, root, pos);
            }
        }

        // Create context for callback. Capture subtrees ride inside
        // the capture state so the block reads the parsed TREE
        // (Capture#apply parity).
        let ctx = DynamicContext::new(self.input, pos, self.capture_state.clone());

        // Invoke callback: a fragment grammar (self-consistent atom
        // indices, the shape host bridges produce) wins over a single
        // index-free atom, which is appended to a grammar clone.
        let grammar = self.grammar;
        let mut resolved_fragment = false;
        let (temp_grammar, temp_atom_id) = with_dynamic_callback(callback_id, |cb| {
            if let Some((fragment, root)) = cb.resolve_fragment(&ctx) {
                resolved_fragment = true;
                return Some((fragment, root));
            }
            cb.resolve(&ctx).map(|atom| {
                let mut g = grammar.clone();
                let id = g.add_atom(atom);
                (g, id)
            })
        })
        .ok_or(ParseError::Failed { position: pos })?;

        // Writes the block made to its context (parsanol-ruby#80)
        // land in the enclosing capture scope: a failed enclosing
        // branch discards them with everything else the branch
        // captured, and later blocks read them through the seeded
        // state below. They are recorded with the cached fragment so
        // hits replay them.
        let writes = super::dynamic::take_pending_writes();
        for (name, value) in &writes {
            let cv = match value {
                super::dynamic::WriteValue::Text(t) => {
                    super::capture_state::CaptureValue::text(t.clone())
                }
                super::dynamic::WriteValue::Opaque(handle) => {
                    super::capture_state::CaptureValue::opaque(*handle)
                }
            };
            self.capture_state.store(name, cv);
        }

        // Cache ONLY self-consistent fragments (small host-atom
        // subtrees). The resolve path builds `grammar.clone() + atom`
        // — a full copy of the registered grammar PER DISPATCH
        // POSITION; caching those retained megabytes per distinct
        // document (parsanol-ruby#84).
        let result = if resolved_fragment
            && !self.reference
            && self.compatibility == ParserCompatibility::Strict
        {
            let stored = super::dynamic::store_dispatch_fragment(
                callback_id,
                pos,
                &self.capture_state,
                self.input,
                temp_grammar,
                temp_atom_id,
                writes,
            );
            self.parse_fragment(&stored, temp_atom_id, pos)
        } else {
            self.parse_fragment(&temp_grammar, temp_atom_id, pos)
        };
        if !self.reference && self.compatibility == ParserCompatibility::Strict {
            match &result {
                Ok(r) => {
                    self.dynamic_outcomes
                        .insert(outcome_key, Some((r.end_pos, r.value.clone())));
                }
                Err(ParseError::RecursionLimitExceeded { .. }) => {}
                Err(_) => {
                    if self.dynamic_outcomes.len() > 2_000_000 {
                        self.dynamic_outcomes.clear();
                    }
                    self.dynamic_outcomes.insert(outcome_key, None);
                }
            }
        }
        result
    }

    /// Parse a resolved fragment at `pos` against a temporary parser
    /// seeded with the parent's captures, merging results and adopting
    /// the subtree into the parent arena (GH-76). Shared by the
    /// resolved path and dispatch-cache hits.
    fn parse_fragment(
        &mut self,
        temp_grammar: &super::grammar::Grammar,
        temp_atom_id: usize,
        pos: usize,
    ) -> Result<AtomResult, ParseError> {
        let mut temp_arena = AstArena::for_input(self.input.len());
        let mut temp_parser = if self.reference {
            PortableParser::new_reference(temp_grammar, self.input, &mut temp_arena)
        } else {
            PortableParser::new(temp_grammar, self.input, &mut temp_arena)
        };
        temp_parser.ensure_walker_cache();
        temp_parser.set_compatibility(self.compatibility)?;
        let _ = temp_parser.set_diagnostics_policy(self.diagnostics_policy);
        temp_parser.set_failure_reporter(self.failure_reporter);
        // A fragment's failures ARE the parent's diagnostics (absolute
        // positions and labels cross the boundary): the fragment
        // parser always collects, whatever the parent's deferral.
        temp_parser.defer_labels = false;
        if self.failure_reporter == FailureReporter::Deepest {
            temp_parser.trivia_depth = self.trivia_depth;
        }
        temp_parser.reporter_failure = std::mem::take(&mut self.reporter_failure);
        // Seed the fragment's visible capture state wholesale
        // (rs#174 round 2): the per-name store loop pushed two undo-log
        // entries per capture per boundary crossing, and the merge-back
        // below doubled the log again — every nesting level multiplied
        // the log (1 → 2 → 4 → … → 296k entries on the coradoc 4-cell
        // table), each Shadow entry deep-cloning the previous node
        // tree (16GB). clone_visible copies the maps without the log;
        // the merge-back then replays only what the fragment CHANGED.
        //
        // Capture subtrees cross the fragment boundary too: nested
        // dynamic dispatches inside the fragment read the same parsed
        // trees the parent's blocks would (capture parity).
        let seed = self.capture_state.clone_visible();
        temp_parser.capture_state = seed.clone_visible();
        // The pending-trivia channel crosses the fragment boundary
        // (context parity): units captured before the dispatch attach
        // to Named captures inside it; whatever remains unattached
        // comes back to the parent.
        temp_parser.pending_trivia = std::mem::take(&mut self.pending_trivia);

        let result = temp_parser.try_atom_impl(temp_atom_id, pos, false);
        self.reporter_failure = std::mem::take(&mut temp_parser.reporter_failure);
        self.call_depth_limit_hit |= temp_parser.call_depth_limit_hit;
        // Dynamic fragments evaluate against the full input, so their cause
        // positions are already absolute byte offsets. Preserve those causes
        // before an error crosses the parser boundary; otherwise the parent
        // can report only an earlier failure outside the fragment. Strict
        // retains speculative failures, while legacy's application frames
        // discard them when the dynamic atom ultimately succeeds.
        let fragment_failure = temp_parser.take_failure();
        self.merge_failure(&fragment_failure);
        let result = result?;

        // Merge captures from temp parser: replay only what the
        // fragment CHANGED relative to its seed (rs#174 round 2). The
        // previous loop re-stored every name — including the parent's
        // own, unchanged — so each boundary crossing doubled the undo
        // log per nesting level.
        for name in temp_parser.capture_state.visible_names() {
            let new_value = temp_parser.capture_state.get(name);
            let old_value = seed.get(name);
            let text_changed = match (new_value, old_value) {
                (Some(a), Some(b)) => a != b || a.get_text(self.input) != b.get_text(self.input),
                (Some(_), None) | (None, Some(_)) => true,
                (None, None) => false,
            };
            let node_changed = match (
                temp_parser.capture_state.get_node(name),
                seed.get_node(name),
            ) {
                (Some(a), Some(b)) => a.fingerprint != b.fingerprint,
                (Some(_), None) | (None, Some(_)) => true,
                (None, None) => false,
            };
            if text_changed || node_changed {
                if let Some(value) = temp_parser.capture_state.get(name) {
                    self.capture_state.store(name, value);
                }
                if let (Some(value), Some(nc)) = (
                    temp_parser.capture_state.get(name),
                    temp_parser.capture_state.get_node(name),
                ) {
                    self.capture_state
                        .store_with_node(name, value, nc.value, nc.fingerprint);
                }
            }
        }

        // The subtree was built in the fragment's arena; pool-backed
        // nodes (arrays, hashes, interned strings) must be adopted
        // into the parent arena or they dangle (GH-76).
        let leftover_pending = std::mem::take(&mut temp_parser.pending_trivia);
        let value = self.arena.adopt_node(&temp_arena, &result.value);
        self.pending_trivia = leftover_pending;

        Ok(AtomResult {
            value,
            end_pos: result.end_pos,
            capture_state: Some(Box::new(self.capture_state.clone())),
        })
    }

    // ========================================================================
    // Rich Error Support
    // ========================================================================

    /// Parse with rich error reporting
    #[allow(clippy::result_large_err)]
    pub fn parse_with_rich_error(&mut self) -> Result<AstNode, super::error::RichError> {
        use super::error::{offset_to_line_col, RichError};
        self.ensure_walker_cache();

        match self.try_atom_with_error(self.grammar.root, 0, None) {
            Ok(result) => {
                if result.end_pos == self.input.len() {
                    Ok(result.value)
                } else {
                    let (line, col) = offset_to_line_col(self.input, result.end_pos);
                    Err(RichError::at_position(
                        format!(
                            "Incomplete parse: consumed {} of {} bytes",
                            result.end_pos,
                            self.input.len()
                        ),
                        result.end_pos,
                        line,
                        col,
                    ))
                }
            }
            Err(e) => Err(e),
        }
    }

    #[allow(clippy::result_large_err)]
    fn try_atom_with_error(
        &mut self,
        atom_id: usize,
        pos: usize,
        context: Option<&str>,
    ) -> Result<AtomResult, super::error::RichError> {
        use super::error::{offset_to_line_col, ErrorBuilder, RichError, Span};

        match self.try_atom_impl(atom_id, pos, false) {
            Ok(result) => Ok(result),
            Err(ParseError::Failed { position }) => {
                let (line, col) = offset_to_line_col(self.input, position);
                let span = Span::at(position, line, col);
                let atom = self.grammar.get_atom(atom_id);
                let message = self.describe_atom_failure(atom, position);

                let mut error = ErrorBuilder::new(message).span(span).build();
                if let Some(ctx) = context {
                    error = error.with_context(ctx);
                }
                Err(error)
            }
            Err(ParseError::Incomplete { expected, actual }) => {
                let (line, col) = offset_to_line_col(self.input, actual);
                Err(RichError::at_position(
                    format!("Incomplete: expected {} bytes, got {}", expected, actual),
                    actual,
                    line,
                    col,
                ))
            }
            Err(ParseError::RecursionLimitExceeded { depth, max_depth })
                if self.call_depth_limit_hit =>
            {
                Err(RichError::at_position(
                    format!("VM call depth exceeded: depth {depth} exceeds limit of {max_depth}"),
                    0,
                    1,
                    1,
                ))
            }
            Err(e) => {
                let pos = match &e {
                    ParseError::Internal { .. } => pos,
                    _ => 0,
                };
                let (line, col) = offset_to_line_col(self.input, pos);
                Err(RichError::at_position(e.to_string(), pos, line, col))
            }
        }
    }

    /// The input text of `[start, end)`; a raw probe offset inside a
    /// multi-byte character (rs#1111) has no span — `""`, not a
    /// panicking slice.
    #[inline]
    fn input_span(&self, start: usize, end: usize) -> &str {
        self.input.get(start..end).unwrap_or("")
    }

    fn describe_atom_failure(&self, atom: Option<&Atom>, pos: usize) -> String {
        // `get`: a failure note may carry a raw probe offset inside a
        // multi-byte character (rs#1111); slicing there would panic.
        let char_at = if let Some(c) = self.input.get(pos..).and_then(|rest| rest.chars().next()) {
            format!("{c:?}")
        } else if pos < self.input.len() {
            "mid-character".to_string()
        } else {
            "end of input".to_string()
        };

        match atom {
            Some(Atom::Str { pattern }) => format!("Expected {:?}, found {}", pattern, char_at),
            Some(Atom::Re { pattern }) => {
                format!("Expected pattern {:?}, found {}", pattern, char_at)
            }
            Some(Atom::Sequence { atoms }) => {
                format!(
                    "Failed to match sequence of {} items at {}",
                    atoms.len(),
                    char_at
                )
            }
            Some(Atom::Alternative { atoms }) => {
                format!(
                    "Expected one of {} alternatives, found {}",
                    atoms.len(),
                    char_at
                )
            }
            Some(Atom::Repetition { min, max, .. }) => {
                let max_str = max
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "∞".to_string());
                format!("Expected {}..{} repetitions at {}", min, max_str, char_at)
            }
            Some(Atom::Named { name, .. }) => format!("Failed to match {:?} at {}", name, char_at),
            Some(Atom::Lookahead { positive, .. }) => {
                if *positive {
                    format!("Positive lookahead failed at {}", char_at)
                } else {
                    format!("Negative lookahead failed at {}", char_at)
                }
            }
            _ => format!("Failed to match at {}", char_at),
        }
    }

    // ========================================================================
    // Tracing Support
    // ========================================================================

    /// Parse with tracing
    pub fn parse_with_trace(&mut self) -> (Result<AstNode, ParseError>, super::debug::ParseTrace) {
        self.ensure_walker_cache();
        let mut trace = super::debug::ParseTrace::new();
        let result = self.try_atom_traced(self.grammar.root, 0, 0, &mut trace);

        let final_result = match result {
            Ok(parse_result) => {
                if parse_result.end_pos == self.input.len() {
                    Ok(parse_result.value)
                } else {
                    Err(ParseError::Incomplete {
                        expected: self.input.len(),
                        actual: parse_result.end_pos,
                    })
                }
            }
            Err(e) => Err(e),
        };

        (final_result, trace)
    }

    fn try_atom_traced(
        &mut self,
        atom_id: usize,
        pos: usize,
        depth: usize,
        trace: &mut super::debug::ParseTrace,
    ) -> Result<AtomResult, ParseError> {
        use super::debug::{TraceAction, TraceEntry};

        trace.add(TraceEntry {
            position: pos,
            atom_id,
            action: TraceAction::Enter,
            depth,
        });

        // Skip cache for atoms that don't benefit from memoization
        if self.grammar.is_no_cache(atom_id) {
            // Trace path explores plain (non-consume-all) semantics.
            let result = self.parse_atom_uncached(atom_id, pos, false);
            match &result {
                Ok(r) => {
                    trace.add(TraceEntry {
                        position: pos,
                        atom_id,
                        action: TraceAction::Match {
                            length: r.end_pos - pos,
                        },
                        depth,
                    });
                }
                Err(_) => {
                    trace.add(TraceEntry {
                        position: pos,
                        atom_id,
                        action: TraceAction::Fail,
                        depth,
                    });
                }
            }
            return result;
        }

        let cache_hit = self
            .cache
            .get(pos as u32, atom_id as u16, self.arena.generation())
            .map(|e| (e.success, e.end_pos, e.to_node()));

        if let Some((success, end_pos, cached_node)) = cache_hit {
            trace.add(TraceEntry {
                position: pos,
                atom_id,
                action: TraceAction::CacheHit,
                depth,
            });

            return if success {
                Ok(AtomResult {
                    value: cached_node,
                    end_pos: end_pos as usize,
                    capture_state: None,
                })
            } else {
                Err(ParseError::Failed { position: pos })
            };
        }

        let result = self.parse_atom_uncached(atom_id, pos, false);

        match &result {
            Ok(r) => {
                trace.add(TraceEntry {
                    position: pos,
                    atom_id,
                    action: TraceAction::Match {
                        length: r.end_pos - pos,
                    },
                    depth,
                });
            }
            Err(_) => {
                trace.add(TraceEntry {
                    position: pos,
                    atom_id,
                    action: TraceAction::Fail,
                    depth,
                });
            }
        }

        result
    }
}
