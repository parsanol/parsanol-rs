//! The boundary-frontier resume for the constrained-decoding session
//! parse (rs#1079).
//!
//! The `SessionOracle` re-parses its prefix on every mask step. The
//! retained memo makes everything strictly below the boundary a hit, but
//! the spine from the root down to the input end is re-derived every
//! step: every structural atom ending at the boundary is uncached (its
//! outcome depends on the input ending there) and re-dispatched, along
//! with its already-completed siblings (cache hits). The fixed-cost diet
//! of rs#1091 took the surrounding work out; the spine remained ~55% of
//! the step.
//!
//! This module is an explicit-stack evaluator for the certified
//! combinator class (`leaf_certificate` grammars: `Str`/`Re`/`Sequence`/
//! `Alternative`/`Repetition`/`Named`/`Entity`/`Cut`/`Ignore`/`Constant`,
//! value-free, strict). It produces the same memo entries and probe
//! observations as the recursive walker — it calls the same terminal
//! evaluators — while making the parse state at the input end an
//! explicit value.
//!
//! The persisted state is the frame stack (and the pending leaf call) at
//! the moment of the parse's FIRST EOF observation. Everything decided
//! before that point reads only bytes strictly below the boundary, so it
//! is invariant under an appended token: a step whose prefix extends the
//! previous one resumes from that state and derives only the delta past
//! the old boundary. A diverging prefix (a rewind, a branch switch)
//! discards the frontier and starts cold from the root.
//!
//! Exactness rests on one invariant: an atom's outcome depends on the
//! input ending at the boundary only if its derivation records an EOF
//! observation (`ProbeState::mark_eof_*`). All such observations happen
//! in the leaf evaluations, which are the only snapshot points.

use super::{ClassLeaf, ParserCompatibility, PortableParser};
use crate::portable::ast::{AstNode, ParseError};
use crate::portable::cache::{CacheEntry, RETAINED_PERSISTENT_BIT};
use crate::portable::grammar::{Atom, Grammar};

/// One leaf call to re-execute on resume: the atom, its start position
/// and the consume_all threading bit. The atom is the alias-resolved
/// one (the probe path dispatches the resolved atom directly).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingCall {
    atom: u16,
    pos: u32,
    consume_all: bool,
    /// When the pending call is a named string span that failed at the
    /// clean interior end of input (rs#1168): the offset the scan
    /// reached — the resume continues the scan there instead of
    /// re-scanning the span from `pos`.
    span_stop: Option<u32>,
}

/// One explicit-stack frame: the combinator being evaluated, its start
/// position, the consume_all bit it was called with, the `eof_events`
/// counter at its entry (for the memo insert decision), and the
/// combinator's own progress state.
#[derive(Clone, Copy, Debug)]
struct Frame {
    atom: u16,
    start: u32,
    consume_all: bool,
    eof_entry: u64,
    kind: FrameKind,
}

#[derive(Clone, Copy, Debug)]
enum FrameKind {
    /// `Atom::Sequence`: `idx` is the index of the item being evaluated.
    Seq { idx: u16 },
    /// `Atom::Alternative`: `idx` is the branch being evaluated and
    /// `dead_from` the smallest branch index whose whole suffix
    /// (`dead_from..`) is VERIFIED definitively dead at this frame's
    /// start position (rs#1079). It starts at the branch count (the
    /// empty suffix) and only ever shrinks; a frame whose `idx + 1`
    /// reaches it fails without dispatching the tail.
    Alt { idx: u16, dead_from: u16 },
    /// `Atom::Repetition` general loop.
    Rep {
        body: u16,
        min: u32,
        max: Option<u32>,
        cur_pos: u32,
        count: u32,
    },
    /// `Atom::Named` without a string-span spec (pass-through inner).
    Named,
    /// `Atom::Ignore` (pass-through inner).
    Ignore,
}

/// The persisted boundary frontier: the parse state at the previous
/// step's first EOF observation. `pending` is `None` when there is
/// nothing to resume (a parse that never touched EOF, or a discarded
/// frontier).
#[derive(Debug, Default)]
pub(crate) struct MaskFrontier {
    frames: Vec<Frame>,
    /// Capacity carrier for the per-step snapshot copy.
    scratch: Vec<Frame>,
    pending: Option<PendingCall>,
    /// The input length the held state was captured under: a resume is
    /// valid only for an input that extends exactly that prefix.
    at_len: usize,
    /// Diagnostic (rs#1079): the alternative tails the machine skipped
    /// on a verified-definitive dead suffix.
    pub(crate) tail_skips: u64,
    /// Diagnostic (rs#1079): the merged char-class alternative leaves
    /// evaluated as one bitmap test instead of the branch dispatches.
    pub(crate) class_leaves: u64,
    /// Diagnostic (rs#1079): the class-leaf repetition bulk scans.
    pub(crate) class_rep_bulks: u64,
}

impl MaskFrontier {
    /// Whether a resumable state is held for an input of `len` bytes.
    pub(crate) fn is_resumable(&self, len: usize) -> bool {
        self.pending.is_some() && self.at_len == len
    }

    /// Drop the held state.
    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.pending = None;
        self.at_len = 0;
    }
}

/// The outcome of one atom evaluation: the success end position, or the
/// failure class. Mirrors the recursive walker's error propagation (the
/// combinators treat different `ParseError` variants differently).
#[derive(Clone, Debug)]
enum MErr {
    /// `ParseError::Failed`: the branch did not match, and whether the
    /// outcome survives an appended byte is NOT established.
    Fail,
    /// A DEFINITIVE failure (rs#1079): the derivation that produced it
    /// recorded no EOF observation, so it is a function of the bytes
    /// strictly below the input end — no extension of the input can turn
    /// it into a match. This is the same fact `machine_finish` tests to
    /// insert a retained-persistent failure entry (rs#988), carried with
    /// the outcome so an alternative frame can verify a dead branch tail
    /// without a memo probe per branch.
    DeadFail,
    /// Any other error, preserved for the propagation rules.
    Error(ParseError),
}

impl MErr {
    #[inline]
    fn from_error(e: ParseError) -> Self {
        match e {
            ParseError::Failed { .. } => MErr::Fail,
            other => MErr::Error(other),
        }
    }

    /// The recursive `parse_alternative` propagates only these two.
    fn alt_propagates(&self) -> bool {
        matches!(
            self,
            MErr::Error(
                ParseError::InvalidGrammar { .. } | ParseError::RecursionLimitExceeded { .. }
            )
        )
    }

    /// The recursive `parse_repetition` propagates only this one (Strict).
    fn rep_propagates(&self) -> bool {
        matches!(self, MErr::Error(ParseError::RecursionLimitExceeded { .. }))
    }

    /// The wrapper (`try_atom_impl`) skips the failure insert for these.
    fn skips_failure_insert(&self) -> bool {
        matches!(
            self,
            MErr::Error(
                ParseError::InvalidGrammar { .. } | ParseError::RecursionLimitExceeded { .. }
            )
        )
    }
}

type MOut = Result<u32, MErr>;

/// The machine's control state between the last outcome and the next
/// dispatch.
enum Step {
    Call {
        atom: u16,
        pos: u32,
        consume_all: bool,
        eof_entry: u64,
    },
    Ret(MOut),
}

/// Copy the live frame stack into `buf` (reusing its capacity).
#[inline]
fn copy_frames(buf: &mut Vec<Frame>, stack: &[Frame]) {
    buf.clear();
    buf.extend_from_slice(stack);
}

/// Mirror a frame's verified-dead suffix into the persisted snapshot
/// (rs#1079). The snapshot is a copy of the same stack taken earlier in
/// this step (frames below the top are never replaced, only the top is
/// pushed or popped), so `depth` addresses the same frame; the atom and
/// start guard the identity, and a frame the snapshot does not hold (the
/// snapshot was taken below it, or not at all) keeps its own value.
#[inline]
fn mirror_dead_from(snap_buf: &mut [Frame], depth: usize, atom: u16, start: u32, dead_from: u16) {
    let Some(frame) = snap_buf.get_mut(depth) else {
        return;
    };
    if frame.atom != atom || frame.start != start {
        return;
    }
    if let FrameKind::Alt {
        dead_from: held, ..
    } = &mut frame.kind
    {
        if dead_from < *held {
            *held = dead_from;
        }
    }
}

impl<'a> PortableParser<'a> {
    #[inline]
    fn probe_eof_events(&self) -> u64 {
        self.probe.as_ref().map(|p| p.eof_events).unwrap_or(0)
    }

    /// The session probe's policy byte for `atom` (the same table
    /// `try_atom_impl` reads; the fallback mirrors its table-less path).
    #[inline]
    fn machine_policy(&self, atom: usize) -> u8 {
        if let Some(policy) = &self.probe_policy {
            return policy[atom];
        }
        let mut p = 0u8;
        if self.terminal_direct.get(atom).is_some_and(|&d| d) {
            p |= super::PROBE_TERMINAL_DIRECT;
        }
        if self.grammar.is_no_cache(atom) {
            p |= super::PROBE_NO_CACHE;
        }
        if self.dynamic_dependent.get(atom).is_some_and(|&d| d) {
            p |= super::PROBE_DYNAMIC_DEPENDENT;
        }
        if self.state_write_dependent.get(atom).is_some_and(|&d| d) {
            p |= super::PROBE_STATE_WRITE_DEPENDENT;
        }
        if self.capture_write_dependent.get(atom).is_some_and(|&d| d) {
            p |= super::PROBE_CAPTURE_WRITE_DEPENDENT;
        }
        p
    }

    /// The memo insert protocol of `try_atom_impl` for one completed
    /// atom of the machine's class (success or failure), plus the
    /// consume_all re-check. Returns the outcome the parent sees.
    #[inline(always)]
    fn machine_finish(
        &mut self,
        atom: u16,
        start: u32,
        consume_all: bool,
        eof_entry: u64,
        out: MOut,
        node: &AstNode,
    ) -> MOut {
        match out {
            Ok(end) => {
                if consume_all && end as usize != self.input.len() {
                    return Err(MErr::Fail);
                }
                let eof_now = self.probe_eof_events();
                // The success insert skip: an outcome that observed EOF
                // is not cacheable (a longer probe input invalidates it),
                // and the session's prefix retention drops anything
                // ending at the input end (rs#1040).
                if eof_now == eof_entry
                    && end as usize != self.input.len()
                    // The read-reach gate (rs#1253): only an outcome whose
                    // derivation read no byte past its end position stays
                    // sound under the session retention's `end_pos < lcp`
                    // prune.
                    && self.memo_reachable(end as usize)
                {
                    let mut entry =
                        CacheEntry::from_node(start, atom, end, node, self.arena.generation());
                    entry.set_consume_all(consume_all);
                    self.cache.insert(entry);
                }
                if end as usize > self.max_end_pos {
                    self.max_end_pos = end as usize;
                }
                self.machine_tail_mark(consume_all, end);
                Ok(end)
            }
            Err(MErr::Fail | MErr::DeadFail) => {
                let eof_now = self.probe_eof_events();
                if eof_now == eof_entry {
                    // Definitive failure (rs#988): decided by the bytes
                    // before the input end, retained across steps — when
                    // the read-reach gate admits it (rs#1253: a failure
                    // whose derivation read past the failing byte would
                    // be shadowed across a rewind, so it is not
                    // memoized; it is still a definitive failure for
                    // this walk's tail-skip verdict).
                    if self.memo_reachable(start as usize) {
                        let mut entry = CacheEntry::failure(start, atom);
                        entry.set_consume_all(consume_all);
                        entry.generation |= RETAINED_PERSISTENT_BIT;
                        self.cache.insert(entry);
                    }
                    // The outcome is definitive for THIS atom too: its
                    // whole derivation recorded no EOF observation.
                    return Err(MErr::DeadFail);
                }
                // An EOF-dependent failure is not retained: the session's
                // prefix retention drops it on every step (an extension
                // can turn it into a match). Inserting it would pay the
                // hash insert and a retention drop for an entry no later
                // dispatch of the step reads: the boundary exploration
                // tries each (atom, pos) once.
                Err(MErr::Fail)
            }
            Err(e) => {
                if e.skips_failure_insert() {
                    return Err(e);
                }
                // A non-`Failed`, non-`InvalidGrammar`/`Recursion` error
                // (e.g. a timeout): the wrapper inserts an unmarked
                // failure entry and propagates the error unchanged.
                let mut entry = CacheEntry::failure(start, atom);
                entry.set_consume_all(consume_all);
                self.cache.insert(entry);
                Err(e)
            }
        }
    }

    /// Evaluate a direct terminal (`policy` TERMINAL_DIRECT): the
    /// `parse_atom_uncached` call and the consume_all check of the
    /// direct branch in `try_atom_impl`. No memo traffic.
    #[inline]
    fn machine_direct_terminal(
        &mut self,
        grammar: &'a Grammar,
        atom: usize,
        pos: usize,
        consume_all: bool,
    ) -> MOut {
        let eof_entry = self.probe_eof_events();
        let r = match grammar.get_atom(atom) {
            Some(Atom::Str { pattern }) => self.parse_str(pattern, pos),
            Some(Atom::Re { pattern }) => self.parse_re(atom, pattern, pos),
            _ => {
                return Err(MErr::Error(ParseError::Internal {
                    message: "terminal_direct atom is not a terminal".to_string(),
                }))
            }
        };
        match r {
            Ok(result) => {
                if consume_all && result.end_pos != self.input.len() {
                    return Err(MErr::Fail);
                }
                if result.end_pos > self.max_end_pos {
                    self.max_end_pos = result.end_pos;
                }
                self.machine_tail_mark(consume_all, result.end_pos as u32);
                Ok(result.end_pos as u32)
            }
            Err(e) => Err(match MErr::from_error(e) {
                // The direct-terminal lane writes no memo entry, so the
                // leaf's own EOF observation is the whole proof: a
                // mismatch on a byte below the input end records none,
                // and no extension can turn it into a match.
                MErr::Fail if self.probe_eof_events() == eof_entry => MErr::DeadFail,
                other => other,
            }),
        }
    }

    /// The `try_atom_impl` tail's consume_all observation: an application
    /// that had to consume the whole input and did records it. Along the
    /// consume_all spine this only happens when the root itself consumes
    /// the input (a complete document), where the mask step consults no
    /// frontier observation — recorded anyway, so the machine's probe
    /// state is the walker's exactly.
    #[inline]
    fn machine_tail_mark(&mut self, consume_all: bool, end: u32) {
        if consume_all && end as usize == self.input.len() {
            if let Some(p) = &mut self.probe {
                p.mark_eof_all();
            }
        }
    }

    /// The memo lookup: does `atom`, called at `pos` with `consume_all`,
    /// take a memo hit? Returns `Some(outcome)`.
    #[inline]
    fn machine_memo_hit(&mut self, atom: u16, pos: u32, consume_all: bool) -> Option<MOut> {
        let gen = self.arena.generation();
        let hit = self
            .cache
            .get_ca(pos, atom, gen, consume_all)
            .map(|e| (e.success, e.end_pos, e.is_retained_persistent()));
        let (success, end, definitive) = hit?;
        // A replayed outcome carries the cached dependency bound
        // (rs#1253): everything below `end + 1`.
        self.note_read(end as usize + 1);
        Some(if success {
            if consume_all && end as usize != self.input.len() {
                Err(MErr::Fail)
            } else {
                if end as usize > self.max_end_pos {
                    self.max_end_pos = end as usize;
                }
                self.machine_tail_mark(consume_all, end);
                Ok(end)
            }
        } else if definitive {
            // A retained-persistent failure (rs#988): its derivation
            // recorded no EOF observation, so the outcome is definitive.
            Err(MErr::DeadFail)
        } else {
            Err(MErr::Fail)
        })
    }

    /// The repetition finalize: the min and consume_all checks of
    /// `parse_repetition` (Strict).
    #[inline]
    fn rep_finish(&self, count: u32, min: u32, cur_pos: u32, consume_all: bool) -> MOut {
        if count < min {
            return Err(MErr::Fail);
        }
        if consume_all && cur_pos as usize != self.input.len() {
            return Err(MErr::Fail);
        }
        Ok(cur_pos)
    }

    /// The class-leaf bitmap of a repetition's body when the general
    /// loop's body evaluations can run as one bulk scan (rs#1079): the
    /// body resolves (through the probe alias table) to a one-byte ASCII
    /// class leaf — a `Re` class, or a merged class `Alternative`. The
    /// raw-body `Re` case the `CharacterPattern` bulk branch above
    /// handles is excluded so that branch keeps its own pinned probe
    /// observations.
    #[inline]
    fn merged_rep_leaf(&self, body: usize) -> Option<ClassLeaf> {
        if let Some(Atom::Re { pattern }) = self.grammar.get_atom(body) {
            if self.char_pattern_for(body, pattern).is_some() {
                return None;
            }
        }
        let table = self.probe_class_leaf.as_ref()?;
        let resolved = match &self.probe_alias {
            Some(alias) => alias.get(body).copied().unwrap_or(body as u16),
            None => body as u16,
        };
        table.get(resolved as usize).copied().flatten()
    }

    /// The bulk scan of a repetition whose body is a one-byte ASCII
    /// class leaf (rs#1079). Each body evaluation of the general loop
    /// consumes exactly one matching byte, so the run is the maximal
    /// bitmap-matching prefix (clipped to `max`). The probe observations
    /// are the general loop's: the body leaf is evaluated once at the
    /// input end unless the loop stopped at `max`, and its EOF mark is
    /// the union frontier set plus the completion set; the outcome
    /// mirrors `rep_finish` (min, consume_all).
    fn machine_class_repetition_bulk(
        &mut self,
        bitmap: [u64; 2],
        min: usize,
        max: Option<usize>,
        pos: usize,
        consume_all: bool,
    ) -> MOut {
        let bytes = self.input_bytes;
        let n = self.input.len();
        let mut i = pos;
        while i < n {
            let b = bytes[i];
            if b >= 128 || bitmap[(b >> 6) as usize] & (1u64 << (b & 63)) == 0 {
                break;
            }
            i += 1;
        }
        // Read-reach (rs#1253): the scan ran to `i` (the break byte
        // included when one exists).
        self.note_read((i + 1).min(n));
        let run = i - pos;
        let count = max.map_or(run, |m| run.min(m));
        let end = pos + count;
        if i == n && max.is_none_or(|m| run < m) {
            if let Some(p) = &mut self.probe {
                p.mark_eof_set(bitmap, false);
                p.mark_complete_ascii(bitmap);
            }
        }
        if count < min || (consume_all && end != n) {
            // The body's successful iterations updated `max_end_pos`
            // before the repetition's own failure.
            if count > 0 && end > self.max_end_pos {
                self.max_end_pos = end;
            }
            return Err(MErr::Fail);
        }
        Ok(end as u32)
    }

    /// The explicit-stack frontier parse (rs#1079). `extend` is whether
    /// the current input extends the previous step's prefix; when it
    /// does and a frontier is held, the machine resumes from the saved
    /// frame stack and pending leaf call, so it derives only the delta
    /// past the old boundary. Otherwise it starts cold from the root.
    ///
    /// Returns `Ok(())` iff the root matched and consumed the whole
    /// input (the `PortableParser::parse` success contract); the probe
    /// observations are in the parser's `ProbeState`, and the memo
    /// inserts follow the recursive walker's protocol.
    ///
    /// `#[inline]` (rs#1168 floor): the single hot caller
    /// (`SessionOracle::fill_mask_words_step`) inlines the machine so
    /// its loop state stays in registers and the frame-snapshot copies
    /// inline at the snapshot sites — the same shape a fat-LTO build
    /// produces, without requiring LTO for the whole binding crate.
    #[inline]
    pub(crate) fn parse_mask_frontier(
        &mut self,
        frontier: &mut MaskFrontier,
        extend: bool,
    ) -> Result<(), ParseError> {
        debug_assert!(self.value_free, "the frontier machine is value-free only");
        debug_assert!(
            self.probe.is_some(),
            "the frontier machine needs a probe state"
        );
        debug_assert_eq!(self.compatibility, ParserCompatibility::Strict);
        debug_assert!(!self.reference);

        // The read-reach frontier is per step's parse (rs#1253); the
        // machine lets it accumulate monotonically over the step (a
        // sound over-approximation of each completed atom's reads).
        self.read_reach = 0;

        let grammar: &'a Grammar = self.grammar;

        let mut stack: Vec<Frame> = std::mem::take(&mut frontier.frames);
        let mut snap_buf: Vec<Frame> = std::mem::take(&mut frontier.scratch);
        let resume = extend && frontier.pending.is_some();
        let mut scan_hint: Option<u32> = None;
        let mut state = if resume {
            let pending = frontier.pending.take().expect("checked resumable frontier");
            scan_hint = pending.span_stop;
            // The snapshot is taken before the parse's first EOF
            // observation: every frame's entry counter was zero (and the
            // fresh probe state restarts at zero).
            for f in &mut stack {
                f.eof_entry = 0;
            }
            Step::Call {
                atom: pending.atom,
                pos: pending.pos,
                consume_all: pending.consume_all,
                eof_entry: 0,
            }
        } else {
            stack.clear();
            frontier.pending = None;
            Step::Call {
                atom: grammar.root as u16,
                pos: 0,
                consume_all: true,
                eof_entry: 0,
            }
        };

        let mut snap_call: Option<PendingCall> = None;

        let result: MOut = loop {
            match state {
                Step::Call {
                    atom,
                    pos,
                    consume_all,
                    eof_entry,
                } => {
                    // The resume hint (rs#1168) belongs to the pending call
                    // only: the first Call of a resumed step takes it.
                    let scan_resume = scan_hint.take();
                    // Call-depth guard (the try_atom_impl depth check).
                    if self.max_call_depth != 0 && stack.len() as u64 >= self.max_call_depth {
                        break Err(MErr::Error(ParseError::RecursionLimitExceeded {
                            depth: stack.len() + 1,
                            max_depth: self.max_call_depth as usize,
                        }));
                    }
                    let atom = match &self.probe_alias {
                        Some(alias) => alias[atom as usize],
                        None => atom,
                    };
                    let policy = self.machine_policy(atom as usize);
                    if policy & super::PROBE_TERMINAL_DIRECT != 0 {
                        let out = self.machine_direct_terminal(
                            grammar,
                            atom as usize,
                            pos as usize,
                            consume_all,
                        );
                        // The first EOF observation snapshots the state:
                        // the stack plus this leaf call, re-executed on
                        // the next extension.
                        if snap_call.is_none() && self.probe_eof_events() != 0 {
                            copy_frames(&mut snap_buf, &stack);
                            snap_call = Some(PendingCall {
                                atom,
                                pos,
                                consume_all,
                                span_stop: None,
                            });
                        }
                        state = Step::Ret(out);
                        continue;
                    }
                    // The memo lane.
                    if let Some(out) = self.machine_memo_hit(atom, pos, consume_all) {
                        state = Step::Ret(out);
                        continue;
                    }
                    // The merged char-class alternative leaf (rs#1079):
                    // an `Alternative` whose branches all resolve to
                    // one-byte ASCII class `Re`s (a table entry built by
                    // `class_leaf_table`) is one bitmap test. Every
                    // branch below the input end either matches the byte
                    // (one byte, no probe observation) or fails without
                    // consulting the end; at the input end each branch
                    // records the same `mark_eof_set`/`mark_complete`
                    // pair, so the union bitmap records their union.
                    // The atom's own memo entry (success or definitive
                    // failure) is the frame path's own `machine_finish`.
                    if policy & super::PROBE_MERGED_CLASS != 0 {
                        if let Some(leaf) = self
                            .probe_class_leaf
                            .as_ref()
                            .and_then(|t| t.get(atom as usize))
                            .copied()
                            .flatten()
                        {
                            frontier.class_leaves += 1;
                            let out: MOut = if (pos as usize) < self.input.len() {
                                let b = self.input_bytes[pos as usize];
                                // Read-reach (rs#1253): the leaf read one byte.
                                self.note_read(pos as usize + 1);
                                if leaf.matches(b) {
                                    let end = pos + 1;
                                    if consume_all && end as usize != self.input.len() {
                                        Err(MErr::Fail)
                                    } else {
                                        // The direct-terminal lane's
                                        // consume_all tail mark.
                                        if consume_all {
                                            if let Some(p) = &mut self.probe {
                                                p.mark_eof_all();
                                            }
                                        }
                                        Ok(end)
                                    }
                                } else {
                                    Err(MErr::Fail)
                                }
                            } else {
                                if let Some(p) = &mut self.probe {
                                    p.mark_eof_set(leaf.ascii, false);
                                    p.mark_complete_ascii(leaf.ascii);
                                }
                                Err(MErr::Fail)
                            };
                            // The first EOF observation snapshots the
                            // stack plus this leaf call, re-executed on
                            // the next extension.
                            if snap_call.is_none() && self.probe_eof_events() != 0 {
                                copy_frames(&mut snap_buf, &stack);
                                snap_call = Some(PendingCall {
                                    atom,
                                    pos,
                                    consume_all,
                                    span_stop: None,
                                });
                            }
                            state = Step::Ret(self.machine_finish(
                                atom,
                                pos,
                                consume_all,
                                eof_entry,
                                out,
                                &AstNode::Nil,
                            ));
                            continue;
                        }
                    }
                    // A miss: decompose by atom kind. Every leaf arm
                    // snapshots at the first EOF observation, exactly as
                    // the direct terminal above.
                    match grammar.get_atom(atom as usize) {
                        Some(Atom::Str { pattern }) => {
                            let r = self.parse_str(pattern, pos as usize);
                            let (out, node) = match r {
                                Ok(result) => (Ok(result.end_pos as u32), result.value),
                                Err(e) => (Err(MErr::from_error(e)), AstNode::Nil),
                            };
                            if snap_call.is_none() && self.probe_eof_events() != 0 {
                                copy_frames(&mut snap_buf, &stack);
                                snap_call = Some(PendingCall {
                                    atom,
                                    pos,
                                    consume_all,
                                    span_stop: None,
                                });
                            }
                            state = Step::Ret(self.machine_finish(
                                atom,
                                pos,
                                consume_all,
                                eof_entry,
                                out,
                                &node,
                            ));
                        }
                        Some(Atom::Re { pattern }) => {
                            let r = self.parse_re(atom as usize, pattern, pos as usize);
                            let (out, node) = match r {
                                Ok(result) => (Ok(result.end_pos as u32), result.value),
                                Err(e) => (Err(MErr::from_error(e)), AstNode::Nil),
                            };
                            if snap_call.is_none() && self.probe_eof_events() != 0 {
                                copy_frames(&mut snap_buf, &stack);
                                snap_call = Some(PendingCall {
                                    atom,
                                    pos,
                                    consume_all,
                                    span_stop: None,
                                });
                            }
                            state = Step::Ret(self.machine_finish(
                                atom,
                                pos,
                                consume_all,
                                eof_entry,
                                out,
                                &node,
                            ));
                        }
                        Some(Atom::Sequence { atoms }) => {
                            if atoms.is_empty() {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    pos,
                                    consume_all,
                                    eof_entry,
                                    Ok(pos),
                                    &AstNode::Nil,
                                ));
                            } else {
                                let last = atoms.len() - 1;
                                stack.push(Frame {
                                    atom,
                                    start: pos,
                                    consume_all,
                                    eof_entry,
                                    kind: FrameKind::Seq { idx: 0 },
                                });
                                state = Step::Call {
                                    atom: atoms[0] as u16,
                                    pos,
                                    consume_all: consume_all && last == 0,
                                    eof_entry: self.probe_eof_events(),
                                };
                            }
                        }
                        Some(Atom::Alternative { atoms }) => {
                            if atoms.is_empty() {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    pos,
                                    consume_all,
                                    eof_entry,
                                    Err(MErr::Fail),
                                    &AstNode::Nil,
                                ));
                            } else {
                                stack.push(Frame {
                                    atom,
                                    start: pos,
                                    consume_all,
                                    eof_entry,
                                    kind: FrameKind::Alt {
                                        idx: 0,
                                        dead_from: atoms.len() as u16,
                                    },
                                });
                                state = Step::Call {
                                    atom: atoms[0] as u16,
                                    pos,
                                    consume_all,
                                    eof_entry: self.probe_eof_events(),
                                };
                            }
                        }
                        Some(Atom::Repetition {
                            atom: body,
                            min,
                            max,
                            tag,
                        }) => {
                            // The bulk char-class scan is a leaf op with
                            // its own probe observations (`parse_repetition`
                            // runs it before the general loop).
                            let bulk_pattern = match grammar.get_atom(*body) {
                                Some(Atom::Re { pattern }) => Some(pattern.as_str()),
                                _ => None,
                            };
                            if let Some(char_pattern) = bulk_pattern
                                .and_then(|pattern| self.char_pattern_for(*body, pattern))
                            {
                                let r = self.parse_repetition_bulk(
                                    *body,
                                    bulk_pattern.expect("checked just above"),
                                    char_pattern.predicate(),
                                    *min,
                                    *max,
                                    *tag,
                                    pos as usize,
                                    consume_all,
                                );
                                let (out, node) = match r {
                                    Ok(result) => (Ok(result.end_pos as u32), result.value),
                                    Err(e) => (Err(MErr::from_error(e)), AstNode::Nil),
                                };
                                if snap_call.is_none() && self.probe_eof_events() != 0 {
                                    copy_frames(&mut snap_buf, &stack);
                                    snap_call = Some(PendingCall {
                                        atom,
                                        pos,
                                        consume_all,
                                        span_stop: None,
                                    });
                                }
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    pos,
                                    consume_all,
                                    eof_entry,
                                    out,
                                    &node,
                                ));
                            } else if let Some(leaf) = self.merged_rep_leaf(*body) {
                                // A repetition whose body resolves to a
                                // merged class leaf (rs#1079): one bulk
                                // scan with the general loop's probe
                                // observations.
                                frontier.class_rep_bulks += 1;
                                let out = self.machine_class_repetition_bulk(
                                    leaf.ascii,
                                    *min,
                                    *max,
                                    pos as usize,
                                    consume_all,
                                );
                                if snap_call.is_none() && self.probe_eof_events() != 0 {
                                    copy_frames(&mut snap_buf, &stack);
                                    snap_call = Some(PendingCall {
                                        atom,
                                        pos,
                                        consume_all,
                                        span_stop: None,
                                    });
                                }
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    pos,
                                    consume_all,
                                    eof_entry,
                                    out,
                                    &AstNode::Nil,
                                ));
                            } else {
                                stack.push(Frame {
                                    atom,
                                    start: pos,
                                    consume_all,
                                    eof_entry,
                                    kind: FrameKind::Rep {
                                        body: *body as u16,
                                        min: (*min).min(u32::MAX as usize) as u32,
                                        max: max.map(|m| m.min(u32::MAX as usize) as u32),
                                        cur_pos: pos,
                                        count: 0,
                                    },
                                });
                                state = Step::Call {
                                    atom: *body as u16,
                                    pos,
                                    consume_all: false,
                                    eof_entry: self.probe_eof_events(),
                                };
                            }
                        }
                        Some(Atom::Named { name, atom: inner }) => {
                            if let Some(spec) = self.string_span_spec_for(*inner) {
                                // A resumed span continues its scan from the
                                // checkpoint the previous step reached in the
                                // clean interior state (rs#1168) instead of
                                // re-scanning from the open quote; the call
                                // hands back the new checkpoint.
                                let (r, span_stop) = self.parse_named_string_span_resumed(
                                    atom as usize,
                                    name,
                                    &spec,
                                    pos as usize,
                                    scan_resume.map(|p| p as usize),
                                );
                                let (out, node) = match r {
                                    Ok(result) => (Ok(result.end_pos as u32), result.value),
                                    Err(e) => (Err(MErr::from_error(e)), AstNode::Nil),
                                };
                                if snap_call.is_none() && self.probe_eof_events() != 0 {
                                    copy_frames(&mut snap_buf, &stack);
                                    snap_call = Some(PendingCall {
                                        atom,
                                        pos,
                                        consume_all,
                                        span_stop: span_stop.map(|p| p as u32),
                                    });
                                }
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    pos,
                                    consume_all,
                                    eof_entry,
                                    out,
                                    &node,
                                ));
                            } else {
                                stack.push(Frame {
                                    atom,
                                    start: pos,
                                    consume_all,
                                    eof_entry,
                                    kind: FrameKind::Named,
                                });
                                state = Step::Call {
                                    atom: *inner as u16,
                                    pos,
                                    consume_all,
                                    eof_entry: self.probe_eof_events(),
                                };
                            }
                        }
                        Some(Atom::Ignore { atom: inner }) => {
                            stack.push(Frame {
                                atom,
                                start: pos,
                                consume_all,
                                eof_entry,
                                kind: FrameKind::Ignore,
                            });
                            state = Step::Call {
                                atom: *inner as u16,
                                pos,
                                consume_all,
                                eof_entry: self.probe_eof_events(),
                            };
                        }
                        // Zero-width, memo-lane atoms: the wrapper caches
                        // their outcome like any structural atom.
                        Some(Atom::Cut) | Some(Atom::Constant { .. }) => {
                            state = Step::Ret(self.machine_finish(
                                atom,
                                pos,
                                consume_all,
                                eof_entry,
                                Ok(pos),
                                &AstNode::Nil,
                            ));
                        }
                        other => {
                            // The machine only runs on certified grammars;
                            // an atom outside the class is an engine bug.
                            let message = format!(
                                "frontier machine: atom {atom} is outside the certified class: {other:?}"
                            );
                            break Err(MErr::Error(ParseError::InvalidGrammar { reason: message }));
                        }
                    }
                }
                Step::Ret(out) => {
                    let Some(frame) = stack.pop() else {
                        break out;
                    };
                    let Frame {
                        atom,
                        start,
                        consume_all,
                        eof_entry,
                        kind,
                    } = frame;
                    match kind {
                        FrameKind::Named | FrameKind::Ignore => {
                            // Pass-through: the inner outcome is the atom's.
                            state = Step::Ret(self.machine_finish(
                                atom,
                                start,
                                consume_all,
                                eof_entry,
                                out,
                                &AstNode::Nil,
                            ));
                        }
                        FrameKind::Seq { idx } => match out {
                            Ok(end) => {
                                let next = idx as usize + 1;
                                let (next_atom, last) = match grammar.get_atom(atom as usize) {
                                    Some(Atom::Sequence { atoms }) => {
                                        (atoms.get(next).copied(), atoms.len() - 1)
                                    }
                                    _ => unreachable!("a Seq frame holds a Sequence atom"),
                                };
                                if let Some(child) = next_atom {
                                    stack.push(Frame {
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        kind: FrameKind::Seq { idx: next as u16 },
                                    });
                                    state = Step::Call {
                                        atom: child as u16,
                                        pos: end,
                                        consume_all: consume_all && next == last,
                                        eof_entry: self.probe_eof_events(),
                                    };
                                } else {
                                    state = Step::Ret(self.machine_finish(
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        Ok(end),
                                        &AstNode::Nil,
                                    ));
                                }
                            }
                            Err(e) => {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    start,
                                    consume_all,
                                    eof_entry,
                                    Err(e),
                                    &AstNode::Nil,
                                ));
                            }
                        },
                        FrameKind::Alt { idx, dead_from } => match out {
                            Ok(_) => {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    start,
                                    consume_all,
                                    eof_entry,
                                    out,
                                    &AstNode::Nil,
                                ));
                            }
                            Err(e) if e.alt_propagates() => {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    start,
                                    consume_all,
                                    eof_entry,
                                    Err(e),
                                    &AstNode::Nil,
                                ));
                            }
                            Err(branch) => {
                                // The branch failed (or was swallowed): try
                                // the next alternative at the same start.
                                let atoms = match grammar.get_atom(atom as usize) {
                                    Some(Atom::Alternative { atoms }) => atoms,
                                    _ => unreachable!("an Alt frame holds an Alternative atom"),
                                };
                                let next = idx as usize + 1;
                                // rs#1079: a definitively failed branch
                                // extends the verified-dead suffix by one.
                                let mut dead_from = dead_from;
                                if matches!(branch, MErr::DeadFail) && next as u16 >= dead_from {
                                    dead_from = idx;
                                    mirror_dead_from(
                                        &mut snap_buf,
                                        stack.len(),
                                        atom,
                                        start,
                                        dead_from,
                                    );
                                }
                                if next as u16 >= dead_from {
                                    // The verified-definitive alternative
                                    // tail skip (rs#1079): every remaining
                                    // branch fails on the bytes below the
                                    // input end, so the alternative fails
                                    // without dispatching them. A
                                    // definitive failure writes nothing its
                                    // dispatch could have written (no memo
                                    // entry a hit would repeat, no probe
                                    // observation — every EOF observation
                                    // bumps `eof_events`, and every
                                    // completion mark follows one), so the
                                    // skip is invisible to the wire.
                                    if next < atoms.len() {
                                        frontier.tail_skips += 1;
                                    }
                                    state = Step::Ret(self.machine_finish(
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        Err(MErr::Fail),
                                        &AstNode::Nil,
                                    ));
                                    continue;
                                }
                                let next_atom = atoms.get(next).copied();
                                if let Some(child) = next_atom {
                                    stack.push(Frame {
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        kind: FrameKind::Alt {
                                            idx: next as u16,
                                            dead_from,
                                        },
                                    });
                                    state = Step::Call {
                                        atom: child as u16,
                                        pos: start,
                                        consume_all,
                                        eof_entry: self.probe_eof_events(),
                                    };
                                } else {
                                    state = Step::Ret(self.machine_finish(
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        Err(MErr::Fail),
                                        &AstNode::Nil,
                                    ));
                                }
                            }
                        },
                        FrameKind::Rep {
                            body,
                            min,
                            max,
                            cur_pos,
                            count,
                        } => match out {
                            Ok(end) => {
                                let progressed = end != cur_pos;
                                let new_count = count + 1;
                                let max_reached = max.is_some_and(|m| new_count >= m);
                                if progressed && !max_reached {
                                    stack.push(Frame {
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        kind: FrameKind::Rep {
                                            body,
                                            min,
                                            max,
                                            cur_pos: end,
                                            count: new_count,
                                        },
                                    });
                                    state = Step::Call {
                                        atom: body,
                                        pos: end,
                                        consume_all: false,
                                        eof_entry: self.probe_eof_events(),
                                    };
                                } else {
                                    let out2 = self.rep_finish(new_count, min, end, consume_all);
                                    state = Step::Ret(self.machine_finish(
                                        atom,
                                        start,
                                        consume_all,
                                        eof_entry,
                                        out2,
                                        &AstNode::Nil,
                                    ));
                                }
                            }
                            Err(e) if e.rep_propagates() => {
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    start,
                                    consume_all,
                                    eof_entry,
                                    Err(e),
                                    &AstNode::Nil,
                                ));
                            }
                            Err(_) => {
                                // Body failure: the loop ends.
                                let out2 = self.rep_finish(count, min, cur_pos, consume_all);
                                state = Step::Ret(self.machine_finish(
                                    atom,
                                    start,
                                    consume_all,
                                    eof_entry,
                                    out2,
                                    &AstNode::Nil,
                                ));
                            }
                        },
                    }
                }
            }
        };

        // Persist the frontier snapshot for the next step (if any).
        frontier.pending = snap_call;
        frontier.at_len = if snap_call.is_some() {
            self.input.len()
        } else {
            0
        };
        if snap_call.is_some() {
            std::mem::swap(&mut frontier.frames, &mut snap_buf);
        }
        // The other buffer keeps its capacity for the next snapshot.
        frontier.scratch = stack;

        match result {
            Ok(end) => {
                if end as usize == self.input.len() {
                    if let Some(p) = &mut self.probe {
                        p.mark_eof_all();
                    }
                    Ok(())
                } else {
                    Err(ParseError::Incomplete {
                        expected: self.input.len(),
                        actual: end as usize,
                    })
                }
            }
            Err(MErr::Fail | MErr::DeadFail) => Err(ParseError::Failed { position: 0 }),
            Err(MErr::Error(e)) => {
                if matches!(e, ParseError::RecursionLimitExceeded { .. }) {
                    self.cache.clear();
                    self.legacy_cache.clear();
                    self.legacy_diagnostic_bytes = 0;
                    self.pending_failure.clear();
                    self.dyn_cache.clear();
                    self.dynamic_outcomes.clear();
                }
                Err(e)
            }
        }
    }
}
