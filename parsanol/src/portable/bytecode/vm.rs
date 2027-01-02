//! Bytecode VM execution engine
//!
//! This module implements the virtual machine that executes compiled bytecode.
//! The VM uses a stack-based backtracking approach inspired by LPeg.

use super::capture::{CaptureFrame, CaptureProcessor};
use super::error::{instruction_to_expected, ErrorTracker};
use super::instruction::Instruction;
use super::program::{NegTerm, Program};
use crate::portable::arena::{AstArena, COMPACT_RATIO_BUDGET};
use crate::portable::ast::{AstNode, ParseError, ParseResult};
use crate::portable::capture_state::CaptureState;
use crate::portable::char_class::utf8_char_len;
use crate::portable::grammar::LookSpec;
use crate::portable::regex_cache;

/// Start clock for the VM's timeout guard.
///
/// `std::time::Instant::now()` is unsupported (and panics) on
/// `wasm32-unknown-unknown`; rs#1176 armed the compiled front door in
/// the wasm tier and the first VM parse hit that panic. The wasm build
/// reads JavaScript's `Date.now()` through js-sys instead; without the
/// `wasm` feature the clock is inert (elapsed 0), matching the default
/// `timeout_ms == 0` guard.
struct VmClock {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    start: std::time::Instant,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    start_ms: f64,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
#[inline]
fn wasm_now_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "wasm")))]
#[inline]
fn wasm_now_ms() -> f64 {
    0.0
}

impl VmClock {
    #[inline]
    fn now() -> Self {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            Self {
                start: std::time::Instant::now(),
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Self {
                start_ms: wasm_now_ms(),
            }
        }
    }

    #[inline]
    fn elapsed_ms(&self) -> u64 {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            self.start.elapsed().as_millis() as u64
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            (wasm_now_ms() - self.start_ms).max(0.0) as u64
        }
    }
}

/// Maximum capture stack depth
const MAX_CAPTURE_DEPTH: usize = 100_000;

/// An open repetition: its iteration count, where the last counted
/// iteration ended, and whether that iteration consumed nothing.
#[derive(Debug, Clone, Copy)]
struct RepRegister {
    count: u32,
    last_end: usize,
    stalled: bool,
}

/// VM configuration options
#[derive(Debug, Clone)]
pub struct VMConfig {
    /// Maximum input size in bytes
    pub max_input_size: usize,

    /// Maximum recursion depth (backtrack stack depth)
    pub max_recursion_depth: usize,

    /// Timeout in milliseconds (0 = no timeout)
    pub timeout_ms: u64,

    /// Maximum memory usage in bytes
    pub max_memory: usize,

    /// Enable debug tracing
    pub debug: bool,
}

impl Default for VMConfig {
    fn default() -> Self {
        Self {
            max_input_size: 100_000_000, // 100MB
            max_recursion_depth: 10_000,
            timeout_ms: 30_000,      // 30 seconds
            max_memory: 500_000_000, // 500MB
            debug: false,
        }
    }
}

/// Result of VM execution
#[derive(Debug, Clone)]
pub struct VMResult {
    /// The parsed AST node
    pub value: AstNode,
    /// Final position in the input
    pub end_pos: usize,
}

/// Packrat memo entry for a rule call: the end position and the value
/// the rule produced. Success-only (rs#1134): a failed rule body is
/// never stored — the failure entries drained the table's cap (they
/// were 93% of entries and ~never hit), saturating it so the
/// successes that do hit could no longer be stored.
///
/// `read_hi` is the exclusive upper bound of input positions the
/// rule's outcome depended on (the consumed span plus every lookahead
/// probe). It is only maintained in edit-aware session mode
/// (rs#1155): an edit-aware session keeps an entry across an edit
/// only when the edit starts at or after `read_hi` (a prefix entry)
/// or the entry starts at or after the edit's old end (a suffix
/// entry, re-keyed by the edit delta).
#[derive(Debug, Clone)]
pub(crate) struct MemoEntry {
    pub(crate) end_pos: u32,
    pub(crate) read_hi: u32,
    pub(crate) value: AstNode,
}

/// Rule-call memoization counters (rs#1134): the measurement hook for
/// the selective-memoization work. Accumulated only after
/// [`BytecodeVM::enable_profiling`] (the same opt-in as the opcode
/// histogram), so an ordinary parse pays one `None` check per call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoStats {
    /// Rule calls that consulted the memo (`can_memo` true).
    pub lookups: u64,
    /// Lookups answered from a stored success.
    pub hits_success: u64,
    /// Lookups that missed (the rule body runs).
    pub misses: u64,
    /// Successful outcomes stored.
    pub stores_success: u64,
    /// Stores skipped because the table already held the cap.
    pub stores_skipped: u64,
    /// The table's high-water mark in entries.
    pub max_entries: usize,
    /// The table's entry count when queried.
    pub final_entries: usize,
    /// The table's capacity at the moment profiling was enabled.
    pub initial_capacity: usize,
    /// Rules whose adaptive memo gate closed during the parse.
    pub gated_rules: usize,
}

/// Per-rule memo outcome counters (rs#1134 profiling): one slot per
/// instruction pc, indexed by the rule body pc a `Call` targets.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuleMemoStat {
    /// Calls that consulted the memo for this rule.
    pub calls: u64,
    /// Lookups answered from the memo.
    pub hits: u64,
    /// Outcomes stored for this rule.
    pub stores: u64,
}

/// The memo entry-count cap (see `memo_store`).
const MEMO_MAX: usize = 2_000_000;

/// Adaptive selective memoization (rs#1134): a rule whose memo lookups
/// have missed this many times in a row (without a single hit) stops
/// being memoized for the rest of the parse. Such a rule is not being
/// re-entered at the same position — every lookup missed and the body
/// re-ran anyway — so the map probe and the outcome store are pure
/// cost for it. A rule that hits resets its counter.
pub(crate) const MEMO_GATE_MISSES: u16 = 256;

/// The `memo_gate` value marking a rule as no longer memoized.
const MEMO_GATE_OFF: u16 = u16::MAX;

/// The memo's key: the rule body pc and the input position packed into
/// one word (the VM only enables the memo for inputs that fit u32
/// positions, so both halves are exact).
#[inline]
pub(crate) fn memo_key(rule_pc: usize, pos: usize) -> u64 {
    ((rule_pc as u64) << 32) | (pos as u32 as u64)
}

/// Multiply-xor hasher for the memo's packed `(rule pc, position)`
/// keys. The packrat writes and reads on every rule call, and the
/// default sip hasher showed as the hot loop's largest block (hash per
/// op plus the un-pre-sized table's rehash churn); only key identity
/// matters here, never avalanche quality or iteration order.
#[derive(Default)]
pub(crate) struct MemoHasher(u64);

impl MemoHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_96);
    }
}

impl std::hash::Hasher for MemoHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(buf));
        }
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.add(word);
    }

    #[inline]
    fn write_usize(&mut self, word: usize) {
        self.add(word as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Default)]
pub(crate) struct MemoBuild;

impl std::hash::BuildHasher for MemoBuild {
    type Hasher = MemoHasher;
    fn build_hasher(&self) -> MemoHasher {
        MemoHasher(0)
    }
}

pub(crate) type MemoMap = std::collections::HashMap<u64, MemoEntry, MemoBuild>;

/// The executor-side routed-element plan (tranche 6, envelopes in
/// tranche 7): the compiler's descriptor tree with hash names resolved
/// to interned indices — built once per `DfaRun` dispatch, walked per
/// iteration. An `Envelope` node reads its per-inner-iteration cuts
/// from the dynamic lane at its envelope ordinal.
#[derive(Debug, Clone)]
enum AsmNode {
    Bare,
    Hash(u32),
    Nested(Vec<AsmNode>),
    HashNested(u32, Vec<AsmNode>),
    Envelope(usize),
    HashEnvelope(u32, usize),
    /// Tranche 9: the per-arm CHOICE — the assembly picks the arm
    /// whose LAST leaf slot carries a cut (the arms' ranges are
    /// contiguous from the choice's first slot).
    Choice(Vec<AsmChoiceArm>),
    /// The Named wrap around a choice: the pick as Choice, the value
    /// assembled as {name: the arm's value}.
    HashChoice(u32, Vec<AsmChoiceArm>),
}

/// One tranche-9 choice arm's resolved plan + slot count.
#[derive(Debug, Clone)]
struct AsmChoiceArm {
    plan: Box<AsmNode>,
    leaf_count: u8,
}

/// The flat per-leaf descriptors' LEAF count (the fallback path: one
/// descriptor per leaf).
fn plan_leaf_count(names: &[super::dfa_table::ElementDesc]) -> usize {
    names.len()
}

/// The tranche-9 tree's ENVELOPE count (the dynamic inner-cut lane).
fn plan_tree9_envelope_count(plans: &[super::dfa_table::ElementPlanTree9]) -> usize {
    fn count(plan: &super::dfa_table::ElementPlanTree9) -> usize {
        match plan {
            super::dfa_table::ElementPlanTree9::Envelope(_)
            | super::dfa_table::ElementPlanTree9::HashEnvelope(_, _) => 1,
            super::dfa_table::ElementPlanTree9::Nested(children)
            | super::dfa_table::ElementPlanTree9::HashNested(_, children) => {
                children.iter().map(count).sum()
            }
            super::dfa_table::ElementPlanTree9::Choice(arms) => {
                arms.iter().map(|arm| count(&arm.plan)).sum()
            }
            super::dfa_table::ElementPlanTree9::HashChoice(_, arms) => {
                arms.iter().map(|arm| count(&arm.plan)).sum()
            }
            _ => 0,
        }
    }
    plans.iter().map(count).sum()
}

/// Resolve the tranche-9 plan tree (the per-arm CHOICE lane) into the
/// executor-side plan.
fn resolve_plan_tree9(
    plans: &[super::dfa_table::ElementPlanTree9],
    arena: &mut crate::portable::arena::AstArena,
) -> Vec<AsmNode> {
    fn resolve(
        plan: &super::dfa_table::ElementPlanTree9,
        arena: &mut crate::portable::arena::AstArena,
        env_counter: &mut usize,
    ) -> AsmNode {
        match plan {
            super::dfa_table::ElementPlanTree9::Bare
            | super::dfa_table::ElementPlanTree9::RefBare => AsmNode::Bare,
            super::dfa_table::ElementPlanTree9::Hash(name) => {
                AsmNode::Hash(arena.intern_string_index(name))
            }
            super::dfa_table::ElementPlanTree9::Nested(children) => AsmNode::Nested(
                children
                    .iter()
                    .map(|child| resolve(child, arena, env_counter))
                    .collect(),
            ),
            super::dfa_table::ElementPlanTree9::HashNested(name, children) => AsmNode::HashNested(
                arena.intern_string_index(name),
                children
                    .iter()
                    .map(|child| resolve(child, arena, env_counter))
                    .collect(),
            ),
            super::dfa_table::ElementPlanTree9::Envelope(_) => {
                let ordinal = *env_counter;
                *env_counter += 1;
                AsmNode::Envelope(ordinal)
            }
            super::dfa_table::ElementPlanTree9::HashEnvelope(name, _) => {
                let ordinal = *env_counter;
                *env_counter += 1;
                AsmNode::HashEnvelope(arena.intern_string_index(name), ordinal)
            }
            super::dfa_table::ElementPlanTree9::Choice(arms) => AsmNode::Choice(
                arms.iter()
                    .map(|arm| AsmChoiceArm {
                        plan: Box::new(resolve(&arm.plan, arena, env_counter)),
                        leaf_count: arm.leaf_count,
                    })
                    .collect(),
            ),
            super::dfa_table::ElementPlanTree9::HashChoice(name, arms) => AsmNode::HashChoice(
                arena.intern_string_index(name),
                arms.iter()
                    .map(|arm| AsmChoiceArm {
                        plan: Box::new(resolve(&arm.plan, arena, env_counter)),
                        leaf_count: arm.leaf_count,
                    })
                    .collect(),
            ),
        }
    }
    let mut env_counter = 0usize;
    plans
        .iter()
        .map(|p| resolve(p, arena, &mut env_counter))
        .collect()
}

/// Count the ENVELOPE elements of a full plan tree (the dynamic
/// inner-cut lane's size).
fn plan_tree_envelope_count(plans: &[super::dfa_table::ElementPlanTree]) -> usize {
    fn count(plan: &super::dfa_table::ElementPlanTree) -> usize {
        match plan {
            super::dfa_table::ElementPlanTree::Envelope(_)
            | super::dfa_table::ElementPlanTree::HashEnvelope(_, _) => 1,
            super::dfa_table::ElementPlanTree::Nested(children)
            | super::dfa_table::ElementPlanTree::HashNested(_, children) => {
                children.iter().map(count).sum()
            }
            _ => 0,
        }
    }
    plans.iter().map(count).sum()
}

/// The FULL tree's LEAF count (the tranche-7 path; an envelope
/// occupies no slot — its boundary lives in the inner lane).
pub(super) fn plan_tree_leaf_count(plan: &super::dfa_table::ElementPlanTree) -> usize {
    match plan {
        super::dfa_table::ElementPlanTree::Bare
        | super::dfa_table::ElementPlanTree::RefBare
        | super::dfa_table::ElementPlanTree::Hash(_) => 1,
        super::dfa_table::ElementPlanTree::Nested(children)
        | super::dfa_table::ElementPlanTree::HashNested(_, children) => {
            children.iter().map(plan_tree_leaf_count).sum()
        }
        super::dfa_table::ElementPlanTree::Envelope(_)
        | super::dfa_table::ElementPlanTree::HashEnvelope(_, _) => 0,
    }
}

/// The tranche-6 plan tree's LEAF count (nested elements flatten).
fn plan_tree_leaf_count_flat(plan: &super::dfa_table::ElementPlan) -> usize {
    match plan {
        super::dfa_table::ElementPlan::Bare
        | super::dfa_table::ElementPlan::RefBare
        | super::dfa_table::ElementPlan::Hash(_) => 1,
        super::dfa_table::ElementPlan::Nested(children)
        | super::dfa_table::ElementPlan::HashNested(_, children) => {
            children.iter().map(plan_tree_leaf_count_flat).sum()
        }
    }
}

/// Resolve the flat per-leaf descriptors into the executor-side plan
/// (the fallback path).
fn resolve_asm_plan(
    names: &[super::dfa_table::ElementDesc],
    arena: &mut crate::portable::arena::AstArena,
) -> Vec<AsmNode> {
    names
        .iter()
        .map(|desc| match desc {
            super::dfa_table::ElementDesc::Hash(name) => {
                AsmNode::Hash(arena.intern_string_index(name))
            }
            _ => AsmNode::Bare,
        })
        .collect()
}

/// Resolve the compiler's FULL plan tree into the executor-side plan,
/// interning hash names once (the tranche-7 path; envelopes take
/// their ordinal in the dynamic inner-cut lane).
fn resolve_plan_tree(
    plans: &[super::dfa_table::ElementPlanTree],
    arena: &mut crate::portable::arena::AstArena,
) -> Vec<AsmNode> {
    fn resolve(
        plan: &super::dfa_table::ElementPlanTree,
        arena: &mut crate::portable::arena::AstArena,
        env_counter: &mut usize,
    ) -> AsmNode {
        match plan {
            super::dfa_table::ElementPlanTree::Bare
            | super::dfa_table::ElementPlanTree::RefBare => AsmNode::Bare,
            super::dfa_table::ElementPlanTree::Hash(name) => {
                AsmNode::Hash(arena.intern_string_index(name))
            }
            super::dfa_table::ElementPlanTree::Nested(children) => AsmNode::Nested(
                children
                    .iter()
                    .map(|child| resolve(child, arena, env_counter))
                    .collect(),
            ),
            super::dfa_table::ElementPlanTree::HashNested(name, children) => AsmNode::HashNested(
                arena.intern_string_index(name),
                children
                    .iter()
                    .map(|child| resolve(child, arena, env_counter))
                    .collect(),
            ),
            // The envelope's inner plan carries no assembly state:
            // the envelope's values are spans from the inner-cut lane.
            super::dfa_table::ElementPlanTree::Envelope(_) => {
                let ordinal = *env_counter;
                *env_counter += 1;
                AsmNode::Envelope(ordinal)
            }
            super::dfa_table::ElementPlanTree::HashEnvelope(name, _) => {
                let ordinal = *env_counter;
                *env_counter += 1;
                AsmNode::HashEnvelope(arena.intern_string_index(name), ordinal)
            }
        }
    }
    let mut env_counter = 0usize;
    plans
        .iter()
        .map(|p| resolve(p, arena, &mut env_counter))
        .collect()
}

/// Resolve the tranche-6 plan tree (no envelopes) into the
/// executor-side plan.
fn resolve_plan_tree_flat(
    plans: &[super::dfa_table::ElementPlan],
    arena: &mut crate::portable::arena::AstArena,
) -> Vec<AsmNode> {
    fn resolve(
        plan: &super::dfa_table::ElementPlan,
        arena: &mut crate::portable::arena::AstArena,
    ) -> AsmNode {
        match plan {
            super::dfa_table::ElementPlan::Bare | super::dfa_table::ElementPlan::RefBare => {
                AsmNode::Bare
            }
            super::dfa_table::ElementPlan::Hash(name) => {
                AsmNode::Hash(arena.intern_string_index(name))
            }
            super::dfa_table::ElementPlan::Nested(children) => {
                AsmNode::Nested(children.iter().map(|child| resolve(child, arena)).collect())
            }
            super::dfa_table::ElementPlan::HashNested(name, children) => AsmNode::HashNested(
                arena.intern_string_index(name),
                children.iter().map(|child| resolve(child, arena)).collect(),
            ),
        }
    }
    plans.iter().map(|p| resolve(p, arena)).collect()
}

/// What a backtrack frame represents when failure unwinds to it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    /// Ordered-choice point: jump to the alternative address
    Choice,
    /// Subroutine return address: skip during unwinding
    Return,
    /// Lookahead predicate boundary: skip during unwinding
    Predicate,
    /// Region marker (capture start / scope): skip during unwinding,
    /// truncating the marked region's side effects
    Mark,
    /// Lazy-sequence epoch marker (parsanol-ruby#641): skip during
    /// unwinding, truncating the lazy-frame stack.
    Epoch,
}

#[derive(Debug, Clone)]
struct BacktrackFrame {
    /// Return instruction pointer (choice alternative or return address)
    return_ip: usize,
    /// Position to restore
    position: usize,
    /// Capture stack height to restore
    capture_height: usize,
    /// Value stack height to restore
    value_height: usize,
    /// Repetition register height to restore
    reg_height: usize,
    /// Recorded capture height to restore
    caps_height: usize,
    /// Lazy repetition frame height to restore (parsanol-ruby#641)
    lazy_height: usize,
    /// What this frame is
    kind: FrameKind,
    /// For Return frames: the memo key's rule pc, recorded on return
    /// (success) or on unwinding past the frame (failure).
    memo_rule: Option<usize>,
    /// rs#1010: the rule body pc this Call entered, for rule-path
    /// diagnostics. Set on every Call frame (memoized or not).
    rule_pc: Option<usize>,
    /// Session mode only (rs#1155): the exclusive upper bound of input
    /// positions this rule call's derivation has read so far. Reads
    /// update the innermost active Return frame's value; a completed
    /// call stores it in its memo entry (`MemoEntry::read_hi`).
    read_hi: u32,
}

/// One in-flight lazy repetition (parsanol-ruby#641): the iteration
/// values accumulated so far, the end position of the last iteration,
/// the max bound, and the zero-width block flag.
#[derive(Debug, Clone)]
struct LazyFrame {
    /// Values produced by the successful body iterations
    values: Vec<AstNode>,
    /// Position after the last successful iteration
    end: usize,
    /// Maximum iterations (None = unlimited)
    max: Option<usize>,
    /// Minimum iterations (zero-width failure guard)
    min: usize,
    /// A zero-width iteration occurred: no further expansion
    blocked: bool,
}

/// A `Regex` instruction's once-per-parse resolution: validity plus the
/// decoded single-class fast path when the pattern is one.
#[derive(Clone)]
struct ResolvedRegex {
    class: Option<std::sync::Arc<crate::portable::char_class::CharRanges>>,
}

/// The bytecode virtual machine
/// Decode a UTF-8 codepoint from its known-length byte slice.
#[inline]
fn decode_utf8_codepoint(bytes: &[u8]) -> u32 {
    let b0 = bytes[0];
    if b0 < 0x80 {
        b0 as u32
    } else if b0 < 0xE0 {
        ((u32::from(b0) & 0x1F) << 6) | (u32::from(bytes[1]) & 0x3F)
    } else if b0 < 0xF0 {
        ((u32::from(b0) & 0x0F) << 12)
            | ((u32::from(bytes[1]) & 0x3F) << 6)
            | (u32::from(bytes[2]) & 0x3F)
    } else {
        ((u32::from(b0) & 0x07) << 18)
            | ((u32::from(bytes[1]) & 0x3F) << 12)
            | ((u32::from(bytes[2]) & 0x3F) << 6)
            | (u32::from(bytes[3]) & 0x3F)
    }
}

/// The bytecode virtual machine
pub struct BytecodeVM<'a> {
    /// The program to execute
    program: &'a Program,

    /// The input bytes
    input: &'a [u8],

    /// The input as a string (for UTF-8 validation)
    input_str: &'a str,

    /// Current position in the input (byte index)
    position: usize,

    /// Instruction pointer
    ip: usize,

    /// Backtrack stack
    backtrack_stack: Vec<BacktrackFrame>,

    /// Capture stack
    capture_stack: Vec<CaptureFrame>,

    /// AST arena for result allocation
    arena: &'a mut AstArena,

    /// Configuration
    config: VMConfig,

    /// Start time (for timeout)
    start_time: VmClock,

    /// Furthest failure position (for error reporting)
    furthest_failure: usize,

    /// Error tracker for detailed error messages
    error_tracker: ErrorTracker,

    /// Per-parse resolution of `Regex` instructions: the TLS caches
    /// (compile + HIR class decode) hash the pattern STRING per lookup,
    /// which on class-dense grammars ran per character. Resolved once
    /// per distinct regex_idx per parse instead.
    regex_state: Vec<Option<ResolvedRegex>>,

    /// Deferred failure events: (position, ip) pairs recorded on the hot
    /// path WITHOUT materializing their `Expected` labels — the label
    /// construction (format!/char-set scans) only ever matters for the
    /// furthest failure, so it happens once at parse end (see
    /// `materialize_deferred_failures`). Kept here, not on ErrorTracker,
    /// so the tracker's public surface is unchanged.
    deferred_failures: Vec<(usize, usize)>,

    /// The deferred buffer's own furthest position (independent of
    /// `furthest_failure`, which the contextless `track_failure()` also
    /// advances).
    deferred_failure_furthest: usize,

    /// rs#1010 rule-path tracking (opt-in via [`Self::set_rule_names`]):
    /// rule names by rule-body pc, the root rule name, and the deepest
    /// failure's captured rule path. Empty/off on ordinary parses.
    pc_rule_names: std::collections::HashMap<usize, String>,
    root_rule_name: Option<String>,
    deepest_rule_path: Vec<String>,
    has_rule_names: bool,

    /// Capture state for generational scopes
    capture_state: CaptureState,

    /// Tree-walker value model: produced values (one per completed atom)
    value_stack: Vec<AstNode>,

    /// Repetition registers: iteration counts anchoring BuildRep
    rep_registers: Vec<RepRegister>,

    /// Lazy repetition frames (parsanol-ruby#641)
    lazy_frames: Vec<LazyFrame>,

    /// Recorded captures: (name table index, start, length)
    recorded_captures: Vec<(u32, u32, u32)>,

    /// Backtrack count (diagnostics/budgeting)
    backtracks: u64,

    /// Rule-call memoization: (rule body pc, position) -> the rule's
    /// successful outcome. PEG parse results are context-free at a
    /// call boundary (Dynamic atoms are gated out of VM programs), so
    /// successes are memoizable.
    memo: MemoMap,

    /// Per-rule adaptive memo gate (rs#1134): consecutive no-hit
    /// lookup count per rule body pc; `MEMO_GATE_OFF` stops the rule's
    /// memo lookups for the rest of the parse.
    memo_gate: Vec<u16>,

    /// Budget for parse_with_vm_capped; None = unlimited.
    backtrack_budget: Option<u64>,

    /// Set when the budget tripped.
    budget_exceeded: bool,

    /// Rule-call memoization is unsound when the program invokes host
    /// callbacks (TODO.perf/5): their outcomes depend on capture state,
    /// which the memo key ignores.
    memo_enabled: bool,

    /// Whether input positions fit the memo key's u32 half (see
    /// [`memo_key`]); false only above 4 GiB inputs, where the memo is
    /// simply disabled.
    memo_pos_fits: bool,

    /// Edit-aware session mode (rs#1155): track each rule call's read
    /// extent (`MemoEntry::read_hi`) and never let the adaptive gate
    /// suppress a memo store (the session reuses the success across
    /// edits). Off for ordinary parses, which pay no extent cost.
    memo_session: bool,

    /// Whether the rs#1134 adaptive gate governs memo LOOKUPS. True for
    /// ordinary parses and for a session's cold parse (empty carried
    /// memo): the gate retires rules that never re-enter at the same
    /// position, matching a fresh parse's cost. False on an edit parse,
    /// where the carried memo makes even the gated rules hit. A session
    /// edit parse still stores every success (session mode never gates
    /// stores), so the carried table stays complete.
    memo_gate_lookups: bool,

    /// Session mode only: indices into `backtrack_stack` of the active
    /// `FrameKind::Return` frames, innermost last. Reads extend the
    /// innermost frame's `read_hi`.
    call_frames: Vec<usize>,

    /// Session mode outcome counters for the parse that just ran
    /// (rs#1155): memo lookups answered, lookups that ran a body, and
    /// successes stored.
    session_hits: u64,
    session_misses: u64,
    session_stores: u64,

    /// Per-opcode execution counts (parsanol-rs#100 item 2): None
    /// until `enable_profiling`.
    opcode_counts: Option<Box<[u64]>>,

    /// Rule-call memoization counters (rs#1134): None until
    /// `enable_profiling`.
    memo_stats: Option<Box<MemoStats>>,

    /// Per-rule memo counters (rs#1134 profiling): None until
    /// `enable_profiling`.
    memo_per_rule: Option<Box<[RuleMemoStat]>>,

    /// Interned pool indexes for the shape tags and the program's
    /// BuildHash names — per-program constants whose re-intern probe
    /// showed in the hot profile on every node build. Lazily filled;
    /// `None` = not yet interned this parse.
    tag_seq: Option<u32>,
    tag_rep: Option<u32>,
    tag_maybe: Option<u32>,
    name_pool: Vec<Option<u32>>,
}

fn vm_success_traced() -> bool {
    static TRACED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACED.get_or_init(|| std::env::var("PARSANOL_VM_SUCCESS_TRACE").is_ok())
}

fn vm_choice_traced() -> bool {
    static TRACED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACED.get_or_init(|| std::env::var("PARSANOL_VM_CHOICE_TRACE").is_ok())
}

impl<'a> BytecodeVM<'a> {
    /// Create a new VM instance
    #[inline]
    pub fn new(
        program: &'a Program,
        input: &'a str,
        arena: &'a mut AstArena,
        config: VMConfig,
    ) -> Self {
        if !crate::portable::dynamic::in_dynamic_dispatch() {
            crate::portable::dynamic::begin_parse(input);
        }
        Self {
            program,
            input: input.as_bytes(),
            input_str: input,
            position: 0,
            ip: program.entry_point(),
            backtrack_stack: Vec::with_capacity(256),
            capture_stack: Vec::with_capacity(64),
            arena,
            config,
            start_time: VmClock::now(),
            furthest_failure: 0,
            error_tracker: ErrorTracker::new(),
            deferred_failures: Vec::new(),
            deferred_failure_furthest: 0,
            pc_rule_names: std::collections::HashMap::new(),
            root_rule_name: None,
            deepest_rule_path: Vec::new(),
            has_rule_names: false,
            regex_state: Vec::new(),
            capture_state: CaptureState::new(),
            value_stack: Vec::with_capacity(64),
            rep_registers: Vec::with_capacity(16),
            lazy_frames: Vec::new(),
            recorded_captures: Vec::new(),
            backtracks: 0,
            backtrack_budget: None,
            budget_exceeded: false,
            memo: MemoMap::with_capacity_and_hasher(
                // Pre-size against the store cap: the raw table otherwise
                // grows through repeated rehash cycles on any real corpus
                // (the profiled malloc/madvise churn). With success-only
                // outcomes and the per-rule gate the stored entries land
                // at ~0.1-0.2 per input byte (JSON docs, EXPRESS
                // schemas; the short 21 KB fixture peaks at 0.7), so a
                // quarter of the input is a floor that still holds a
                // dense short parse without a runaway table.
                (input.len() / 4).clamp(64, MEMO_MAX),
                MemoBuild,
            ),
            memo_gate: vec![0u16; program.instruction_count()],
            memo_enabled: !program.has_invoke_dynamic(),
            memo_pos_fits: input.len() <= u32::MAX as usize,
            memo_session: false,
            memo_gate_lookups: true,
            call_frames: Vec::new(),
            session_hits: 0,
            session_misses: 0,
            session_stores: 0,
            opcode_counts: None,
            memo_stats: None,
            memo_per_rule: None,
            tag_seq: None,
            tag_rep: None,
            tag_maybe: None,
            name_pool: vec![None; program.string_count()],
        }
    }

    /// Store a tagged array node. An EMPTY tagged array (`[:tag]`) is a
    /// constant value shared through the arena's canonical cache
    /// (rs#1134/rs#1170): the walker and the VM both store zero-match
    /// repetitions through the same per-tag node. Non-empty arrays store
    /// as usual.
    #[inline]
    fn tagged_array(arena: &mut AstArena, tag: u32, items: &[AstNode]) -> AstNode {
        let (pool_index, length) = arena.store_tagged_array_indexed_canonical(tag, items);
        AstNode::Array { pool_index, length }
    }

    /// Construct a VM that seeds its rule-call memo from `memo` and
    /// runs in edit-aware session mode (rs#1155): every rule call's
    /// read extent is tracked (`MemoEntry::read_hi`) and the adaptive
    /// memo gate never suppresses a store, so the session can carry the
    /// table across edits. The caller takes the updated table back with
    /// [`Self::into_session_memo`] after the run.
    pub(crate) fn new_session(
        program: &'a Program,
        input: &'a str,
        arena: &'a mut AstArena,
        config: VMConfig,
        memo: MemoMap,
    ) -> Self {
        let mut vm = Self::new(program, input, arena, config);
        // A cold session parse (empty carried memo) runs the adaptive
        // gate on lookups exactly like a fresh parse; an edit parse
        // (non-empty memo) keeps every lookup open so the carried
        // entries hit. Session mode never gates stores either way.
        vm.memo_gate_lookups = memo.is_empty();
        vm.memo = memo;
        vm.memo_session = true;
        vm.call_frames.clear();
        vm
    }

    /// Consume the VM and return its rule-call memo table (session mode).
    pub(crate) fn into_session_memo(self) -> MemoMap {
        self.memo
    }

    /// Session-mode counters of the parse that just ran:
    /// `(hits, misses, stores)`.
    pub(crate) fn session_counters(&self) -> (u64, u64, u64) {
        (self.session_hits, self.session_misses, self.session_stores)
    }

    /// Extend the innermost active rule call's read extent to the
    /// exclusive bound `end` (session mode only; no-op otherwise).
    #[inline]
    fn note_read(&mut self, end: usize) {
        if self.memo_session {
            if let Some(&idx) = self.call_frames.last() {
                let end = end.min(u32::MAX as usize) as u32;
                if end > self.backtrack_stack[idx].read_hi {
                    self.backtrack_stack[idx].read_hi = end;
                }
            }
        }
    }

    /// Note the current position as read (session mode only).
    #[inline]
    fn note_position(&mut self) {
        if self.memo_session {
            let end = self.position.min(u32::MAX as usize) as u32;
            if let Some(&idx) = self.call_frames.last() {
                if end > self.backtrack_stack[idx].read_hi {
                    self.backtrack_stack[idx].read_hi = end;
                }
            }
        }
    }

    /// Track a pushed `FrameKind::Return` frame as the innermost active
    /// rule call (session mode only).
    #[inline]
    fn note_call_pushed(&mut self) {
        if self.memo_session {
            self.call_frames.push(self.backtrack_stack.len() - 1);
        }
    }

    /// Pop the top backtrack frame, keeping the active-call stack in
    /// sync and propagating a returned call's read extent to its
    /// enclosing call (session mode only).
    #[inline]
    fn pop_frame(&mut self) -> Option<BacktrackFrame> {
        let frame = self.backtrack_stack.pop()?;
        if self.memo_session && frame.kind == FrameKind::Return {
            let expected = self.backtrack_stack.len();
            // Bind the pop before the assertion: `debug_assert_eq!` is
            // compiled out in release, and the pop is real work.
            let popped = self.call_frames.pop();
            debug_assert_eq!(popped, Some(expected));
            if let Some(&idx) = self.call_frames.last() {
                let hi = frame.read_hi;
                if hi > self.backtrack_stack[idx].read_hi {
                    self.backtrack_stack[idx].read_hi = hi;
                }
            }
        }
        Some(frame)
    }

    /// Number of backtracks performed during the run.
    pub fn backtrack_count(&self) -> u64 {
        self.backtracks
    }

    /// Start counting executed instructions per opcode discriminant
    /// (parsanol-rs#100): one counter per opcode value, plus the
    /// rule-call [`MemoStats`] counters (rs#1134). Off by default; a
    /// single counted branch on the dispatch loop.
    pub fn enable_profiling(&mut self) {
        self.opcode_counts = Some(vec![0u64; 256].into_boxed_slice());
        self.memo_stats = Some(Box::new(MemoStats {
            initial_capacity: self.memo.capacity(),
            ..MemoStats::default()
        }));
        self.memo_per_rule = Some(
            vec![RuleMemoStat::default(); self.program.instruction_count()].into_boxed_slice(),
        );
    }

    /// Per-rule memo counters when [`Self::enable_profiling`] was called
    /// (rs#1134): indexed by rule body pc.
    #[doc(hidden)]
    pub fn memo_per_rule(&self) -> Option<&[RuleMemoStat]> {
        self.memo_per_rule.as_deref()
    }

    /// Per-opcode execution counts, indexed by the instruction's
    /// opcode discriminant (see `Instruction::opcode`).
    pub fn opcode_counts(&self) -> Option<&[u64]> {
        self.opcode_counts.as_deref()
    }

    /// Rule-call memoization counters, when [`Self::enable_profiling`]
    /// was called (rs#1134).
    pub fn memo_stats(&self) -> Option<MemoStats> {
        self.memo_stats.as_deref().map(|s| MemoStats {
            final_entries: self.memo.len(),
            gated_rules: self
                .memo_gate
                .iter()
                .filter(|&&g| g == MEMO_GATE_OFF)
                .count(),
            ..*s
        })
    }

    /// Whether any terminal failure was tracked during the run.
    pub fn error_tracker_has_failures(&self) -> bool {
        !self.deferred_failures.is_empty() || self.error_tracker.has_failures()
    }

    /// Deepest terminal failure: the furthest position and its expected
    /// labels (see `parse_with_vm_diag`). Callers that track via the hot
    /// path must call `materialize_deferred_failures` first.
    pub fn failure_diagnostics(&self) -> (usize, Vec<String>) {
        (
            self.error_tracker.furthest_position(),
            self.error_tracker.expected_labels_at_furthest(),
        )
    }

    /// Run the VM and return the result
    pub fn run(&mut self) -> Result<VMResult, ParseError> {
        // Check input size
        if self.input.len() > self.config.max_input_size {
            return Err(ParseError::InputTooLarge {
                input_size: self.input.len(),
                max_size: self.config.max_input_size,
            });
        }

        // Main execution loop
        let mut timeout_tick: u32 = 0;
        loop {
            // Check timeout — periodically, not per iteration: a
            // clock_gettime per instruction dominated the hot loop
            // (28% of the rs#533 profile). A 30 s guard sampled every
            // 4096 instructions still catches pathological inputs at
            // sub-millisecond granularity.
            timeout_tick = timeout_tick.wrapping_add(1);
            if timeout_tick >= 4096 {
                timeout_tick = 0;
                if self.config.timeout_ms > 0 {
                    let elapsed = self.start_time.elapsed_ms();
                    if elapsed > self.config.timeout_ms {
                        return Err(ParseError::TimeoutExceeded {
                            elapsed_ms: elapsed,
                            timeout_ms: self.config.timeout_ms,
                        });
                    }
                }
            }

            // Check recursion depth
            if self.backtrack_stack.len() > self.config.max_recursion_depth {
                return Err(ParseError::RecursionLimitExceeded {
                    depth: self.backtrack_stack.len(),
                    max_depth: self.config.max_recursion_depth,
                });
            }

            // Session mode (rs#1155): the position reached since the
            // last dispatch is a read the innermost active rule call
            // depended on. No-op on ordinary parses.
            self.note_position();

            // Fetch instruction
            // Fetch instruction. `program` is a shared `&'a` reference, so
            // the fetch borrows the program's lifetime, not `&mut self` —
            // the per-dispatch clone this replaces memcpy'd the enum
            // (~24B) on every executed instruction (rs#507's VM perf).
            let instr = match self.program.get_instruction(self.ip) {
                Some(i) => i,
                None => {
                    return Err(ParseError::Internal {
                        message: format!("Invalid instruction pointer: {}", self.ip),
                    })
                }
            };

            if self.config.debug {
                eprintln!(
                    "IP={:04} POS={} STK={} CAP={} {:?}",
                    self.ip,
                    self.position,
                    self.backtrack_stack.len(),
                    self.capture_stack.len(),
                    instr
                );
            }

            // Dispatch instruction
            // The scan instructions dispatch OUT of
            // execute_instruction: calls inside it degrade its hot
            // codegen (the 1.5.6 +12% receipt).
            match instr {
                Instruction::ScanClass { ranges_idx } => {
                    self.exec_scan_class(*ranges_idx)?;
                    // Continue: advance past this instruction, exactly
                    // like execute_instruction's Continue arm.
                    self.ip += 1;
                    continue;
                }
                Instruction::ScanUntil { spec_idx, max } => {
                    self.exec_scan_until(*spec_idx, *max)?;
                    self.ip += 1;
                    continue;
                }
                Instruction::StringSpan { spec_idx } => {
                    // Like DfaRun, a whole-string scan legitimately
                    // fails — route through the backtrack handling.
                    if matches!(self.exec_string_span(*spec_idx)?, ExecutionResult::Continue) {
                        self.ip += 1;
                    } else if !self.backtrack()? {
                        return Err(ParseError::Failed {
                            position: self.furthest_failure,
                        });
                    }
                    continue;
                }
                Instruction::DfaRun { table_idx } => {
                    // Unlike the scans (which always Continue), a DFA
                    // run legitimately fails — route that through the
                    // same backtrack handling as execute_instruction's
                    // Fail arm.
                    if matches!(self.exec_dfa_run(*table_idx)?, ExecutionResult::Continue) {
                        self.ip += 1;
                    } else if !self.backtrack()? {
                        return Err(ParseError::Failed {
                            position: self.furthest_failure,
                        });
                    }
                    continue;
                }
                Instruction::LrRun { table_idx } => {
                    // Like DfaRun, a rule-graph run legitimately
                    // fails — the same backtrack handling.
                    if matches!(self.exec_lr_run(*table_idx)?, ExecutionResult::Continue) {
                        self.ip += 1;
                    } else if !self.backtrack()? {
                        return Err(ParseError::Failed {
                            position: self.furthest_failure,
                        });
                    }
                    continue;
                }
                _ => {}
            }

            match self.execute_instruction(instr)? {
                ExecutionResult::Continue => {
                    self.ip += 1;
                }
                ExecutionResult::Jump(offset) => {
                    self.ip = (self.ip as isize + 1 + offset as isize) as usize;
                }
                ExecutionResult::Success(mut value) => {
                    if vm_success_traced() {
                        eprintln!(
                            "parsanol-vm: Success at ip={} position={} value_stack={}",
                            self.ip,
                            self.position,
                            self.value_stack.len()
                        );
                    }
                    // A plain parse's arena outlives the parse with the
                    // tree it serves: reclaim the dead array slots the
                    // abandoned alternatives and ignored subtrees left,
                    // then trim every pool to its stored length
                    // (rs#1170). Sessions keep their arena across edits.
                    if !self.memo_session {
                        if !self.arena.within_compaction_ratio(COMPACT_RATIO_BUDGET) {
                            let _ = self.arena.compact_arrays(std::slice::from_mut(&mut value));
                        }
                        self.arena.shrink_to_fit();
                    }
                    return Ok(VMResult {
                        value,
                        end_pos: self.position,
                    });
                }
                ExecutionResult::Fail => {
                    if !self.backtrack()? {
                        return Err(ParseError::Failed {
                            position: self.furthest_failure,
                        });
                    }
                }
            }
        }
    }

    /// Push a value for the current atom's match span
    #[inline]
    fn push_span_value(&mut self, start: usize) {
        let len = self.position - start;
        self.value_stack.push(self.arena.input_ref(start, len));
    }

    /// Push one routed SEQUENCE iteration's value: the
    /// `:sequence`-tagged array of the per-element values, each leaf
    /// cut from the element-accept crossings and assembled per the
    /// plan tree (bare span, `{name: span}` hash, the nested
    /// `:sequence` node, or `{name -> :sequence node}` — tranche 6).
    ///
    /// NO merging: the classic BuildSeq never merges multi-element
    /// spans (characterized 2026-11-22 against 8983451 — str_re,
    /// re_str, and the fusion-fused str_str all deliver per-element
    /// spans raw; the earlier "merged" reading was this synthesis's
    /// own output compared against itself). The collapsed wire is
    /// unaffected — the collapse folds contiguous InputRef runs
    /// identically for both shapes.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_assembled_iteration(
        &mut self,
        iter_start: usize,
        cuts: &[usize],
        tag_seq: u32,
        plan: &[AsmNode],
        named_idx: Option<u32>,
        inner_cuts: &[Vec<usize>],
        tag_rep: u32,
    ) {
        let mut cursor = 0usize;
        let mut prev = iter_start;
        let mut vals: Vec<AstNode> = Vec::with_capacity(plan.len());
        for node in plan {
            vals.push(self.assemble_node(
                node,
                cuts,
                &mut cursor,
                &mut prev,
                tag_seq,
                inner_cuts,
                tag_rep,
            ));
        }
        let array = Self::tagged_array(self.arena, tag_seq, &vals);
        match named_idx {
            None => self.value_stack.push(array),
            Some(key_idx) => {
                let (hpool, hlen) = self.arena.store_hash_indexed_key(key_idx, array);
                self.value_stack.push(AstNode::Hash {
                    pool_index: hpool,
                    length: hlen,
                });
            }
        }
    }

    /// Assemble one plan node's value from the leaf cuts (tranche 6;
    /// envelope nodes read the dynamic inner-cut lane in tranche 7).
    /// A nested node ALWAYS emits its `:sequence` array — the classic
    /// emits one node per Sequence atom, even a builder-fused
    /// one-element inner. An envelope ALWAYS emits its `:repetition`
    /// array — one value per inner-iteration crossing (the tagged
    /// EMPTY array at zero inner iterations, rs#574's ruby marker).
    #[allow(clippy::too_many_arguments)]
    fn assemble_node(
        &mut self,
        node: &AsmNode,
        cuts: &[usize],
        cursor: &mut usize,
        prev: &mut usize,
        tag_seq: u32,
        inner_cuts: &[Vec<usize>],
        tag_rep: u32,
    ) -> AstNode {
        let leaf_span = |arena: &mut AstArena, cursor: &mut usize, prev: &mut usize| -> AstNode {
            let start = *prev;
            let end = cuts[*cursor];
            *cursor += 1;
            *prev = end;
            assert!(
                end >= start,
                "leaf span underflow: slot={} prev={start} cut={end} cuts={cuts:?}",
                *cursor - 1
            );
            arena.input_ref(start, end - start)
        };
        match node {
            AsmNode::Bare => leaf_span(self.arena, cursor, prev),
            AsmNode::Hash(key) => {
                let span = leaf_span(self.arena, cursor, prev);
                let (pool_idx, length) = self.arena.store_hash_indexed_key(*key, span);
                AstNode::Hash {
                    pool_index: pool_idx,
                    length,
                }
            }
            AsmNode::Nested(children) => {
                let mut vals: Vec<AstNode> = Vec::with_capacity(children.len());
                for child in children {
                    vals.push(
                        self.assemble_node(child, cuts, cursor, prev, tag_seq, inner_cuts, tag_rep),
                    );
                }
                Self::tagged_array(self.arena, tag_seq, &vals)
            }
            AsmNode::HashNested(key, children) => {
                let mut vals: Vec<AstNode> = Vec::with_capacity(children.len());
                for child in children {
                    vals.push(
                        self.assemble_node(child, cuts, cursor, prev, tag_seq, inner_cuts, tag_rep),
                    );
                }
                let array = Self::tagged_array(self.arena, tag_seq, &vals);
                let (hpool, hlen) = self.arena.store_hash_indexed_key(*key, array);
                AstNode::Hash {
                    pool_index: hpool,
                    length: hlen,
                }
            }
            // The envelope's slot may carry NO recorded cut (an empty
            // envelope never crosses its boundary state) — the walk's
            // `prev` is the truth: the envelope starts where the
            // previous element ended and, when empty, the next element
            // starts there too. A ZERO-inner-iteration envelope builds
            // the TAGGED EMPTY array (rs#574's ruby marker) — the
            // flatten layers apply the named law off it.
            AsmNode::Envelope(ordinal) => {
                let env_start = *prev;
                let env = &inner_cuts[*ordinal];
                let mut vals: Vec<AstNode> = Vec::with_capacity(env.len());
                let mut inner_prev = env_start;
                for &cut in env {
                    vals.push(self.arena.input_ref(inner_prev, cut - inner_prev));
                    inner_prev = cut;
                }
                if let Some(&last) = env.last() {
                    *prev = last;
                }
                Self::tagged_array(self.arena, tag_rep, &vals)
            }
            AsmNode::HashEnvelope(key, ordinal) => {
                let env_start = *prev;
                let env = &inner_cuts[*ordinal];
                let mut vals: Vec<AstNode> = Vec::with_capacity(env.len());
                let mut inner_prev = env_start;
                for &cut in env {
                    vals.push(self.arena.input_ref(inner_prev, cut - inner_prev));
                    inner_prev = cut;
                }
                if let Some(&last) = env.last() {
                    *prev = last;
                }
                let array = Self::tagged_array(self.arena, tag_rep, &vals);
                let (hpool, hlen) = self.arena.store_hash_indexed_key(*key, array);
                AstNode::Hash {
                    pool_index: hpool,
                    length: hlen,
                }
            }
            // Tranche 9: the per-arm CHOICE — pick the first arm whose
            // slot RANGE carries a cut STRICTLY AFTER `prev`. Only the
            // fired arm writes its own range this iteration (the
            // ranges are disjoint; `cuts` is shared across iterations,
            // so stale earlier-iteration values sit at or before
            // `prev` and must not win the pick). The whole-range scan
            // (not a last-slot read) is required when an arm's paths
            // end at DIFFERENT slots — the escape arm's simple branch
            // ends two slots before its u-hexquad branch. Then
            // assemble the arm's plan recursively — it consumes
            // exactly its leaf_count slots.
            AsmNode::Choice(arms) => {
                self.assemble_choice(arms, cuts, cursor, prev, tag_seq, inner_cuts, tag_rep)
            }
            AsmNode::HashChoice(name_idx, arms) => {
                let value =
                    self.assemble_choice(arms, cuts, cursor, prev, tag_seq, inner_cuts, tag_rep);
                // The classic BuildHash shape: {name: the matched arm's value}.
                let (pool_index, length) = self.arena.store_hash_indexed_key(*name_idx, value);
                AstNode::Hash { pool_index, length }
            }
        }
    }

    /// The choice's shared pick: the arm whose LAST leaf slot
    /// carries a cut (the whole-range scan), assembled against the
    /// parent's full slot-range contract.
    #[allow(clippy::too_many_arguments)]
    fn assemble_choice(
        &mut self,
        arms: &[AsmChoiceArm],
        cuts: &[usize],
        cursor: &mut usize,
        prev: &mut usize,
        tag_seq: u32,
        inner_cuts: &[Vec<usize>],
        tag_rep: u32,
    ) -> AstNode {
        let mut offset = *cursor;
        let mut matched: Option<&AsmChoiceArm> = None;
        for arm in arms {
            let range = offset..offset + arm.leaf_count as usize;
            if cuts
                .get(range.clone())
                .is_some_and(|slice| slice.iter().any(|&c| c > *prev))
            {
                matched = Some(arm);
                break;
            }
            offset += arm.leaf_count as usize;
        }
        let Some(arm) = matched else {
            // No arm's last slot carries a cut: the walk never
            // matched any arm here. The gate's non-nullable
            // arms make this unreachable in practice; the safe
            // fallback is the empty span at prev (never read
            // unset cuts — that would underflow the span).
            let start = *prev;
            let total: usize = arms.iter().map(|a| a.leaf_count as usize).sum();
            *cursor += total;
            return self.arena.input_ref(start, 0);
        };
        // The parent's slot contract: the choice consumed its
        // FULL slot range (the per-arm union), not just the
        // matched arm's leaves — the following elements' slots
        // were numbered past every arm's range.
        let total: usize = arms.iter().map(|a| a.leaf_count as usize).sum();
        let start_slots = *cursor;
        *cursor = offset;
        let value = self.assemble_node(&arm.plan, cuts, cursor, prev, tag_seq, inner_cuts, tag_rep);
        *cursor = start_slots + total;
        value
    }

    /// Push one routed-loop iteration's value: the bare span, the
    /// `:sequence`-tagged array wrapping the merged iteration span
    /// (a Sequence body's one-BuildSeq-per-iteration fold shape), and
    /// optionally Named-wrapped as `{name: inner}` (a Named body's
    /// BuildHash shape).
    #[inline]
    fn push_iteration_value(
        &mut self,
        iter_start: usize,
        boundary: usize,
        seq_wrapped: bool,
        named_idx: Option<u32>,
    ) {
        let len = boundary - iter_start;
        let span = self.arena.input_ref(iter_start, len);
        let inner = if seq_wrapped {
            let tag = match self.tag_seq {
                Some(idx) => idx,
                None => {
                    let idx = self.arena.intern_string_index(":sequence");
                    self.tag_seq = Some(idx);
                    idx
                }
            };
            Self::tagged_array(self.arena, tag, &[span])
        } else {
            span
        };
        match named_idx {
            None => self.value_stack.push(inner),
            Some(key) => {
                let (pool_idx, length) = self.arena.store_hash_indexed_key(key, inner);
                self.value_stack.push(AstNode::Hash {
                    pool_index: pool_idx,
                    length,
                });
            }
        }
    }

    /// Restore all stacks to a frame's recorded heights
    #[inline]
    fn truncate_to(&mut self, frame: &BacktrackFrame) {
        self.capture_stack.truncate(frame.capture_height);
        self.value_stack.truncate(frame.value_height);
        self.rep_registers.truncate(frame.reg_height);
        self.recorded_captures.truncate(frame.caps_height);
        self.lazy_frames.truncate(frame.lazy_height);
    }

    /// Capture a snapshot frame of the current state
    #[inline]
    fn frame_snapshot(&self, return_ip: usize, kind: FrameKind) -> BacktrackFrame {
        BacktrackFrame {
            return_ip,
            position: self.position,
            capture_height: self.capture_stack.len(),
            value_height: self.value_stack.len(),
            reg_height: self.rep_registers.len(),
            caps_height: self.recorded_captures.len(),
            lazy_height: self.lazy_frames.len(),
            kind,
            memo_rule: None,
            rule_pc: None,
            read_hi: self.position as u32,
        }
    }

    fn return_frame(&self, return_ip: usize, memo_rule: usize) -> BacktrackFrame {
        BacktrackFrame {
            return_ip,
            position: self.position,
            capture_height: self.capture_stack.len(),
            value_height: self.value_stack.len(),
            reg_height: self.rep_registers.len(),
            caps_height: self.recorded_captures.len(),
            lazy_height: self.lazy_frames.len(),
            kind: FrameKind::Return,
            memo_rule: Some(memo_rule),
            rule_pc: Some(memo_rule),
            read_hi: self.position as u32,
        }
    }

    /// Install the rule-name table for VM diagnostics (rs#1010):
    /// `table[atom_id] = rule name` for rule body root atoms. Maps each
    /// named atom's rule pc (via the program's rule addresses) so a
    /// failure can report the active rule path.
    pub fn set_rule_names(&mut self, table: std::sync::Arc<Vec<Option<String>>>) {
        self.pc_rule_names.clear();
        self.root_rule_name = None;
        let entry = self.program.entry_point();
        for (atom, name) in table.iter().enumerate() {
            let Some(name) = name else { continue };
            if let Some(pc) = self.program.get_rule_address(atom) {
                if pc == entry && self.root_rule_name.is_none() {
                    self.root_rule_name = Some(name.clone());
                }
                self.pc_rule_names.insert(pc, name.clone());
            }
        }
        self.has_rule_names = true;
        self.deepest_rule_path.clear();
        self.capture_rule_path();
    }

    /// The rule path active at the deepest failure (outermost-first);
    /// empty unless [`Self::set_rule_names`] was called.
    pub fn failure_rule_path(&self) -> Vec<String> {
        self.deepest_rule_path.clone()
    }

    fn capture_rule_path(&mut self) {
        if !self.has_rule_names {
            return;
        }
        let mut path = Vec::new();
        if let Some(root) = &self.root_rule_name {
            path.push(root.clone());
        }
        for frame in &self.backtrack_stack {
            if frame.kind == FrameKind::Return {
                if let Some(pc) = frame.rule_pc {
                    if let Some(name) = self.pc_rule_names.get(&pc) {
                        path.push(name.clone());
                    }
                }
            }
        }
        self.deepest_rule_path = path;
    }

    /// Record a memo outcome unless the entry pool is saturated.
    /// Callers only reach this with `memo_rule` set, which happens
    /// only for eligible rules (all rules in dynamic-free programs,
    /// dynamic-free subtrees otherwise). Returns whether the entry was
    /// inserted.
    #[inline]
    fn memo_store(&mut self, rule_pc: usize, pos: usize, entry: MemoEntry) -> bool {
        if self.memo.len() < MEMO_MAX {
            self.memo.insert(memo_key(rule_pc, pos), entry);
            true
        } else {
            false
        }
    }

    /// Count a memo store result into the profiling counters (rs#1134).
    #[inline]
    fn note_memo_store(&mut self, rule_pc: usize, inserted: bool) {
        if let Some(s) = self.memo_stats.as_deref_mut() {
            if inserted {
                s.stores_success += 1;
                s.max_entries = s.max_entries.max(self.memo.len());
            } else {
                s.stores_skipped += 1;
            }
        }
        if inserted {
            if let Some(per) = self.memo_per_rule.as_deref_mut() {
                if let Some(r) = per.get_mut(rule_pc) {
                    r.stores += 1;
                }
            }
        }
    }

    /// The DFA run (rs#574 slice B). Two modes:
    ///
    /// - **The plain recognizer** (no iteration-accept states in the
    ///   table): walk bytes, track the last accept position, succeed at
    ///   the longest accept (exact for the provable family), fail when
    ///   none.
    /// - **The envelope mode** (the routed repetition's loop table):
    ///   each iteration-accept crossing pushes the iteration's span;
    ///   on stuck the walk rewinds to the last boundary (a partial
    ///   iteration never counts — the PEG's no-partial rule), the
    ///   crossing count checks against `min`, and the pushed spans
    ///   build the same tagged envelope BuildRep constructs — the
    ///   tree is identical to the per-iteration Choice loop's.
    #[inline(never)]
    fn exec_dfa_run(&mut self, table_idx: u32) -> Result<ExecutionResult, ParseError> {
        let table = self
            .program
            .get_dfa_table(table_idx)
            .ok_or_else(|| ParseError::Internal {
                message: format!("Invalid DFA table index: {table_idx}"),
            })?;
        let iteration_accepts = self.program.get_dfa_iteration_accepts(table_idx);
        let seq_wrapped = self.program.get_dfa_loop_sequence_wrapped(table_idx);
        let named_idx: Option<u32> = self
            .program
            .get_dfa_loop_named_key(table_idx)
            .map(|name| self.arena.intern_string_index(name));
        let elements_plan = self.program.get_dfa_loop_elements(table_idx);
        // Tranche 9: the per-arm CHOICE trees supersede everything.
        let plan_trees9: Option<&[super::dfa_table::ElementPlanTree9]> =
            self.program.get_dfa_loop_plan_trees9(table_idx);
        // Tranche 7: the FULL plan tree (envelopes) supersedes the
        // tranche-6 tree, which supersedes the flat names.
        let plan_trees: Option<&[super::dfa_table::ElementPlanTree]> =
            self.program.get_dfa_loop_plan_trees(table_idx);
        let plan_tree: Option<&[super::dfa_table::ElementPlan]> =
            self.program.get_dfa_loop_element_plans(table_idx);
        let asm_plan: Vec<AsmNode> = match plan_trees9 {
            Some(trees) => resolve_plan_tree9(trees, self.arena),
            None => match (plan_trees, plan_tree) {
                (Some(tree), _) => resolve_plan_tree(tree, self.arena),
                (None, Some(tree)) => resolve_plan_tree_flat(tree, self.arena),
                (None, None) => elements_plan
                    .map(|plan| resolve_asm_plan(&plan.names, self.arena))
                    .unwrap_or_default(),
            },
        };
        let leaf_count = match plan_trees9 {
            Some(trees) => trees.iter().map(|t| t.leaf_count() as usize).sum(),
            None => match (plan_trees, plan_tree) {
                (Some(tree), _) => tree.iter().map(plan_tree_leaf_count).sum(),
                (None, Some(tree)) => tree.iter().map(plan_tree_leaf_count_flat).sum(),
                (None, None) => elements_plan
                    .map(|plan| plan_leaf_count(&plan.names))
                    .unwrap_or(0),
            },
        };

        let element_accepts: &[Option<u8>] = elements_plan
            .map(|plan| plan.accepts_per_state.as_slice())
            .unwrap_or(&[]);
        // Tranche 7: the inner-boundary lane (envelope elements'
        // per-inner-iteration cuts, reset per outer iteration).
        let inner_accepts: &[Option<u8>] = self
            .program
            .get_dfa_loop_inner_accepts(table_idx)
            .unwrap_or(&[]);
        let env_count = match plan_trees9 {
            Some(trees) => plan_tree9_envelope_count(trees),
            None => plan_trees
                .map(|tree| plan_tree_envelope_count(tree))
                .unwrap_or(0),
        };
        let mut inner_cuts: Vec<Vec<usize>> = vec![Vec::new(); env_count];
        let mut cuts: Vec<usize> = vec![0; leaf_count];
        // A body of ONLY envelope elements still builds a `:sequence`
        // array per iteration — gate the tag on the plan's presence,
        // not the leaf count.
        let tag_seq_idx: Option<u32> = if env_count > 0 || leaf_count > 0 {
            Some(match self.tag_seq {
                Some(idx) => idx,
                None => {
                    let idx = self.arena.intern_string_index(":sequence");
                    self.tag_seq = Some(idx);
                    idx
                }
            })
        } else {
            None
        };
        let tag_rep_idx: u32 = if env_count > 0 {
            match self.tag_rep {
                Some(idx) => idx,
                None => {
                    let idx = self.arena.intern_string_index(":repetition");
                    self.tag_rep = Some(idx);
                    idx
                }
            }
        } else {
            0
        };
        // The routed loop's min rides the registry next to the
        // iteration-accept states; rule tables carry none.
        let min = self.program.get_dfa_loop_min(table_idx).unwrap_or(0);
        let input = self.input;
        let start = self.position;
        let envelope_mode = iteration_accepts.is_some_and(|a| a.iter().any(|&b| b));
        let mut state = table.start;
        let mut last_accept: Option<usize> = if table.is_accept(state) {
            Some(start)
        } else {
            None
        };
        // A zero-width FIRST element's boundary lives in the START
        // state's markers — no byte crossing records it, so record the
        // start subset's cuts here (tranche 7's zero-width fix).
        if envelope_mode {
            if let Some(&Some(i)) = element_accepts.get(state as usize) {
                cuts[i as usize] = start;
            }
            if let Some(&Some(e)) = inner_accepts.get(state as usize) {
                inner_cuts[e as usize].push(start);
            }
        }
        // The envelope mode's bookkeeping.
        let entry_len = self.value_stack.len();
        let mut iterations = 0usize;
        let mut boundary = start;
        let mut iteration_start = start;
        while self.position < input.len() {
            match table.step(state, input[self.position]) {
                Some(next) => {
                    state = next;
                    self.position += 1;
                    if table.is_accept(state) {
                        last_accept = Some(self.position);
                    }
                    // Tranche 4: an element accept records the cut;
                    // a chain state carries at most one leaf accept.
                    if let Some(&Some(i)) = element_accepts.get(state as usize) {
                        cuts[i as usize] = self.position;
                    }
                    // Tranche 7: an inner-boundary crossing appends to
                    // its envelope element's cut list.
                    if let Some(&Some(e)) = inner_accepts.get(state as usize) {
                        if let Some(list) = inner_cuts.get_mut(e as usize) {
                            list.push(self.position);
                        }
                    }
                    if envelope_mode && iteration_accepts.is_some_and(|a| a[state as usize]) {
                        iterations += 1;
                        boundary = self.position;
                        let iter_start = iteration_start;
                        iteration_start = self.position;
                        let choice_root = self.program.get_dfa_loop_choice_root(table_idx);
                        if choice_root && !asm_plan.is_empty() {
                            // Tranche 9: the body root is a per-arm
                            // CHOICE — assemble it DIRECTLY as the
                            // iteration value (the classic choice loop's
                            // per-iteration value is the matched arm's
                            // value; no `:sequence` tag). Optionally
                            // Named-wrapped as `{name: inner}`.
                            let mut cursor = 0usize;
                            let mut prev = iter_start;
                            let value = self.assemble_node(
                                &asm_plan[0],
                                &cuts,
                                &mut cursor,
                                &mut prev,
                                tag_seq_idx.unwrap_or_default(),
                                &inner_cuts,
                                tag_rep_idx,
                            );
                            match named_idx {
                                None => self.value_stack.push(value),
                                Some(key_idx) => {
                                    let (hpool, hlen) =
                                        self.arena.store_hash_indexed_key(key_idx, value);
                                    self.value_stack.push(AstNode::Hash {
                                        pool_index: hpool,
                                        length: hlen,
                                    });
                                }
                            }
                            for list in inner_cuts.iter_mut() {
                                list.clear();
                            }
                        } else if !asm_plan.is_empty() {
                            self.push_assembled_iteration(
                                iter_start,
                                &cuts,
                                tag_seq_idx.unwrap_or_default(),
                                &asm_plan,
                                named_idx,
                                &inner_cuts,
                                tag_rep_idx,
                            );
                            // The inner-cut lane resets per outer
                            // iteration (the next iteration's envelope
                            // starts empty).
                            for list in inner_cuts.iter_mut() {
                                list.clear();
                            }
                        } else {
                            self.push_iteration_value(iter_start, boundary, seq_wrapped, named_idx);
                        }
                    }
                }
                None => break,
            }
        }
        // Session mode: the walk's stop position (the non-matching
        // byte or EOF it probed) is part of this call's read extent —
        // note it BEFORE any rewind to the last accept boundary.
        if self.memo_session {
            self.note_read(self.position.saturating_add(1));
        }
        if envelope_mode {
            // The PEG's no-partial rule: the walk ending mid-body
            // rewinds to the last iteration boundary, dropping the
            // partial iteration's span.
            if self.position != boundary {
                self.value_stack.truncate(entry_len + iterations);
                self.position = boundary;
            }
            if (iterations as u64) < u64::from(min) {
                self.value_stack.truncate(entry_len);
                self.position = start;
                self.track_failure();
                return Ok(ExecutionResult::Fail);
            }
            // BuildRep(maybe = false) with the pushed spans: the same
            // tagged envelope, byte-identical to the Choice loop's. A
            // zero-match run builds the TAGGED EMPTY array (rs#574's
            // ruby marker) — the flatten layers apply the named law.
            let tag = match self.tag_rep {
                Some(idx) => idx,
                None => {
                    let idx = self.arena.intern_string_index(":repetition");
                    self.tag_rep = Some(idx);
                    idx
                }
            };
            let node = Self::tagged_array(self.arena, tag, &self.value_stack[entry_len..]);
            self.value_stack.truncate(entry_len);
            self.value_stack.push(node);
            return Ok(ExecutionResult::Continue);
        }
        match last_accept {
            Some(end) => {
                self.position = end;
                self.push_span_value(start);
                Ok(ExecutionResult::Continue)
            }
            None => {
                self.position = start;
                self.track_failure();
                Ok(ExecutionResult::Fail)
            }
        }
    }

    /// The bulk class-run: exact per-char decode + range check, per-char
    /// span values (tree-identical to the per-char choice loop this
    /// replaces). Dispatched from `run`, never inside
    /// `execute_instruction`: calls there degrade the hot match's
    /// codegen (the 1.5.6 +12% receipt).
    #[inline(never)]
    fn exec_scan_class(&mut self, ranges_idx: u32) -> Result<ExecutionResult, ParseError> {
        let program = self.program;
        let ranges: &[(u32, u32)] =
            program
                .get_char_ranges(ranges_idx)
                .ok_or_else(|| ParseError::Internal {
                    message: format!("Invalid char-range index: {ranges_idx}"),
                })?;
        let input = self.input;
        while self.position < input.len() {
            let b = input[self.position];
            let char_len = utf8_char_len(b);
            if self.position + char_len > input.len() {
                break;
            }
            let cp = decode_utf8_codepoint(&input[self.position..self.position + char_len]);
            let member = ranges.iter().any(|&(lo, hi)| cp >= lo && cp <= hi);
            if !member {
                break;
            }
            let start = self.position;
            self.position += char_len;
            // The span closes at the NEW position: values measure
            // position - start.
            self.push_span_value(start);
            if let Some(reg) = self.rep_registers.last_mut() {
                reg.count += 1;
                reg.last_end = self.position;
                reg.stalled = false;
            }
        }
        // Session mode: the stopping probe (the byte that failed the
        // class test or EOF) is part of the read extent; the decode may
        // have inspected up to 4 bytes of a multibyte char.
        if self.memo_session {
            self.note_read(self.position.saturating_add(4));
        }
        Ok(ExecutionResult::Continue)
    }

    /// The quoted-string idiom's fused run (see exec_scan_class).
    #[inline(never)]
    fn exec_scan_until(&mut self, spec_idx: u32, max: u32) -> Result<ExecutionResult, ParseError> {
        let program = self.program;
        let spec = program
            .get_neg_spec(spec_idx)
            .ok_or_else(|| ParseError::Internal {
                message: format!("Invalid neg-scan spec index: {spec_idx}"),
            })?;
        let delims = &spec.delims;
        let term = &spec.term;
        let input_bytes = self.input;
        let input_str = self.input_str;
        let max_count = max as usize;
        let mut count = 0usize;
        while count < max_count && self.position < input_bytes.len() {
            if self.memo_session {
                // The probes below read the delimiter and term prefixes
                // at `position`; a delimiter that matched is a read too.
                let probe = delims
                    .iter()
                    .map(|d| d.len())
                    .max()
                    .unwrap_or(0)
                    .max(match term {
                        NegTerm::Lit(s) => s.len(),
                        _ => 4,
                    });
                self.note_read(self.position.saturating_add(probe));
            }
            if delims
                .iter()
                .any(|d| input_str[self.position..].starts_with(d.as_str()))
            {
                break;
            }
            let len = match term {
                NegTerm::Lit(s) => {
                    if input_str[self.position..].starts_with(s.as_str()) {
                        s.len()
                    } else {
                        break;
                    }
                }
                NegTerm::Ranges(r) => match r.match_at(input_bytes, self.position) {
                    Some(l) => l,
                    None => break,
                },
                NegTerm::CharPat(p) => {
                    let b = input_bytes[self.position];
                    if p.matches(b) {
                        match p {
                            crate::portable::char_class::CharacterPattern::Any
                            | crate::portable::char_class::CharacterPattern::NonDigit
                            | crate::portable::char_class::CharacterPattern::NonSpace
                            | crate::portable::char_class::CharacterPattern::NonWord => {
                                utf8_char_len(b)
                            }
                            _ => 1,
                        }
                    } else {
                        break;
                    }
                }
            };
            if self.position + len > input_bytes.len() {
                break;
            }
            let t = self.arena.input_ref(self.position, len);
            let tag = match self.tag_seq {
                Some(idx) => idx,
                None => {
                    let idx = self.arena.intern_string_index(":sequence");
                    self.tag_seq = Some(idx);
                    idx
                }
            };
            let node = Self::tagged_array(self.arena, tag, &[AstNode::Nil, t]);
            self.value_stack.push(node);
            self.position += len;
            if let Some(reg) = self.rep_registers.last_mut() {
                reg.count += 1;
                reg.last_end = self.position;
                reg.stalled = false;
            }
            count += 1;
        }
        // Session mode: the stop probe (EOF or the unmatched byte).
        if self.memo_session {
            self.note_read(self.position.saturating_add(1));
        }
        Ok(ExecutionResult::Continue)
    }

    /// The whole-string scan (rs#574 option A): one instruction
    /// consumes `quote interior* quote` and pushes ONE span value
    /// covering it, quotes included. Failure restores the entry
    /// position and reports the deepest offset the scan reached —
    /// the classic choice loop's end state.
    #[inline(never)]
    fn exec_string_span(&mut self, spec_idx: u32) -> Result<ExecutionResult, ParseError> {
        let spec =
            self.program
                .get_string_span_spec(spec_idx)
                .ok_or_else(|| ParseError::Internal {
                    message: format!("Invalid string-span spec index: {spec_idx}"),
                })?;
        let start = self.position;
        match spec.scan(self.input, start) {
            Ok(end) => {
                self.position = end;
                self.push_span_value(start);
                if self.memo_session {
                    self.note_read(end.saturating_add(1));
                }
                Ok(ExecutionResult::Continue)
            }
            Err(break_pos) => {
                let saved = self.position;
                self.position = break_pos;
                self.track_failure_with_context();
                self.position = saved;
                Ok(ExecutionResult::Fail)
            }
        }
    }

    /// The rule-graph lane (rs#574 Phase 2, option B): the LR(1)
    /// table parses the rule's input in ONE step and pushes ONE
    /// value — the rule's tree, converted to the arena's node model.
    /// The shapes mirror the classic exactly (the slice-2
    /// differential pins the LrValue level; this conversion carries
    /// them to the wire).
    #[inline(never)]
    fn exec_lr_run(&mut self, table_idx: u32) -> Result<ExecutionResult, ParseError> {
        let table = self
            .program
            .get_lr_table(table_idx)
            .ok_or_else(|| ParseError::Internal {
                message: format!("Invalid LR-table index: {table_idx}"),
            })?;
        let start = self.position;
        let input = self.input;
        let slice = &input[start..];
        if self.memo_session {
            self.note_read(input.len().saturating_add(1));
        }
        match crate::portable::bytecode::lr_table::lr_run(table, slice) {
            Ok((value, end)) => {
                let node = self.lr_value_to_node(value, start)?;
                self.value_stack.push(node);
                self.position = start + end;
                Ok(ExecutionResult::Continue)
            }
            Err(e) => {
                let saved = self.position;
                self.position = start + e.pos;
                self.track_failure_with_context();
                self.position = saved;
                Ok(ExecutionResult::Fail)
            }
        }
    }

    /// The LrValue → arena-node conversion (the same-trees wire).
    fn lr_value_to_node(
        &mut self,
        value: crate::portable::bytecode::lr_table::LrValue,
        base: usize,
    ) -> Result<AstNode, ParseError> {
        use crate::portable::bytecode::lr_table::LrValue;
        Ok(match value {
            LrValue::Nil => AstNode::Nil,
            LrValue::Span { start, end } => self.arena.input_ref(base + start, end - start),
            LrValue::Seq(children) => {
                let nodes = children
                    .into_iter()
                    .map(|c| self.lr_value_to_node(c, base))
                    .collect::<Result<Vec<_>, _>>()?;
                let tag = match self.tag_seq {
                    Some(idx) => idx,
                    None => {
                        let idx = self.arena.intern_string_index(":sequence");
                        self.tag_seq = Some(idx);
                        idx
                    }
                };
                Self::tagged_array(self.arena, tag, &nodes)
            }
            LrValue::Rep(children) => {
                let nodes = children
                    .into_iter()
                    .map(|c| self.lr_value_to_node(c, base))
                    .collect::<Result<Vec<_>, _>>()?;
                let tag = match self.tag_rep {
                    Some(idx) => idx,
                    None => {
                        let idx = self.arena.intern_string_index(":repetition");
                        self.tag_rep = Some(idx);
                        idx
                    }
                };
                Self::tagged_array(self.arena, tag, &nodes)
            }
            LrValue::Named { name, inner } => {
                let node = self.lr_value_to_node(*inner, base)?;
                let (pool_idx, len) = self.arena.store_hash(&[(&name, node)]);
                AstNode::Hash {
                    pool_index: pool_idx,
                    length: len,
                }
            }
        })
    }

    fn execute_instruction(&mut self, instr: &Instruction) -> Result<ExecutionResult, ParseError> {
        if let Some(counts) = &mut self.opcode_counts {
            counts[instr.opcode() as usize] += 1;
        }
        match instr {
            // ========================================================================
            // Matching Instructions
            // ========================================================================
            Instruction::Any { n } => {
                let n = *n as usize;
                let start = self.position;
                if self.position + n <= self.input.len() {
                    // Advance position by n characters (not bytes)
                    let mut chars = 0usize;
                    let mut pos = self.position;
                    while chars < n && pos < self.input.len() {
                        let char_len = utf8_char_len(self.input[pos]);
                        pos += char_len;
                        chars += 1;
                    }
                    if chars == n {
                        self.position = pos;
                        self.push_span_value(start);
                        Ok(ExecutionResult::Continue)
                    } else {
                        if self.memo_session {
                            self.note_read(self.position.saturating_add(4 * n + 1));
                        }
                        self.track_failure_with_context();
                        Ok(ExecutionResult::Fail)
                    }
                } else {
                    if self.memo_session {
                        self.note_read(self.position.saturating_add(4 * n + 1));
                    }
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }

            Instruction::Char { byte } => {
                if self.position < self.input.len() && self.input[self.position] == *byte {
                    let start = self.position;
                    self.position += 1;
                    self.push_span_value(start);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }

            Instruction::CharSet { set_idx } => {
                let set =
                    self.program
                        .get_char_set(*set_idx)
                        .ok_or_else(|| ParseError::Internal {
                            message: format!("Invalid charset index: {}", set_idx),
                        })?;

                if self.position < self.input.len() && set.contains(self.input[self.position]) {
                    let start = self.position;
                    let char_len = utf8_char_len(self.input[self.position]);
                    self.position += char_len;
                    self.push_span_value(start);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }

            Instruction::String { str_idx, len } => {
                let s = self
                    .program
                    .get_string(*str_idx)
                    .ok_or_else(|| ParseError::Internal {
                        message: format!("Invalid string index: {}", str_idx),
                    })?;

                let s_bytes = s.as_bytes();
                let end = self.position + s_bytes.len();

                if end <= self.input.len()
                    && &self.input[self.position..end] == s_bytes
                    && *len as usize == s_bytes.len()
                {
                    let start = self.position;
                    self.position = end;
                    self.push_span_value(start);
                    Ok(ExecutionResult::Continue)
                } else {
                    if self.memo_session {
                        self.note_read(self.position.saturating_add(s_bytes.len() + 1));
                    }
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }

            Instruction::Regex { regex_idx } => {
                let pattern =
                    self.program
                        .get_regex(*regex_idx)
                        .ok_or_else(|| ParseError::Internal {
                            message: format!("Invalid regex index: {}", regex_idx),
                        })?;

                // Resolve once per distinct regex_idx per parse: the
                // TLS caches hash the pattern string per lookup, which
                // on class-dense grammars ran per character.
                let idx = *regex_idx as usize;
                if idx >= self.regex_state.len() {
                    self.regex_state.resize_with(idx + 1, || None);
                }
                if self.regex_state[idx].is_none() {
                    match regex_cache::get_or_compile(pattern) {
                        None => {
                            return Err(ParseError::Internal {
                                message: format!("Failed to compile regex: {}", pattern),
                            });
                        }
                        Some(_) => {
                            let class = regex_cache::get_or_decode_class(pattern);
                            self.regex_state[idx] = Some(ResolvedRegex { class });
                        }
                    }
                }
                let class = self.regex_state[idx].as_ref().and_then(|r| r.class.clone());

                // The tree-walker rejects regexes at end-of-input (even
                // zero-width-matchable ones) — parity requires the same.
                if self.position >= self.input.len() {
                    self.track_failure_with_context();
                    return Ok(ExecutionResult::Fail);
                }

                // Pure-class fast path (rs#507: the VM-parity of the
                // interpreter's): a pattern whose HIR is a single Unicode
                // class matches by direct membership — the regex engine's
                // lazy-DFA determinization is catastrophic per character,
                // and the keyword spellings lower to per-char class
                // patterns, so this is the VM's dominant corpus cost.
                if let Some(class) = class {
                    if let Some(char_len) = class.match_at(self.input, self.position) {
                        let start = self.position;
                        self.position += char_len;
                        self.push_span_value(start);
                        return Ok(ExecutionResult::Continue);
                    }
                    // Session mode: the membership test decoded the
                    // char at `position` (up to 4 bytes), which failed.
                    if self.memo_session {
                        self.note_read(self.position.saturating_add(4));
                    }
                    self.track_failure();
                    return Ok(ExecutionResult::Fail);
                }

                // Match anchored at the current position: an unanchored
                // search scans to the end of the input on every failed
                // attempt (quadratic under repetition).
                if let Some(end) = regex_cache::match_end_at(pattern, self.input_str, self.position)
                {
                    let start = self.position;
                    self.position = end;
                    self.push_span_value(start);
                    if self.memo_session {
                        // The regex engine does not report how far it
                        // read; the stopping probe at the match end is
                        // the bound the walker's incremental cache also
                        // assumes (rs#1155).
                        self.note_read(end.saturating_add(1));
                    }
                    return Ok(ExecutionResult::Continue);
                }

                if self.memo_session {
                    self.note_read(self.input.len().saturating_add(1));
                }
                self.track_failure();
                Ok(ExecutionResult::Fail)
            }

            // ========================================================================
            // Test Instructions
            // ========================================================================
            Instruction::TestChar { byte, offset } => {
                if self.position < self.input.len() && self.input[self.position] == *byte {
                    let start = self.position;
                    self.position += 1;
                    self.push_span_value(start);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure();
                    Ok(ExecutionResult::Jump(*offset))
                }
            }

            Instruction::TestSet { set_idx, offset } => {
                let set =
                    self.program
                        .get_char_set(*set_idx)
                        .ok_or_else(|| ParseError::Internal {
                            message: format!("Invalid charset index: {}", set_idx),
                        })?;

                if self.position < self.input.len() && set.contains(self.input[self.position]) {
                    let start = self.position;
                    let char_len = utf8_char_len(self.input[self.position]);
                    self.position += char_len;
                    self.push_span_value(start);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure();
                    Ok(ExecutionResult::Jump(*offset))
                }
            }

            Instruction::TestAny { n, offset } => {
                let n = *n as usize;
                let start = self.position;
                if self.position + n <= self.input.len() {
                    // Check for n characters
                    let mut chars = 0usize;
                    let mut pos = self.position;
                    while chars < n && pos < self.input.len() {
                        let char_len = utf8_char_len(self.input[pos]);
                        pos += char_len;
                        chars += 1;
                    }
                    if chars == n {
                        self.position = pos;
                        self.push_span_value(start);
                        return Ok(ExecutionResult::Continue);
                    }
                }
                if self.memo_session {
                    self.note_read(self.position.saturating_add(4 * n + 1));
                }
                self.track_failure();
                Ok(ExecutionResult::Jump(*offset))
            }

            // ========================================================================
            // Control Flow
            // ========================================================================
            Instruction::Jump { offset } => Ok(ExecutionResult::Jump(*offset)),

            Instruction::Call { offset } => {
                let target = (self.ip as i32 + 1 + offset) as usize;
                let pos = self.position;

                // Selective memoization (#100.1/#90.3): rule outcomes
                // are context-free at a call boundary for dynamic-free
                // rules. Programs with host calls memoize only the
                // dynamic-free transitive rule subtrees — the memo
                // key ignores capture state, and replaying a tainted
                // rule would skip host side effects.
                //
                // rs#1134: the per-rule adaptive gate retires a rule
                // after MEMO_GATE_MISSES consecutive no-hit lookups —
                // the rule is not being re-entered at the same
                // position, so the probes and stores are pure cost.
                let memoable = self.memo_pos_fits
                    && (self.memo_enabled || self.program.is_rule_memoizable(target));
                let can_memo = memoable
                    && (!self.memo_gate_lookups || self.memo_gate[target] != MEMO_GATE_OFF);
                if can_memo {
                    if self.memo_per_rule.is_some() {
                        if let Some(r) = self
                            .memo_per_rule
                            .as_deref_mut()
                            .and_then(|v| v.get_mut(target))
                        {
                            r.calls += 1;
                        }
                    }
                    if let Some(entry) = self.memo.get(&memo_key(target, pos)) {
                        let entry_end = entry.end_pos as usize;
                        let entry_hi = entry.read_hi as usize;
                        let entry_value = entry.value.clone();
                        self.memo_gate[target] = 0;
                        if let Some(s) = self.memo_stats.as_deref_mut() {
                            s.lookups += 1;
                            s.hits_success += 1;
                        }
                        if self.memo_per_rule.is_some() {
                            if let Some(r) = self
                                .memo_per_rule
                                .as_deref_mut()
                                .and_then(|v| v.get_mut(target))
                            {
                                r.hits += 1;
                            }
                        }
                        // Session mode: the replayed subtree's read
                        // extent is part of the enclosing call's.
                        if self.memo_session {
                            self.note_read(entry_hi);
                            self.session_hits += 1;
                        }
                        self.position = entry_end;
                        self.value_stack.push(entry_value);
                        Ok(ExecutionResult::Continue)
                    } else {
                        if self.memo_gate_lookups {
                            let miss = self.memo_gate[target].saturating_add(1);
                            self.memo_gate[target] = if miss >= MEMO_GATE_MISSES {
                                MEMO_GATE_OFF
                            } else {
                                miss
                            };
                        }
                        if let Some(s) = self.memo_stats.as_deref_mut() {
                            s.lookups += 1;
                            s.misses += 1;
                        }
                        if self.memo_session {
                            self.session_misses += 1;
                        }
                        self.backtrack_stack
                            .push(self.return_frame(self.ip + 1, target));
                        self.note_call_pushed();
                        Ok(ExecutionResult::Jump(*offset))
                    }
                } else {
                    let mut frame = self.frame_snapshot(self.ip + 1, FrameKind::Return);
                    frame.rule_pc = Some(target);
                    if self.memo_session && memoable {
                        // The adaptive gate closed this rule's lookups for
                        // the parse; the session still stores every
                        // success so the carried table stays complete
                        // for later edits (parsanol-rs#1212).
                        frame.memo_rule = Some(target);
                    }
                    self.backtrack_stack.push(frame);
                    self.note_call_pushed();
                    Ok(ExecutionResult::Jump(*offset))
                }
            }

            Instruction::Return => {
                // Pop return frame
                if let Some(frame) = self.pop_frame() {
                    if frame.kind == FrameKind::Return {
                        if let Some(rule_pc) = frame.memo_rule {
                            if self.memo_session || self.memo_gate[rule_pc] != MEMO_GATE_OFF {
                                let value =
                                    self.value_stack.last().cloned().unwrap_or(AstNode::Nil);
                                let end_pos = self.position as u32;
                                let read_hi = frame.read_hi.max(end_pos);
                                let inserted = self.memo_store(
                                    rule_pc,
                                    frame.position,
                                    MemoEntry {
                                        end_pos,
                                        read_hi,
                                        value,
                                    },
                                );
                                self.note_memo_store(rule_pc, inserted);
                                if inserted && self.memo_session {
                                    self.session_stores += 1;
                                }
                            }
                        }
                        self.ip = frame.return_ip;
                        return Ok(ExecutionResult::Jump(-1)); // -1 because we'll add 1 in the main loop
                    }
                }

                // No frame to return to, success
                let value = self.build_result()?;
                Ok(ExecutionResult::Success(value))
            }

            Instruction::End => {
                let value = if self.value_stack.len() == 1 {
                    self.value_stack.pop().unwrap_or(AstNode::Nil)
                } else {
                    self.build_result()?
                };
                Ok(ExecutionResult::Success(value))
            }

            // ========================================================================
            // Backtracking
            // ========================================================================
            Instruction::Choice { offset } => {
                let alt = (self.ip as i32 + 1 + offset) as usize;
                self.backtrack_stack
                    .push(self.frame_snapshot(alt, FrameKind::Choice));
                Ok(ExecutionResult::Continue)
            }

            Instruction::Commit { offset } => {
                // Pop the choice point
                let _ = self.pop_frame();
                Ok(ExecutionResult::Jump(*offset))
            }

            Instruction::PartialCommit { offset } => {
                // An iteration that consumed nothing would repeat forever:
                // like the tree-walker, count it once (its RepCount ran)
                // and leave the loop, which ends at this instruction.
                if self
                    .backtrack_stack
                    .last()
                    .is_some_and(|frame| frame.position == self.position)
                {
                    let _ = self.pop_frame();
                    return Ok(ExecutionResult::Continue);
                }
                // Update the choice point with current position and the
                // completed iterations' side effects, so a later failure
                // keeps them and only discards the failing iteration.
                if let Some(frame) = self.backtrack_stack.last_mut() {
                    frame.position = self.position;
                    frame.capture_height = self.capture_stack.len();
                    frame.value_height = self.value_stack.len();
                    frame.reg_height = self.rep_registers.len();
                    frame.caps_height = self.recorded_captures.len();
                }
                Ok(ExecutionResult::Jump(*offset))
            }

            Instruction::BackCommit { offset } => {
                // Pop frame, restore position, then jump
                if let Some(frame) = self.pop_frame() {
                    self.position = frame.position;
                    self.truncate_to(&frame);
                }
                Ok(ExecutionResult::Jump(*offset))
            }

            Instruction::Fail => {
                self.track_failure();
                Ok(ExecutionResult::Fail)
            }

            Instruction::FailTwice => {
                self.track_failure();
                // Pop one frame first, discarding its side effects
                if let Some(frame) = self.pop_frame() {
                    self.truncate_to(&frame);
                }
                Ok(ExecutionResult::Fail)
            }

            // ========================================================================
            // Captures
            // ========================================================================
            Instruction::OpenCapture { kind, key_idx } => {
                if self.capture_stack.len() >= MAX_CAPTURE_DEPTH {
                    return Err(ParseError::RecursionLimitExceeded {
                        depth: self.capture_stack.len(),
                        max_depth: MAX_CAPTURE_DEPTH,
                    });
                }

                self.capture_stack
                    .push(CaptureFrame::open(self.position, *kind, *key_idx));
                Ok(ExecutionResult::Continue)
            }

            Instruction::CloseCapture { kind, key_idx } => {
                // Close the most recent matching open capture
                // Search backwards for a matching open capture
                for frame in self.capture_stack.iter_mut().rev() {
                    if !frame.is_closed() && frame.kind == *kind && frame.key_idx == *key_idx {
                        frame.close(self.position);
                        break;
                    }
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::FullCapture { kind, key_idx } => {
                // Full capture in one instruction (for fixed-length patterns)
                // Create an already-closed capture at current position
                let mut frame = CaptureFrame::open(self.position, *kind, *key_idx);
                frame.close(self.position);
                self.capture_stack.push(frame);
                Ok(ExecutionResult::Continue)
            }

            // ========================================================================
            // Predicates
            // ========================================================================
            Instruction::PredChoice { offset } => {
                let alt = (self.ip as i32 + 1 + offset) as usize;
                self.backtrack_stack
                    .push(self.frame_snapshot(alt, FrameKind::Predicate));
                Ok(ExecutionResult::Continue)
            }

            // ========================================================================
            // Advanced
            // ========================================================================
            Instruction::Behind { n } => {
                // Move position backward by n characters
                let n = *n as usize;
                let mut chars = 0usize;
                while chars < n && self.position > 0 {
                    // Find the start of the previous character
                    let mut back = 1usize;
                    while back < 4 && self.position > back {
                        let byte = self.input[self.position - back];
                        if (byte & 0xC0) != 0x80 {
                            break; // Found start of character
                        }
                        back += 1;
                    }
                    self.position -= back;
                    chars += 1;
                }

                if chars == n {
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure();
                    Ok(ExecutionResult::Fail)
                }
            }

            Instruction::DfaRun { .. } => {
                // Unreachable through `run` (the pre-dispatch catches
                // DfaRun before execute_instruction); the belt for any
                // future direct caller.
                Err(ParseError::Internal {
                    message: "DfaRun dispatched inside execute_instruction".to_string(),
                })
            }
            Instruction::WordBoundary { positive } => {
                // parsanol-ruby#642: zero-width word-boundary predicate.
                // The same documented `\w` set and neighbour test as the
                // walker's Atom::WordBoundary; success pushes nil.
                let matched =
                    crate::portable::char_class::parg_word_boundary(self.input_str, self.position);
                if matched == *positive {
                    self.value_stack.push(AstNode::Nil);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }
            Instruction::Lookbehind { look, positive } => {
                // The walker's Atom::Lookbehind parity: Literal compares
                // the fixed byte window; Regex end-anchors the pattern
                // against the preceding text. Success pushes nil.
                let matched = match look {
                    LookSpec::Literal { count, pattern } => {
                        let count = *count as usize;
                        self.position >= count
                            && &self.input[self.position - count..self.position]
                                == pattern.as_bytes()
                    }
                    LookSpec::Regex { source } => {
                        let anchored = format!("(?:{})\\z", source);
                        match regex_cache::get_or_compile(&anchored) {
                            Some(re) => re.is_match(&self.input_str[..self.position]),
                            None => false,
                        }
                    }
                };
                if matched == *positive {
                    self.value_stack.push(AstNode::Nil);
                    Ok(ExecutionResult::Continue)
                } else {
                    self.track_failure_with_context();
                    Ok(ExecutionResult::Fail)
                }
            }
            Instruction::NoOp => Ok(ExecutionResult::Continue),

            Instruction::Throw { label_idx } => {
                let label = self.program.get_label(*label_idx).unwrap_or("unknown");
                Err(ParseError::Internal {
                    message: format!("Parse error: {}", label),
                })
            }

            Instruction::ThrowRec {
                label_idx,
                recovery_offset,
            } => {
                let label = self.program.get_label(*label_idx).unwrap_or("unknown");
                // For now, just fail - recovery would be implemented later
                let _ = label;
                let _ = recovery_offset;
                self.track_failure();
                Ok(ExecutionResult::Fail)
            }

            Instruction::Span { set_idx } => {
                // Scan the member-run via the derived plan (TODO.perf/2):
                // comparison-shaped plans vectorize; the fallback keeps
                // the lead-byte-stepping semantics for sets with
                // non-ASCII members.
                let start = self.position;
                let program = self.program;
                match program.scan_plan(*set_idx) {
                    Some(plan) => self.position = plan.scan_run(self.input, self.position),
                    None => {
                        let set =
                            program
                                .get_char_set(*set_idx)
                                .ok_or_else(|| ParseError::Internal {
                                    message: format!("Invalid charset index: {}", set_idx),
                                })?;
                        while self.position < self.input.len()
                            && set.contains(self.input[self.position])
                        {
                            let char_len = utf8_char_len(self.input[self.position]);
                            self.position += char_len;
                        }
                    }
                }

                // The instruction owns the register, exactly like
                // ScanClass ("no RepCount after the run" in the
                // lowering): a ZERO-length run is not an iteration —
                // nothing is pushed and the register is untouched, so
                // BuildRep sees n = 0 and delivers the ruby empty
                // string (rs#574), never a stalled empty iteration.
                if self.position > start {
                    self.push_span_value(start);
                    if let Some(reg) = self.rep_registers.last_mut() {
                        reg.count += 1;
                        reg.last_end = self.position;
                        reg.stalled = false;
                    }
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::ScanClass { .. } | Instruction::ScanUntil { .. } => {
                unreachable!("scan instructions are dispatched in run")
            }

            Instruction::StringSpan { .. } => {
                unreachable!("StringSpan is dispatched in run")
            }

            Instruction::LrRun { .. } => {
                unreachable!("LrRun is dispatched in run")
            }

            Instruction::Custom { id } => {
                // Call the custom atom at runtime
                let result =
                    crate::portable::custom::parse_custom_atom(*id, self.input_str, self.position);

                match result {
                    Some(custom_result) => {
                        // Custom atom matched, update position
                        let start_pos = self.position;
                        self.position = custom_result.end_pos;

                        // The matched span is the value, mirroring every
                        // other terminal in the tree-walker value model.
                        if let Some(value) = custom_result.value {
                            self.value_stack.push(value);
                        } else {
                            self.push_span_value(start_pos);
                        }

                        Ok(ExecutionResult::Continue)
                    }
                    None => {
                        // Custom atom did not match
                        self.track_failure();
                        Ok(ExecutionResult::Fail)
                    }
                }
            }

            // ========================================================================
            // Capture Scope Instructions
            // ========================================================================
            Instruction::PushScope => {
                // Push a new capture scope
                self.capture_state.try_push_scope()?;
                Ok(ExecutionResult::Continue)
            }

            Instruction::PopScope => {
                // Pop the capture scope (discards inner captures)
                self.capture_state.pop_scope();
                Ok(ExecutionResult::Continue)
            }

            // ========================================================================
            // Dynamic Atom Instructions
            // ========================================================================
            Instruction::InvokeDynamic { callback_id } => {
                // Dynamic atoms use Packrat fallback, under the shared
                // recursion/budget guards (GH-76): divergent dispatch
                // fails loudly instead of hanging or ballooning.
                use crate::portable::arena::AstArena;
                use crate::portable::dynamic::{
                    enter_dynamic, with_dynamic_callback, DynamicContext,
                };
                use crate::portable::grammar::Grammar;
                use crate::portable::parser::PortableParser;

                let start_pos = self.position;
                let _guard = match enter_dynamic() {
                    Some(g) => g,
                    None => {
                        self.track_failure();
                        return Ok(ExecutionResult::Fail);
                    }
                };

                // Create context for callback. Capture subtrees ride
                // inside the capture state so the block reads the
                // parsed TREE (capture parity).
                let ctx = DynamicContext::new(
                    self.input_str,
                    self.position,
                    self.capture_state.clone_visible(),
                );

                // Dispatch cache (parsanol-ruby#80): a deterministic
                // block's fragment is a pure function of (input, pos,
                // captures) — the same policy as the packrat engine. A
                // hit skips the host round-trip and replays the
                // recorded capture writes.
                let temp_grammar: std::sync::Arc<Grammar> =
                    match crate::portable::dynamic::cached_fragment(
                        *callback_id,
                        self.position,
                        &self.capture_state,
                        self.input_str,
                    ) {
                        Some((g, _root, writes)) => {
                            for (name, value) in writes {
                                let cv = match value {
                                    crate::portable::dynamic::WriteValue::Text(t) => {
                                        crate::portable::capture_state::CaptureValue::text(t)
                                    }
                                    crate::portable::dynamic::WriteValue::Opaque(handle) => {
                                        crate::portable::capture_state::CaptureValue::opaque(handle)
                                    }
                                };
                                self.capture_state.store(&name, cv);
                            }
                            g
                        }
                        None => {
                            // Writes the block made to its context
                            // (parsanol-ruby#80) land before the
                            // fragment parses, mirroring the packrat
                            // engine.
                            crate::portable::dynamic::drain_capture_writes_into(
                                &mut self.capture_state,
                            );
                            // Invoke callback: a fragment grammar (self-consistent
                            // atom indices, the shape host bridges produce) wins
                            // over a bare atom, which is appended to a fresh
                            // grammar whose root is the new atom.
                            let resolved = match with_dynamic_callback(*callback_id, |cb| {
                                if let Some((fragment, root)) = cb.resolve_fragment(&ctx) {
                                    let mut fragment = fragment;
                                    fragment.root = root;
                                    return Some(fragment);
                                }
                                cb.resolve(&ctx).map(|atom| {
                                    let mut g = Grammar::new();
                                    let id = g.add_atom(atom);
                                    g.root = id;
                                    g
                                })
                            }) {
                                Some(g) => g,
                                None => {
                                    self.track_failure();
                                    return Ok(ExecutionResult::Fail);
                                }
                            };
                            let writes = crate::portable::dynamic::take_pending_writes();
                            for (name, value) in &writes {
                                let cv = match value {
                                    crate::portable::dynamic::WriteValue::Text(t) => {
                                        crate::portable::capture_state::CaptureValue::text(
                                            t.clone(),
                                        )
                                    }
                                    crate::portable::dynamic::WriteValue::Opaque(handle) => {
                                        crate::portable::capture_state::CaptureValue::opaque(
                                            *handle,
                                        )
                                    }
                                };
                                self.capture_state.store(name, cv);
                            }
                            let root = resolved.root;
                            crate::portable::dynamic::store_dispatch_fragment(
                                *callback_id,
                                self.position,
                                &self.capture_state,
                                self.input_str,
                                resolved.clone(),
                                root,
                                writes,
                            );
                            std::sync::Arc::new(resolved)
                        }
                    };

                // Outcome replay (rs#174): when this exact dispatch
                // was already parsed under this arena, reuse the
                // recorded end position and value instead of re-running
                // a fresh empty-memo fragment parse. Outer backtracking
                // re-invokes dynamics at the same positions
                // exponentially; the re-parse was the whole cost
                // (coradoc table: minutes / 16GB).
                let arena_tag = self.arena.id();
                eprintln!("DYN invoke cb={} pos={}", callback_id, self.position);
                if let Some(outcome) = crate::portable::dynamic::cached_dynamic_outcome(
                    *callback_id,
                    self.position,
                    &self.capture_state,
                    self.input_str,
                    arena_tag,
                ) {
                    if outcome.ok {
                        eprintln!("DYN outcome HIT ok end={}", outcome.end_pos);
                        self.position = outcome.end_pos;
                        self.value_stack.push(outcome.value);
                        return Ok(ExecutionResult::Continue);
                    }
                    self.track_failure();
                    return Ok(ExecutionResult::Fail);
                }

                // Create temporary arena
                let mut temp_arena = AstArena::for_input(self.input_str.len());

                // Use Packrat parser for dynamic atom, seeded with the
                // VM's captures so capture reads inside the fragment
                // observe state set before the dynamic atom (GH-76).
                let mut temp_parser =
                    PortableParser::new(&temp_grammar, self.input_str, &mut temp_arena);
                for name in self.capture_state.names() {
                    if let Some(value) = self.capture_state.get(name) {
                        temp_parser.capture_state_mut().store(name, value);
                    }
                }
                match temp_parser.parse_from_pos(self.position) {
                    Ok(result) => {
                        // Merge captures from temp parser
                        let temp_captures = temp_parser.capture_state();
                        for name in temp_captures.names() {
                            if let Some(value) = temp_captures.get(name) {
                                self.capture_state.store(name, value);
                            }
                        }
                        self.position = result.end_pos;
                        // The subtree was built in the fragment's
                        // temporary arena: adopt pool-backed nodes into
                        // the VM arena before the value joins the stack
                        // (GH-76 cross-arena fix).
                        let value = self.arena.adopt_node(&temp_arena, &result.value);
                        crate::portable::dynamic::store_dynamic_outcome(
                            *callback_id,
                            start_pos,
                            &self.capture_state,
                            self.input_str,
                            crate::portable::dynamic::DynamicOutcome {
                                end_pos: result.end_pos,
                                value: value.clone(),
                                arena_tag,
                                ok: true,
                            },
                        );
                        self.value_stack.push(value);
                        Ok(ExecutionResult::Continue)
                    }
                    Err(error @ ParseError::RecursionLimitExceeded { .. }) => Err(error),
                    Err(_) => {
                        crate::portable::dynamic::store_dynamic_outcome(
                            *callback_id,
                            start_pos,
                            &self.capture_state,
                            self.input_str,
                            crate::portable::dynamic::DynamicOutcome {
                                end_pos: self.position,
                                value: crate::portable::ast::AstNode::Nil,
                                arena_tag,
                                ok: false,
                            },
                        );
                        self.track_failure();
                        Ok(ExecutionResult::Fail)
                    }
                }
            }

            // ========================================================================
            // Tree-walker value model
            // ========================================================================
            Instruction::ToNil => {
                self.value_stack.pop();
                self.value_stack.push(AstNode::Nil);
                Ok(ExecutionResult::Continue)
            }

            Instruction::PushNil => {
                self.value_stack.push(AstNode::Nil);
                Ok(ExecutionResult::Continue)
            }

            Instruction::ByteDispatch { table_idx } => {
                let table = self.program.get_dispatch_table(*table_idx).ok_or_else(|| {
                    ParseError::Internal {
                        message: format!("Invalid dispatch table index: {table_idx}"),
                    }
                })?;
                if self.memo_session {
                    self.note_read(self.position.saturating_add(1));
                }
                if self.position >= self.input.len() {
                    self.track_failure_with_context();
                    return Ok(ExecutionResult::Fail);
                }
                let offset = table[self.input[self.position] as usize];
                if offset < 0 {
                    self.track_failure_with_context();
                    return Ok(ExecutionResult::Fail);
                }
                Ok(ExecutionResult::Jump(offset))
            }

            Instruction::BuildSeq { n } => {
                let n = *n as usize;
                if self.value_stack.len() < n {
                    return Err(ParseError::Internal {
                        message: format!("BuildSeq underflow: need {n} values"),
                    });
                }
                // Store straight from the stack tail — the split_off
                // allocated a fresh Vec per node build.
                let start = self.value_stack.len() - n;
                let tag = match self.tag_seq {
                    Some(idx) => idx,
                    None => {
                        let idx = self.arena.intern_string_index(":sequence");
                        self.tag_seq = Some(idx);
                        idx
                    }
                };
                let node = Self::tagged_array(self.arena, tag, &self.value_stack[start..]);
                self.value_stack.truncate(start);
                self.value_stack.push(node);
                Ok(ExecutionResult::Continue)
            }

            Instruction::RepOpen => {
                self.rep_registers.push(RepRegister {
                    count: 0,
                    last_end: self.position,
                    stalled: false,
                });
                Ok(ExecutionResult::Continue)
            }

            Instruction::RepCount => {
                if let Some(reg) = self.rep_registers.last_mut() {
                    let progressed = self.position != reg.last_end;
                    if !progressed && reg.stalled {
                        // The tree-walker stops after the first iteration
                        // that consumes nothing; this one repeats it, so
                        // it is not counted and its value is dropped.
                        self.value_stack.pop();
                    } else {
                        reg.count += 1;
                        reg.last_end = self.position;
                        reg.stalled = !progressed;
                    }
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::BuildRep { maybe } => {
                let n = self.rep_registers.pop().map_or(0, |reg| reg.count) as usize;
                if self.value_stack.len() < n {
                    return Err(ParseError::Internal {
                        message: format!("BuildRep underflow: need {n} values"),
                    });
                }
                if *maybe && n == 1 {
                    // A present optional flattens to its value in every
                    // context; only the absent case keeps the tag.
                    let value = self.value_stack.pop().unwrap_or(AstNode::Nil);
                    self.value_stack.push(value);
                } else {
                    let cache = if *maybe {
                        &mut self.tag_maybe
                    } else {
                        &mut self.tag_rep
                    };
                    let tag = match *cache {
                        Some(idx) => idx,
                        None => {
                            let name = if *maybe { ":maybe" } else { ":repetition" };
                            let idx = self.arena.intern_string_index(name);
                            *cache = Some(idx);
                            idx
                        }
                    };
                    let start = self.value_stack.len() - n;
                    let node = Self::tagged_array(self.arena, tag, &self.value_stack[start..]);
                    self.value_stack.truncate(start);
                    self.value_stack.push(node);
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::BuildHash { name_idx } => {
                let idx = *name_idx as usize;
                if idx >= self.name_pool.len() {
                    return Err(ParseError::Internal {
                        message: format!("Invalid string index: {name_idx}"),
                    });
                }
                let value = self.value_stack.pop().ok_or_else(|| ParseError::Internal {
                    message: "BuildHash underflow".to_string(),
                })?;
                let key = match self.name_pool[idx] {
                    Some(key) => key,
                    None => {
                        let name = self.program.get_string(*name_idx).ok_or_else(|| {
                            ParseError::Internal {
                                message: format!("Invalid string index: {name_idx}"),
                            }
                        })?;
                        let key = self.arena.intern_string_index(name);
                        self.name_pool[idx] = Some(key);
                        key
                    }
                };
                let (pool_idx, len) = self.arena.store_hash_indexed_key(key, value);
                self.value_stack.push(AstNode::Hash {
                    pool_index: pool_idx,
                    length: len,
                });
                Ok(ExecutionResult::Continue)
            }

            Instruction::CapMark => {
                self.backtrack_stack
                    .push(self.frame_snapshot(0, FrameKind::Mark));
                Ok(ExecutionResult::Continue)
            }

            Instruction::RecordCapture { name_idx } => {
                if let Some(frame) = self.pop_frame() {
                    if frame.kind != FrameKind::Mark {
                        return Err(ParseError::Internal {
                            message: "RecordCapture without CapMark".to_string(),
                        });
                    }
                    let len = self.position.saturating_sub(frame.position) as u32;
                    self.recorded_captures
                        .push((*name_idx, frame.position as u32, len));
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::ScopeEnd => {
                if let Some(frame) = self.pop_frame() {
                    if frame.kind != FrameKind::Mark {
                        return Err(ParseError::Internal {
                            message: "ScopeEnd without CapMark".to_string(),
                        });
                    }
                    // Captures recorded inside the scope are discarded;
                    // the body's value passes through.
                    self.recorded_captures.truncate(frame.caps_height);
                }
                Ok(ExecutionResult::Continue)
            }

            // ========================================================================
            // Lazy repetition (parsanol-ruby#641)
            // ========================================================================
            Instruction::LazyRepInit { max, min } => {
                self.lazy_frames.push(LazyFrame {
                    values: Vec::new(),
                    end: self.position,
                    max: *max,
                    min: *min,
                    blocked: false,
                });
                Ok(ExecutionResult::Continue)
            }

            Instruction::LazyRepChoice { offset } => {
                let allowed = match self.lazy_frames.last() {
                    Some(frame) => {
                        !frame.blocked && !frame.max.is_some_and(|m| frame.values.len() >= m)
                    }
                    None => false,
                };
                if allowed {
                    let alt = (self.ip as i32 + 1 + offset) as usize;
                    self.backtrack_stack
                        .push(self.frame_snapshot(alt, FrameKind::Choice));
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::LazyRepCount => {
                let pos = self.position;
                let value = self.value_stack.pop().ok_or_else(|| ParseError::Internal {
                    message: "LazyRepCount underflow".to_string(),
                })?;
                let frame = self
                    .lazy_frames
                    .last_mut()
                    .ok_or_else(|| ParseError::Internal {
                        message: "LazyRepCount without LazyRepInit".to_string(),
                    })?;
                let progressed = pos != frame.end;
                frame.values.push(value);
                if progressed {
                    frame.end = pos;
                } else {
                    frame.blocked = true;
                    if frame.values.len() < frame.min {
                        return Ok(ExecutionResult::Fail);
                    }
                }
                Ok(ExecutionResult::Continue)
            }

            Instruction::LazyRepExit { maybe, check_full } => {
                if *check_full {
                    if self.memo_session {
                        self.note_read(self.position.saturating_add(1));
                    }
                    if self.position != self.input.len() {
                        return Ok(ExecutionResult::Fail);
                    }
                }
                let (values, min_ok) = match self.lazy_frames.last() {
                    Some(frame) => (frame.values.clone(), frame.values.len() >= frame.min),
                    None => (Vec::new(), false),
                };
                if !min_ok {
                    return Ok(ExecutionResult::Fail);
                }
                let node = if *maybe && values.len() == 1 {
                    values[0].clone()
                } else {
                    let cache = if *maybe {
                        &mut self.tag_maybe
                    } else {
                        &mut self.tag_rep
                    };
                    let tag = match *cache {
                        Some(idx) => idx,
                        None => {
                            let name = if *maybe { ":maybe" } else { ":repetition" };
                            let idx = self.arena.intern_string_index(name);
                            *cache = Some(idx);
                            idx
                        }
                    };
                    Self::tagged_array(self.arena, tag, &values)
                };
                self.value_stack.push(node);
                Ok(ExecutionResult::Continue)
            }

            Instruction::LazyEpochBegin => {
                self.backtrack_stack
                    .push(self.frame_snapshot(0, FrameKind::Epoch));
                Ok(ExecutionResult::Continue)
            }

            Instruction::LazyEpochEnd => {
                let mut epoch_lazy_height = None;
                while let Some(kind) = self.backtrack_stack.last().map(|f| f.kind) {
                    match kind {
                        FrameKind::Epoch => {
                            epoch_lazy_height = self.backtrack_stack.last().map(|f| f.lazy_height);
                            let _ = self.pop_frame();
                            break;
                        }
                        FrameKind::Choice => {
                            let _ = self.pop_frame();
                        }
                        _ => break,
                    }
                }
                if let Some(height) = epoch_lazy_height {
                    self.lazy_frames.truncate(height);
                }
                Ok(ExecutionResult::Continue)
            }
        }
    }

    /// Backtrack to the previous choice point
    fn backtrack(&mut self) -> Result<bool, ParseError> {
        self.backtracks += 1;
        if let Some(budget) = self.backtrack_budget {
            if self.backtracks > budget {
                self.budget_exceeded = true;
                return Ok(false);
            }
        }
        loop {
            if self.backtrack_stack.is_empty() {
                return Ok(false);
            }

            if self.backtrack_stack.len() > self.config.max_recursion_depth {
                return Err(ParseError::RecursionLimitExceeded {
                    depth: self.backtrack_stack.len(),
                    max_depth: self.config.max_recursion_depth,
                });
            }

            let frame = self.pop_frame().unwrap();

            // Restore state
            self.position = frame.position;
            self.truncate_to(&frame);

            // rs#1134: a failed rule body is NOT memoized. Failure
            // entries were 93% of a saturated table (2M cap), ~never
            // hit, and their saturation evicted the successful
            // outcomes that do hit (the EXPRESS/SRL long-forms ran
            // 2.5x slower than with success-only memoization).
            match frame.kind {
                // These frames have no alternative: continue backtracking.
                // Predicate/mark frames only bound a region whose side
                // effects are already truncated.
                FrameKind::Return | FrameKind::Predicate | FrameKind::Mark | FrameKind::Epoch => {
                    continue
                }
                FrameKind::Choice => {
                    if vm_choice_traced() {
                        eprintln!(
                            "parsanol-vm: Choice resume -> ip={} position={} (frame pos {}) depth {}",
                            frame.return_ip,
                            frame.position,
                            self.position,
                            self.backtrack_stack.len()
                        );
                    }
                    self.ip = frame.return_ip;
                    return Ok(true);
                }
            }
        }
    }

    /// Track the furthest failure position for error reporting
    /// Also records what was expected at this position
    #[inline]
    fn track_failure(&mut self) {
        if self.memo_session {
            self.note_read(self.position + 1);
        }
        if self.position > self.furthest_failure {
            self.furthest_failure = self.position;
            if self.has_rule_names {
                self.capture_rule_path();
            }
        }
    }

    /// Track a failure with context about what was expected
    #[inline]
    fn track_failure_with_context(&mut self) {
        if self.memo_session {
            self.note_read(self.position + 1);
        }
        // Hot path: record (position, ip) only. The Expected label
        // construction (format!/char-set scans) is deferred to
        // `materialize_deferred_failures` — on a successful parse it
        // never runs, and on failure only the furthest event's labels
        // are ever read. The furthest bookkeeping below mirrors
        // `ErrorTracker::record_failure` exactly (including dropping a
        // first failure AT position 0), so the drained events replay
        // through the eager `record_failure` byte-identically.
        // The buffer's furthest is tracked SEPARATELY from
        // `self.furthest_failure`: the contextless `track_failure()` also
        // advances the latter, and the first context event AT that
        // position must still be recorded (this is `record_failure_ip`'s
        // exact bookkeeping, verbatim).
        if self.position >= self.furthest_failure {
            if self.position > self.deferred_failure_furthest {
                self.deferred_failure_furthest = self.position;
                self.deferred_failures.clear();
                self.deferred_failures.push((self.position, self.ip));
            } else if self.position == self.deferred_failure_furthest
                && !self.deferred_failures.is_empty()
            {
                self.deferred_failures.push((self.position, self.ip));
            }
        }
        if self.position > self.furthest_failure {
            self.furthest_failure = self.position;
            if self.has_rule_names {
                self.capture_rule_path();
            }
        } else if self.position == self.furthest_failure
            && self.has_rule_names
            && self.deepest_rule_path.is_empty()
        {
            self.capture_rule_path();
        }
    }

    /// Materialize the deferred (position, ip) events into the error
    /// tracker through the eager `record_failure` — once per parse, and
    /// only when a consumer actually reads the diagnostics.
    fn materialize_deferred_failures(&mut self) {
        if self.deferred_failures.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.deferred_failures);
        for (position, ip) in events {
            if let Some(instr) = self.program.get_instruction(ip) {
                let expected = instruction_to_expected(instr, self.program);
                self.error_tracker.record_failure(position, expected, ip);
            }
        }
    }

    /// Build the final result from captures
    fn build_result(&mut self) -> Result<AstNode, ParseError> {
        // Use CaptureProcessor to build proper AST nodes
        let captures = std::mem::take(&mut self.capture_stack);
        let mut processor = CaptureProcessor::new(self.program, self.arena);
        let result = processor.process_flat(&captures, self.position);

        // Restore captures in case they're needed later
        self.capture_stack = captures;

        Ok(result)
    }
}

/// Result of executing an instruction
#[derive(Debug)]
enum ExecutionResult {
    /// Continue to next instruction
    Continue,
    /// Jump to offset
    Jump(i32),
    /// Parse succeeded
    Success(AstNode),
    /// Parse failed, backtrack
    Fail,
}

/// Convenience function to parse with the bytecode VM
pub fn parse_with_vm(
    program: &Program,
    input: &str,
    arena: &mut AstArena,
) -> Result<ParseResult, ParseError> {
    parse_with_vm_diag(program, input, arena).0
}

/// Result plus out-of-band deepest-failure diagnostics.
pub type VmParseWithDiagnostics = (
    Result<ParseResult, ParseError>,
    Option<(usize, Vec<String>)>,
);

/// Parse with a precompiled program, also returning the deepest-failure
/// diagnostics: `(position, expected labels)` at the furthest failure,
/// carried out-of-band like `PortableParser::failure_diagnostics`.
pub fn parse_with_vm_diag(
    program: &Program,
    input: &str,
    arena: &mut AstArena,
) -> VmParseWithDiagnostics {
    let config = VMConfig::default();
    let mut vm = BytecodeVM::new(program, input, arena, config);
    let result = vm.run().map(|result| ParseResult {
        value: result.value,
        end_pos: result.end_pos,
        capture_state: None,
    });
    let diagnostics = if vm.error_tracker_has_failures() {
        vm.materialize_deferred_failures();
        Some(vm.failure_diagnostics())
    } else {
        None
    };
    (result, diagnostics)
}

/// A VM parse plus its structured diagnostic (rs#1010). `rule_names`
/// installs the rule-name table (`table[atom_id] = rule name`) so
/// `rule_path` is populated; `None` yields the same fields with an
/// empty rule path. The diagnostic is `None` on success.
pub fn parse_with_vm_structured(
    program: &Program,
    input: &str,
    arena: &mut AstArena,
    rule_names: Option<std::sync::Arc<Vec<Option<String>>>>,
) -> (
    Result<ParseResult, ParseError>,
    Option<crate::portable::diagnostic::ParseDiagnostic>,
) {
    let config = VMConfig::default();
    let mut vm = BytecodeVM::new(program, input, arena, config);
    if let Some(table) = rule_names {
        vm.set_rule_names(table);
    }
    let result = vm.run().map(|result| ParseResult {
        value: result.value,
        end_pos: result.end_pos,
        capture_state: None,
    });
    if vm.error_tracker_has_failures() {
        vm.materialize_deferred_failures();
    }
    // Canonicalise the VM's context labels to the walker's expected
    // label convention (`'literal'`, raw regex patterns, `end of
    // input`) so the shared diagnostic contract is engine-identical.
    let furthest = vm.error_tracker.furthest_position();
    let mut expected: Vec<String> = vm
        .error_tracker
        .contexts
        .iter()
        .filter(|ctx| ctx.position == furthest)
        .map(|ctx| canonical_expected_label(&ctx.expected))
        .collect();
    expected.sort();
    expected.dedup();
    let wire = if expected.is_empty() {
        None
    } else {
        Some((furthest, expected))
    };
    let diagnostic = match &result {
        Err(error) => Some(
            crate::portable::diagnostic::ParseDiagnostic::from_parse_error(
                error,
                input,
                wire,
                vm.failure_rule_path(),
            ),
        ),
        // The VM's root can match a prefix; a short end position is
        // the same trailing-input failure the walker reports.
        Ok(parsed) if parsed.end_pos < input.len() => {
            let rule_path = vm.failure_rule_path();
            Some(match wire {
                Some((offset, expected)) => crate::portable::diagnostic::ParseDiagnostic::syntax(
                    offset, input, expected, rule_path,
                ),
                None => crate::portable::diagnostic::ParseDiagnostic::from_parse_error(
                    &ParseError::Incomplete {
                        expected: input.len(),
                        actual: parsed.end_pos,
                    },
                    input,
                    None,
                    rule_path,
                ),
            })
        }
        Ok(_) => None,
    };
    (result, diagnostic)
}

/// The walker's expected-label convention for a VM failure context
/// (rs#1010): single-quoted literals, raw regex patterns, `end of input`.
fn canonical_expected_label(expected: &crate::portable::bytecode::error::Expected) -> String {
    use crate::portable::bytecode::error::Expected;
    match expected {
        Expected::Char(c) => format!("'{}'", c.escape_default()),
        Expected::String(s) => format!("'{s}'"),
        Expected::Regex(p) => p.clone(),
        Expected::CharSet(chars) => chars.clone(),
        Expected::Any(_) => "any character".to_string(),
        Expected::EndOfInput => "end of input".to_string(),
        Expected::Label(label) => label.clone(),
        Expected::Unknown => "input".to_string(),
    }
}

/// Outcome of a budget-capped VM parse.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // Parsed carries the parse result by value on a short-lived path
pub enum VmCappedOutcome {
    /// The parse ran to completion (or a real failure) within budget.
    Parsed {
        /// The parse result.
        result: Result<ParseResult, ParseError>,
        /// Deepest-failure diagnostics, when any failure was tracked.
        diagnostics: Option<(usize, Vec<String>)>,
    },
    /// The backtrack budget tripped: the grammar is backtracking-heavy
    /// and the memoized packrat engine will serve it better.
    BudgetExceeded,
}

/// Parse with a backtrack budget. Grammars whose choice structure makes
/// the (memo-less) VM thrash trip the budget early and fall back to the
/// packrat engine; linear grammars never come close.
pub fn parse_with_vm_capped(
    program: &Program,
    input: &str,
    arena: &mut AstArena,
    max_backtracks: u64,
) -> VmCappedOutcome {
    let config = VMConfig::default();
    let mut vm = BytecodeVM::new(program, input, arena, config);
    vm.backtrack_budget = Some(max_backtracks);
    let result = vm.run().map(|result| ParseResult {
        value: result.value,
        end_pos: result.end_pos,
        capture_state: None,
    });
    if vm.budget_exceeded {
        return VmCappedOutcome::BudgetExceeded;
    }
    let diagnostics = if vm.error_tracker_has_failures() {
        vm.materialize_deferred_failures();
        Some(vm.failure_diagnostics())
    } else {
        None
    };
    if std::env::var("PARSANOL_VM_DEBUG").is_ok() {
        eprintln!(
            "parsanol-vm: input {} bytes, {} backtracks",
            input.len(),
            vm.backtrack_count()
        );
    }
    VmCappedOutcome::Parsed {
        result,
        diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::bytecode::instruction::Instruction;
    use crate::portable::bytecode::program::CharSet;

    fn make_test_program() -> Program {
        Program::new()
    }

    #[test]
    fn test_vm_any_instruction() {
        let mut program = make_test_program();
        program.add_instruction(Instruction::any(1)); // Match 1 char
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();
        let mut vm = BytecodeVM::new(&program, "hello", &mut arena, config);

        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 1); // One character consumed
    }

    #[test]
    fn test_vm_char_instruction() {
        let mut program = make_test_program();
        program.add_instruction(Instruction::char(b'h'));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should succeed
        let mut vm = BytecodeVM::new(&program, "hello", &mut arena, config.clone());
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 1);

        // Should fail
        let mut vm = BytecodeVM::new(&program, "world", &mut arena, config);
        assert!(vm.run().is_err());
    }

    #[test]
    fn test_vm_string_instruction() {
        let mut program = make_test_program();
        let str_idx = program.add_string("hello");
        program.add_instruction(Instruction::string(str_idx, 5));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should succeed
        let mut vm = BytecodeVM::new(&program, "hello world", &mut arena, config.clone());
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 5);

        // Should fail
        let mut vm = BytecodeVM::new(&program, "world", &mut arena, config);
        assert!(vm.run().is_err());
    }

    #[test]
    fn test_vm_choice_and_backtrack() {
        let mut program = make_test_program();
        // Try 'a', if fail try 'b'
        program.add_instruction(Instruction::choice(2)); // Choice: skip to ip+3 on failure
        program.add_instruction(Instruction::char(b'a')); // Try 'a'
        program.add_instruction(Instruction::jump(1)); // Success: skip 'b'
        program.add_instruction(Instruction::char(b'b')); // Try 'b'
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should match 'b' via backtracking
        let mut vm = BytecodeVM::new(&program, "b", &mut arena, config);
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 1);
    }

    #[test]
    fn test_deferred_diag_recorded_after_contextless_advance() {
        // Regression (the 2026-11-16 deferred-diagnostics round): the
        // contextless `track_failure()` in the Regex-class path advances
        // `furthest_failure`; the FIRST context event AT that furthest
        // must still be recorded even though the deferred buffer is
        // empty. The buggy first rewrite dropped it, so a failing parse
        // reported `failure_diagnostics() == None` and consumers
        // expecting `(position, labels)` panicked (caught by the rs#533
        // corrupted corpus, doc2.insert-20 — not by the crate suite).
        let mut program = make_test_program();
        // input "1z": branch A matches '1' then fails the class at pos 1
        // (contextless advance to furthest 1); the backtrack re-enters at
        // branch B, matches '1', then fails Char '2' AT pos 1 with
        // context — recorded against an empty buffer.
        let regex_idx = program.add_regex("[ab]");
        program.add_instruction(Instruction::Choice { offset: 3 }); // ip 0 -> alt 4
        program.add_instruction(Instruction::char(b'1')); // ip 1
        program.add_instruction(Instruction::regex(regex_idx)); // ip 2
        program.add_instruction(Instruction::Fail); // ip 3 (unreached)
        program.add_instruction(Instruction::char(b'1')); // ip 4
        program.add_instruction(Instruction::char(b'2')); // ip 5
        program.add_instruction(Instruction::end()); // ip 6
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let mut vm = BytecodeVM::new(&program, "1z", &mut arena, VMConfig::default());
        assert!(vm.run().is_err(), "the parse must fail");
        vm.materialize_deferred_failures();
        let (pos, labels) = vm.failure_diagnostics();
        assert_eq!(pos, 1, "the deepest failure is at the Char '2' position");
        assert_eq!(labels, vec!["2".to_string()]);
    }

    #[test]
    fn test_vm_sequence() {
        let mut program = make_test_program();
        program.add_instruction(Instruction::char(b'a'));
        program.add_instruction(Instruction::char(b'b'));
        program.add_instruction(Instruction::char(b'c'));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        let mut vm = BytecodeVM::new(&program, "abc", &mut arena, config);
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 3);
    }

    #[test]
    fn test_vm_charset_instruction() {
        let mut program = make_test_program();
        let set = CharSet::from_range(b'a', b'z');
        let set_idx = program.add_char_set(set);
        program.add_instruction(Instruction::charset(set_idx));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should match lowercase letter
        let mut vm = BytecodeVM::new(&program, "hello", &mut arena, config.clone());
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 1);

        // Should fail on uppercase
        let mut vm = BytecodeVM::new(&program, "HELLO", &mut arena, config);
        assert!(vm.run().is_err());
    }

    #[test]
    fn test_vm_span_instruction() {
        let mut program = make_test_program();
        let set = CharSet::from_range(b'a', b'z');
        let set_idx = program.add_char_set(set);
        program.add_instruction(Instruction::span(set_idx));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        let mut vm = BytecodeVM::new(&program, "hello world", &mut arena, config);
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 5); // "hello" consumed, space stops
    }

    #[test]
    fn test_vm_jump_instruction() {
        let mut program = make_test_program();
        program.add_instruction(Instruction::jump(1)); // Skip next instruction (IP 0 -> IP 2)
        program.add_instruction(Instruction::char(b'x')); // Skipped
        program.add_instruction(Instruction::char(b'y')); // Execute this
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should match 'y', not 'x'
        let mut vm = BytecodeVM::new(&program, "y", &mut arena, config);
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 1);
    }

    #[test]
    fn test_vm_fail_on_invalid_input() {
        let mut program = make_test_program();
        program.add_instruction(Instruction::char(b'a'));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        let mut vm = BytecodeVM::new(&program, "b", &mut arena, config);
        let result = vm.run();
        assert!(result.is_err());
    }

    #[test]
    fn test_vm_custom_instruction() {
        use crate::portable::custom::{
            register_custom_atom, unregister_custom_atom, CustomAtom, CustomResult,
        };

        // Register a test custom atom that matches "foo"
        struct FooMatcher;
        impl CustomAtom for FooMatcher {
            fn parse(&self, input: &str, pos: usize) -> Option<CustomResult> {
                if input[pos..].starts_with("foo") {
                    Some(CustomResult {
                        end_pos: pos + 3,
                        value: None,
                    })
                } else {
                    None
                }
            }

            fn description(&self) -> &str {
                "foo matcher"
            }
        }

        let id = register_custom_atom(9999, Box::new(FooMatcher));

        let mut program = make_test_program();
        program.add_instruction(Instruction::custom(id));
        program.add_instruction(Instruction::end());
        program.set_entry_point(0);

        let mut arena = AstArena::new();
        let config = VMConfig::default();

        // Should match "foo"
        let mut vm = BytecodeVM::new(&program, "foobar", &mut arena, config.clone());
        let result = vm.run().unwrap();
        assert_eq!(result.end_pos, 3);

        // Should not match "bar"
        let mut arena2 = AstArena::new();
        let mut vm = BytecodeVM::new(&program, "bar", &mut arena2, config);
        let result = vm.run();
        assert!(result.is_err());

        // Clean up
        unregister_custom_atom(id);
    }

    /// An EMPTY tagged array is a constant value per tag: the VM stores
    /// it once and every later empty array of that tag reuses the
    /// handle (rs#1134: the zero-match repetition arrays were ~40k dead
    /// pool slots on the 21 KB EXPRESS schema). Non-empty arrays stay
    /// fresh per call, and the stored node's content is the walker's
    /// `[:tag]` shape.
    #[test]
    fn tagged_array_shares_empty_arrays_per_tag() {
        let mut arena = AstArena::new();
        let rep = arena.intern_string_index(":repetition");
        let seq_tag = arena.intern_string_index(":sequence");
        let a = BytecodeVM::tagged_array(&mut arena, rep, &[]);
        let b = BytecodeVM::tagged_array(&mut arena, rep, &[]);
        assert_eq!(a, b, "empty tagged arrays share one handle");
        assert_eq!(arena.pool_stats().0, 1, "one tag slot stored");
        let AstNode::Array { pool_index, length } = a else {
            panic!("a tagged array");
        };
        assert_eq!(
            arena.get_array(pool_index as usize, length as usize),
            vec![AstNode::StringRef { pool_index: rep }]
        );
        let c = BytecodeVM::tagged_array(&mut arena, seq_tag, &[]);
        assert_ne!(a, c, "different tags have distinct canonical nodes");
        assert_eq!(arena.pool_stats().0, 2);
        let d = BytecodeVM::tagged_array(&mut arena, rep, &[AstNode::Nil]);
        let e = BytecodeVM::tagged_array(&mut arena, rep, &[AstNode::Nil]);
        assert_ne!(a, d, "a non-empty array is not the empty canonical node");
        assert_ne!(d, e, "non-empty arrays are stored fresh per call");
        assert_eq!(arena.pool_stats().0, 6, "two slots per stored array");
    }
}
