//! The interpreter tier's compiled front door (rs#1081, rs#1100).
//!
//! A static grammar's first large parse compiles the bytecode program the
//! VM runs, once, memoized by grammar content; every later parse of an
//! equal grammar runs the VM, whatever its size. A cold grammar's
//! sub-threshold parses walk until the grammar's walked bytes reach the
//! compile break-even (`VM_WARM_UP_BYTES`). The tree-walker stops being
//! a parallel slow tier: it is the front door (cold small inputs,
//! dynamic/state atoms, VM refusals) and the fallback.
//!
//! Safety: the check (is this parser a plain strict parse of a static
//! grammar?) is the caller's — see `PortableParser::vm_front_door_eligible`.
//! A grammar that compiled runs the same program the ruby ffi tier runs
//! for its large inputs; a grammatical parse that fails or stops short is
//! handed to the walker so the error surface (and the consume-all
//! refusal) is the walker's, byte-identical.

use crate::portable::bytecode::{compile_bytecode, parse_with_vm_capped, Program, VmCappedOutcome};
use crate::portable::grammar::{Atom, Grammar};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// Inputs at or above this size compile the program on a *cold*
/// grammar — the same threshold as the ruby ffi tier's
/// `VM_INPUT_THRESHOLD` (8 KiB): below it the walker's single-parse
/// setup cost is the smaller one. Since rs#1100 the threshold gates
/// only the first compile: a cached program serves every input size,
/// and a cold grammar whose sub-threshold parses accumulate
/// [`VM_WARM_UP_BYTES`] compiles on the next one (the per-grammar
/// warm-up).
pub(crate) const VM_FRONT_DOOR_THRESHOLD: usize = 8 * 1024;

/// Sub-threshold input bytes a cold static grammar walks before its
/// program compiles (rs#1100): the measured break-even with the program
/// cache in place. The JSON corpus grammar (114 atoms) compiles in
/// ~0.9 ms and the walker-to-VM delta is ~58 ns/B (0.080 vs 0.022
/// µs/B), so the compile amortizes after ~15.6 KB of parsed input;
/// 32 KiB is that break-even with a 2x margin for slower-compiling
/// grammars. First parse compiles (at the threshold), every parse
/// after runs the VM regardless of input size.
pub(crate) const VM_WARM_UP_BYTES: u64 = 32 * 1024;

/// Backtrack budget for a front-door parse (the ruby ffi tier's formula):
/// linear grammars backtrack ~0.0001/byte and never approach it; a
/// backtracking-heavy grammar trips it early and falls back to the
/// memoizing walker, and is marked sticky-off so it walks from then on.
#[inline]
pub(crate) fn vm_backtrack_budget(input_len: usize) -> u64 {
    input_len as u64 / 64 + 16
}

enum Cached {
    Program(Arc<Program>),
    /// The compiler declined the grammar (an unsupported atom): the
    /// walker serves every parse.
    Declined,
}

struct FrontDoor {
    programs: HashMap<u64, Cached>,
    sticky_off: HashSet<u64>,
    /// Sub-threshold bytes walked per cold grammar (rs#1100): the
    /// warm-up accumulator that triggers the first compile once the
    /// compile amortizes.
    warm_up_bytes: HashMap<u64, u64>,
}

const FRONT_DOOR_CACHE_CAP: usize = 16;

fn front_door() -> &'static Mutex<FrontDoor> {
    static FRONT_DOOR: OnceLock<Mutex<FrontDoor>> = OnceLock::new();
    FRONT_DOOR.get_or_init(|| {
        Mutex::new(FrontDoor {
            programs: HashMap::new(),
            sticky_off: HashSet::new(),
            warm_up_bytes: HashMap::new(),
        })
    })
}

/// Static grammars only: dynamic callbacks, host-computed atoms and
/// stateful atoms keep the tree-walker (their evaluation is host- or
/// context-dependent; the portable VM has no host callback channel).
pub(crate) fn is_static_grammar(grammar: &Grammar) -> bool {
    grammar.atoms.iter().all(|atom| {
        !matches!(
            atom,
            Atom::Dynamic { .. }
                | Atom::Custom { .. }
                | Atom::CustomRef { .. }
                | Atom::StateSet { .. }
                | Atom::StatePush { .. }
                | Atom::StatePop { .. }
                | Atom::StatePeek { .. }
                | Atom::StateShift { .. }
                | Atom::StateInc { .. }
                | Atom::StateDec { .. }
                | Atom::StateCount { .. }
                | Atom::StateCopy { .. }
                | Atom::StateEq { .. }
                | Atom::StateMatch { .. }
                | Atom::StateSwitch { .. }
                | Atom::StateMapSet { .. }
                | Atom::StateMapMatch { .. }
                | Atom::StateMapEq { .. }
                | Atom::StateSwitchCond { .. }
                | Atom::StateSeed { .. }
                | Atom::TriviaCapture { .. }
                | Atom::Token { .. }
                | Atom::Tokens { .. }
                | Atom::Viable {}
        )
    })
}

/// Content fingerprint of the grammar (all atoms + root): the cache key
/// for a compiled program. `Grammar` and `Atom` derive `Hash` for this.
pub(crate) fn grammar_fingerprint(grammar: &Grammar) -> u64 {
    let mut hasher = ahash::AHasher::default();
    grammar.hash(&mut hasher);
    hasher.finish()
}

/// Whether a compiled program is already cached for this grammar (no
/// compile, no warm-up accounting): the plain constructor uses it to
/// pick the small placeholder memo cache — the front door will serve
/// the parse, so the walker's `for_input` cache is not built up front
/// (`ensure_walker_cache` builds it if the front door declines).
#[cfg(test)]
pub(crate) fn cached_program_ready(grammar: &Grammar) -> bool {
    cached_program_ready_with(grammar_fingerprint(grammar), is_static_grammar(grammar))
}

/// [`cached_program_ready`] from a grammar's precomputed front-door key
/// (rs#1209): a decoded entry computes the fingerprint and the
/// static-grammar verdict once, so neither the constructor nor the
/// parse recomputes the O(grammar) hash.
pub(crate) fn cached_program_ready_with(fingerprint: u64, is_static: bool) -> bool {
    if !is_static {
        return false;
    }
    match front_door().lock() {
        Ok(guard) => {
            !guard.sticky_off.contains(&fingerprint)
                && matches!(guard.programs.get(&fingerprint), Some(Cached::Program(_)))
        }
        Err(_) => false,
    }
}

/// The compiled program for a grammar, compiling on first use. `None`
/// when the grammar is ineligible (non-static), the compiler declined
/// it, or a previous parse tripped the backtrack budget (sticky-off).
#[cfg(test)]
pub(crate) fn cached_vm_program(grammar: &Grammar) -> Option<Arc<Program>> {
    if !is_static_grammar(grammar) {
        return None;
    }
    let fingerprint = grammar_fingerprint(grammar);
    {
        let guard = front_door().lock().ok()?;
        if guard.sticky_off.contains(&fingerprint) {
            return None;
        }
        if let Some(entry) = guard.programs.get(&fingerprint) {
            return match entry {
                Cached::Program(program) => Some(Arc::clone(program)),
                Cached::Declined => None,
            };
        }
    }
    compile_and_store(grammar, fingerprint)
}

/// The warm-up gate (rs#1100): a cached program serves any input size;
/// a cold grammar compiles at [`VM_FRONT_DOOR_THRESHOLD`], or once its
/// sub-threshold parses accumulate [`VM_WARM_UP_BYTES`]; below that
/// this parse walks (`None`).
fn warm_vm_program(grammar: &Grammar, input_len: usize) -> Option<Arc<Program>> {
    if !is_static_grammar(grammar) {
        return None;
    }
    warm_vm_program_with(grammar, input_len, grammar_fingerprint(grammar))
}

/// [`warm_vm_program`] from a grammar's precomputed fingerprint and a
/// known-static verdict (rs#1209): the parser carries the decoded
/// entry's front-door key so a parse pays neither the O(grammar) hash
/// nor the static-grammar scan.
fn warm_vm_program_with(
    grammar: &Grammar,
    input_len: usize,
    fingerprint: u64,
) -> Option<Arc<Program>> {
    {
        let mut guard = front_door().lock().ok()?;
        if guard.sticky_off.contains(&fingerprint) {
            return None;
        }
        if let Some(entry) = guard.programs.get(&fingerprint) {
            return match entry {
                Cached::Program(program) => Some(Arc::clone(program)),
                Cached::Declined => None,
            };
        }
        if input_len < VM_FRONT_DOOR_THRESHOLD {
            // Cold grammar, sub-threshold parse: walk it, and compile
            // once the grammar's walked bytes reach the break-even.
            if guard.warm_up_bytes.len() >= FRONT_DOOR_CACHE_CAP * 4 {
                guard.warm_up_bytes.clear();
            }
            let acc = guard.warm_up_bytes.entry(fingerprint).or_insert(0);
            *acc = acc.saturating_add(input_len as u64);
            if *acc < VM_WARM_UP_BYTES {
                return None;
            }
        }
    }
    compile_and_store(grammar, fingerprint)
}

/// Compile the grammar outside the lock and on this thread's parser
/// stack: the caller reaches here inside `on_parser_stack`, whose
/// worker thread carries the large parser stack a deep grammar's
/// compile needs.
fn compile_and_store(grammar: &Grammar, fingerprint: u64) -> Option<Arc<Program>> {
    let compiled = match compile_bytecode(grammar.clone()) {
        Ok(program) => Cached::Program(Arc::new(program)),
        Err(_) => Cached::Declined,
    };
    let answer = match &compiled {
        Cached::Program(program) => Some(Arc::clone(program)),
        Cached::Declined => None,
    };
    if let Ok(mut guard) = front_door().lock() {
        if guard.programs.len() >= FRONT_DOOR_CACHE_CAP {
            guard.programs.clear();
        }
        guard.warm_up_bytes.remove(&fingerprint);
        guard.programs.insert(fingerprint, compiled);
    }
    answer
}

/// Mark a grammar's VM lane sticky-off after a backtrack-budget overrun
/// (the memoizing walker serves it from then on).
pub(crate) fn mark_vm_sticky_off(grammar: &Grammar) {
    let fingerprint = grammar_fingerprint(grammar);
    if let Ok(mut guard) = front_door().lock() {
        if guard.sticky_off.len() >= FRONT_DOOR_CACHE_CAP * 4 {
            guard.sticky_off.clear();
        }
        guard.sticky_off.insert(fingerprint);
    }
}

/// Run the compiled front door for one parse. `None` means the walker
/// decides: ineligible parser/grammar, VM refusal, or budget overrun.
/// `Some(result)` only for a VM parse that ran to a successful match
/// (the caller applies its consume-all rule).
#[cfg(test)]
pub(crate) fn run_vm_front_door(
    grammar: &Grammar,
    input: &str,
    arena: &mut crate::portable::arena::AstArena,
) -> Option<crate::portable::ast::ParseResult> {
    run_vm_front_door_with(grammar, input, arena, None)
}

/// [`run_vm_front_door`] with the grammar's precomputed front-door key
/// `(fingerprint, is_static)` (rs#1209): `None` computes the key here,
/// as before.
pub(crate) fn run_vm_front_door_with(
    grammar: &Grammar,
    input: &str,
    arena: &mut crate::portable::arena::AstArena,
    key: Option<(u64, bool)>,
) -> Option<crate::portable::ast::ParseResult> {
    let program = match key {
        Some((fingerprint, true)) => warm_vm_program_with(grammar, input.len(), fingerprint)?,
        Some((_, false)) => return None,
        None => warm_vm_program(grammar, input.len())?,
    };
    match parse_with_vm_capped(&program, input, arena, vm_backtrack_budget(input.len())) {
        VmCappedOutcome::Parsed {
            result: Ok(result), ..
        } => Some(result),
        VmCappedOutcome::Parsed { result: Err(_), .. } => None,
        VmCappedOutcome::BudgetExceeded => {
            mark_vm_sticky_off(grammar);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::arena::AstArena;
    use crate::portable::ast::AstNode;
    use crate::portable::grammar::Grammar;
    use crate::portable::parser::PortableParser;
    use crate::portable::parser_dsl::{dynamic, re, ref_, seq, str, GrammarBuilder, ParsletExt};
    use crate::portable::visitor::{walk, Visitor};
    use std::fmt::Write as _;

    /// Canonical text of a tree (values, shape, ordering) so two arenas'
    /// parses compare structurally.
    struct TreeMaterializer {
        out: String,
    }

    impl Visitor for TreeMaterializer {
        fn visit_nil(&mut self) {
            self.out.push_str("nil;");
        }

        fn visit_bool(&mut self, value: bool) {
            let _ = write!(self.out, "b:{value};");
        }

        fn visit_int(&mut self, value: i64) {
            let _ = write!(self.out, "i:{value};");
        }

        fn visit_float(&mut self, value: f64) {
            let _ = write!(self.out, "f:{value};");
        }

        fn visit_string_ref(&mut self, pool_index: u32, arena: &AstArena) {
            let _ = write!(self.out, "s:{:?};", arena.get_string(pool_index as usize));
        }

        fn visit_input_ref(&mut self, offset: u32, length: u32, input: &str) {
            let end = (offset + length) as usize;
            let _ = write!(self.out, "in:{:?};", &input[offset as usize..end]);
        }

        fn visit_array_start(&mut self, _: u32, length: u32) {
            let _ = write!(self.out, "[{length}(");
        }

        fn visit_array_end(&mut self, _: u32, _: u32) {
            self.out.push_str(")];");
        }

        fn visit_hash_start(&mut self, _: u32, _: u32) {
            self.out.push('{');
        }

        fn visit_hash_key(&mut self, key: &str) {
            let _ = write!(self.out, "{key:?}->");
        }

        fn visit_hash_end(&mut self, _: u32, _: u32) {
            self.out.push_str("};");
        }
    }

    fn materialize(root: &AstNode, arena: &AstArena, input: &str) -> String {
        walk(root, arena, input, TreeMaterializer { out: String::new() }).out
    }

    fn ab_grammar() -> Grammar {
        GrammarBuilder::new().rule("root", re("[ab]+")).build()
    }

    #[test]
    fn a_plain_static_parse_takes_the_front_door_and_matches_the_walker() {
        let grammar = ab_grammar();
        let input = "ab".repeat(5000); // 10,000 bytes, above the 8 KiB threshold

        let mut walker_arena = AstArena::new();
        let walk = PortableParser::new_reference(&grammar, &input, &mut walker_arena)
            .parse_with_end_pos()
            .expect("the reference walker parses");

        let mut arena = AstArena::new();
        let mut parser = PortableParser::new(&grammar, &input, &mut arena);
        assert!(parser.vm_front_door_eligible());
        let front = parser.parse_with_end_pos().expect("the front door parses");

        assert_eq!(front.end_pos, input.len());
        assert_eq!(front.end_pos, walk.end_pos);
        assert_eq!(
            materialize(&front.value, &arena, &input),
            materialize(&walk.value, &walker_arena, &input)
        );
        // Memoized by grammar content: the next lookup is the same compiled program.
        let first = cached_vm_program(&grammar).expect("the program compiled");
        let second = cached_vm_program(&grammar).expect("the program is cached");
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn a_vm_refusal_is_handed_to_the_walker() {
        let grammar = ab_grammar();
        let input = format!("{}c", "ab".repeat(5000));

        let mut arena = AstArena::new();
        let mut parser = PortableParser::new(&grammar, &input, &mut arena);
        assert!(parser.vm_front_door_eligible());
        let front = parser.parse();

        // The walker alone (the retained-cache constructor keeps the front
        // door off) is the comparison: the refusal must be the walker's.
        let mut walker_arena = AstArena::new();
        let walker = PortableParser::new_with_cache(
            &grammar,
            &input,
            &mut walker_arena,
            crate::portable::cache::DenseCache::new(64),
        )
        .parse();

        assert!(front.is_err());
        assert!(walker.is_err());
        assert_eq!(
            format!("{:?}", front.expect_err("refusal")),
            format!("{:?}", walker.expect_err("refusal"))
        );
    }

    #[test]
    fn small_inputs_and_configured_parsers_stay_on_the_walker() {
        // A cold grammar's sub-threshold parse walks (rs#1100): the
        // program is neither cached nor compiled.
        let fresh = GrammarBuilder::new().rule("root", re("[cd]+")).build();
        let small = "cdcd";
        assert!(!cached_program_ready(&fresh));
        let mut arena = AstArena::new();
        let parsed = PortableParser::new(&fresh, small, &mut arena)
            .parse_with_end_pos()
            .expect("the walker parses the small input");
        assert_eq!(parsed.end_pos, small.len());
        assert!(!cached_program_ready(&fresh), "the walk did not compile");

        // Walker-configured surfaces keep the front door off at any size.
        let grammar = ab_grammar();
        let big = "ab".repeat(5000);
        let mut arena2 = AstArena::new();
        let mut tracked = PortableParser::new(&grammar, &big, &mut arena2);
        tracked.set_track_max_end(true);
        assert!(!tracked.vm_front_door_eligible());

        let mut arena3 = AstArena::new();
        let mut value_free = PortableParser::new(&grammar, &big, &mut arena3);
        value_free.set_value_free(true);
        assert!(!value_free.vm_front_door_eligible());

        let mut arena4 = AstArena::new();
        let reference = PortableParser::new_reference(&grammar, &big, &mut arena4);
        assert!(!reference.vm_front_door_eligible());
    }

    #[test]
    fn a_warm_program_serves_sub_threshold_parses_identically() {
        // rs#1100: once a grammar's program is cached (a first parse at
        // the 8 KiB threshold), every later parse takes the VM whatever
        // its size — the threshold gates the compile, not the parse.
        let grammar = GrammarBuilder::new().rule("root", re("[ef]+")).build();
        let big = "ef".repeat(5000); // 10,000 bytes, above the threshold
        let mut warm_arena = AstArena::new();
        let warm = PortableParser::new(&grammar, &big, &mut warm_arena)
            .parse_with_end_pos()
            .expect("the cold big parse compiles and parses");
        assert_eq!(warm.end_pos, big.len());
        assert!(cached_program_ready(&grammar));

        let small = "efefef"; // 6 bytes, far below the threshold
        let mut walker_arena = AstArena::new();
        let walk = PortableParser::new_reference(&grammar, small, &mut walker_arena)
            .parse_with_end_pos()
            .expect("the reference walker parses");
        assert_eq!(walk.end_pos, small.len());

        // The front-door lane serves the 6-byte parse and its tree is
        // the walker's.
        let mut arena = AstArena::new();
        let mut parser = PortableParser::new(&grammar, small, &mut arena);
        assert!(parser.vm_front_door_eligible());
        let front = parser
            .parse_with_end_pos()
            .expect("the warm front door parses");
        assert_eq!(front.end_pos, small.len());
        assert_eq!(
            materialize(&front.value, &arena, small),
            materialize(&walk.value, &walker_arena, small)
        );

        // And the internal gate agrees: the VM ran, not the walker.
        let mut gate_arena = AstArena::new();
        assert!(run_vm_front_door(&grammar, small, &mut gate_arena).is_some());
    }

    #[test]
    fn repeated_small_parses_accumulate_to_the_warm_up() {
        // rs#1100: a cold grammar whose sub-threshold parses accumulate
        // VM_WARM_UP_BYTES of input compiles on the crossing parse.
        let grammar = GrammarBuilder::new().rule("root", re("[gh]+")).build();
        let input = "gh".repeat(512); // 1,024 bytes per parse
        let mut reference_arena = AstArena::new();
        let reference = PortableParser::new_reference(&grammar, &input, &mut reference_arena)
            .parse_with_end_pos()
            .expect("the reference walker parses");
        assert_eq!(reference.end_pos, input.len());
        let reference_tree = materialize(&reference.value, &reference_arena, &input);

        let per_parse = input.len() as u64;
        let crossing = (VM_WARM_UP_BYTES.div_ceil(per_parse)) as usize;

        // Feed sub-threshold parses until the grammar's walked bytes reach
        // the warm-up: the first parse walks (no compile), and the
        // crossing parse compiles. The accumulator is process-global and
        // capped (a busy process clears it), so the loop only requires
        // that the compile is not immediate and is eventually reached.
        let mut parses = 0usize;
        loop {
            parses += 1;
            let mut arena = AstArena::new();
            let parsed = PortableParser::new(&grammar, &input, &mut arena)
                .parse_with_end_pos()
                .expect("the walker parses");
            assert_eq!(parsed.end_pos, input.len());
            assert_eq!(materialize(&parsed.value, &arena, &input), reference_tree);
            if cached_program_ready(&grammar) {
                break;
            }
            assert!(
                parses < 1024,
                "the warm-up never reached the compile (expected ~{crossing} parses)"
            );
        }
        assert!(
            parses >= 2,
            "the first sub-threshold parse must walk (the accumulator starts empty)"
        );
    }

    #[test]
    fn warm_placeholder_cache_falls_back_to_the_walker_on_refusal() {
        // rs#1100: a plain parser of a warmed grammar is built with the
        // placeholder memo cache; a VM refusal must swap in the real
        // cache and hand the refusal back byte-identically.
        let grammar = GrammarBuilder::new().rule("root", re("[ij]+")).build();
        let _warm = cached_vm_program(&grammar).expect("the program compiles");
        assert!(cached_program_ready(&grammar));

        let refusing = "ijijx"; // sub-threshold and refused by the VM
        let mut arena = AstArena::new();
        let front = PortableParser::new(&grammar, refusing, &mut arena).parse();
        let mut walker_arena = AstArena::new();
        let walker = PortableParser::new_with_cache(
            &grammar,
            refusing,
            &mut walker_arena,
            crate::portable::cache::DenseCache::for_input(refusing.len(), grammar.atom_count()),
        )
        .parse();
        assert!(front.is_err());
        assert!(walker.is_err());
        assert_eq!(
            format!("{:?}", front.expect_err("refusal")),
            format!("{:?}", walker.expect_err("refusal"))
        );

        // A successful sub-threshold parse with the warm program matches
        // the reference walker too.
        let ok = "ijij";
        let mut walker_arena = AstArena::new();
        let walk = PortableParser::new_reference(&grammar, ok, &mut walker_arena)
            .parse_with_end_pos()
            .expect("the reference walker parses");
        let mut arena = AstArena::new();
        let front = PortableParser::new(&grammar, ok, &mut arena)
            .parse_with_end_pos()
            .expect("the warm front door parses");
        assert_eq!(front.end_pos, ok.len());
        assert_eq!(
            materialize(&front.value, &arena, ok),
            materialize(&walk.value, &walker_arena, ok)
        );
    }

    #[test]
    fn dynamic_grammars_keep_the_walker() {
        let dynamic = Grammar {
            atoms: vec![Atom::Dynamic { callback_id: 0 }],
            root: 0,
            no_cache: Vec::new(),
        };
        assert!(!is_static_grammar(&dynamic));
        assert!(cached_vm_program(&dynamic).is_none());
        assert!(is_static_grammar(&ab_grammar()));
    }

    #[test]
    fn with_analysis_takes_the_front_door_like_the_plain_constructor() {
        // rs#1176: the PARG artifact shape lane constructs its parser with
        // `with_analysis` (the shared entry analysis). That constructor must
        // arm the same compiled front door as `new`: the wasm/artifact tier
        // was running the walker because `with_analysis` set
        // `vm_front_door: shared.is_none()`.
        let grammar = GrammarBuilder::new().rule("root", re("[kl]+")).build();
        let input = "kl".repeat(5000); // 10,000 bytes, above the threshold
        let analysis = std::sync::Arc::new(
            crate::portable::parser_analysis::ParserAnalysis::compute(&grammar),
        );

        let mut walker_arena = AstArena::new();
        let walk = PortableParser::new_reference(&grammar, &input, &mut walker_arena)
            .parse_with_end_pos()
            .expect("the reference walker parses");

        let mut arena = AstArena::new();
        let mut parser = PortableParser::with_analysis(&grammar, &input, &mut arena, &analysis);
        assert!(parser.vm_front_door_eligible());
        let front = parser
            .parse_with_end_pos()
            .expect("the artifact lane's front door parses");
        assert_eq!(front.end_pos, input.len());
        assert_eq!(front.end_pos, walk.end_pos);
        assert_eq!(
            materialize(&front.value, &arena, &input),
            materialize(&walk.value, &walker_arena, &input)
        );
        assert!(
            cached_program_ready(&grammar),
            "the with_analysis parse compiled the front-door program"
        );

        // And the artifact lane's constructor still falls back to the walker
        // whenever a walker-configured surface is installed (e.g. a call
        // depth budget), preserving the pre-rs#1176 contract.
        let mut budgeted_arena = AstArena::new();
        let mut budgeted =
            PortableParser::with_analysis(&grammar, &input, &mut budgeted_arena, &analysis);
        budgeted.set_max_call_depth(64);
        assert!(!budgeted.vm_front_door_eligible());
    }

    #[test]
    fn the_ruby_calc_grammar_small_after_warm_up() {
        // The exact serialized calculator grammar from the ruby spec
        // (spec/performance_spec.rb, `Serialized by Parsanol::Native.serialize_grammar`).
        // The 1.8.28 ruby ride hit `leaf span underflow` on the small
        // inputs once the warm-up front door (rs#1100) served them.
        let json = r#"{"atoms":[{"Entity":{"atom":30}},{"Entity":{"atom":20}},{"Entity":{"atom":10}},{"Entity":{"atom":4}},{"Re":{"pattern":"[0-9]"}},{"Repetition":{"atom":3,"min":1,"max":null,"tag":"Repetition"}},{"Named":{"name":"i","atom":5}},{"Entity":{"atom":9}},{"Re":{"pattern":"[ ]"}},{"Repetition":{"atom":8,"min":0,"max":null,"tag":"Repetition"}},{"Sequence":{"atoms":[6,7]}},{"Named":{"name":"l","atom":2}},{"Entity":{"atom":15}},{"Re":{"pattern":"[*/]"}},{"Named":{"name":"o","atom":13}},{"Sequence":{"atoms":[14,7]}},{"Named":{"name":"r","atom":2}},{"Sequence":{"atoms":[12,16]}},{"Repetition":{"atom":17,"min":1,"max":null,"tag":"Repetition"}},{"Sequence":{"atoms":[11,18]}},{"Alternative":{"atoms":[19,2]}},{"Named":{"name":"l","atom":1}},{"Entity":{"atom":25}},{"Re":{"pattern":"[+-]"}},{"Named":{"name":"o","atom":23}},{"Sequence":{"atoms":[24,7]}},{"Named":{"name":"r","atom":1}},{"Sequence":{"atoms":[22,26]}},{"Repetition":{"atom":27,"min":1,"max":null,"tag":"Repetition"}},{"Sequence":{"atoms":[21,28]}},{"Alternative":{"atoms":[29,1]}}],"root":0}"#;
        let grammar: Grammar = serde_json::from_str(json).expect("the ruby grammar json loads");

        // rs#1100 warm-up: the benchmark-style loop of small parses of the
        // same grammar accumulates VM_WARM_UP_BYTES (32 KiB) and the next
        // parse compiles the program and runs the VM on that small input.
        let small = "1 + 2 * 3 + 4 * 5";
        let mut compiled_at = None;
        for i in 0..2600 {
            let mut arena = AstArena::new();
            let parsed = PortableParser::new(&grammar, small, &mut arena).parse_with_end_pos();
            if let Err(e) = parsed {
                panic!("parse {i} failed: {e:?}");
            }
            if compiled_at.is_none() && cached_program_ready(&grammar) {
                compiled_at = Some(i);
            }
        }
        assert!(
            compiled_at.is_some(),
            "the warm-up compiled within the loop"
        );
        for input in ["1 + 2", "1 * 2 + 3", "10 + 20 * 30", "1+2+3+4+5"] {
            let mut walker_arena = AstArena::new();
            let walk = PortableParser::new_reference(&grammar, input, &mut walker_arena)
                .parse_with_end_pos()
                .expect("the walker parses");
            let mut arena = AstArena::new();
            let front = PortableParser::new(&grammar, input, &mut arena)
                .parse_with_end_pos()
                .expect("the warm front door parses");
            assert_eq!(front.end_pos, walk.end_pos);
            // The bridge shape: a `1*class` repetition fuses to one span
            // on the VM while the walker keeps the per-char tagged array;
            // `collapse_ast` joins both (the shape every bridge delivers).
            let front_tree = crate::ffi::shared::collapse_ast(&front.value, &mut arena);
            let walk_tree = crate::ffi::shared::collapse_ast(&walk.value, &mut walker_arena);
            assert_eq!(
                materialize(&front_tree, &arena, input),
                materialize(&walk_tree, &walker_arena, input),
                "the tree diverged for {input:?}"
            );
        }
    }

    #[test]
    fn a_capture_loop_keeps_its_tree_across_the_warm_up() {
        let grammar = GrammarBuilder::new()
            .rule(
                "root",
                dynamic(ref_("item").repeat(1, None).label("subpart")),
            )
            .rule(
                "item",
                seq(vec![
                    dynamic(str("-")),
                    dynamic(re("[0-9]").repeat(1, None).label("subpart_number")),
                ]),
            )
            .build();
        let input = "-01-2".repeat(200);
        let collapsed_tree = || {
            let mut arena = AstArena::new();
            let parsed = PortableParser::new(&grammar, &input, &mut arena)
                .parse_with_end_pos()
                .expect("the input parses");
            let tree = crate::ffi::shared::collapse_ast(&parsed.value, &mut arena);
            materialize(&tree, &arena, &input)
        };
        assert!(!cached_program_ready(&grammar));
        let cold_tree = collapsed_tree();
        let parses_to_warm_up = (0..1024)
            .position(|_| {
                collapsed_tree();
                cached_program_ready(&grammar)
            })
            .expect("the warm-up compiles the program");
        assert!(parses_to_warm_up > 0);
        assert_eq!(collapsed_tree(), cold_tree);
    }

    /// Warm the front door for `grammar` (the cached program a 32 KiB
    /// warm-up installs) and check every input against the reference
    /// walker: acceptance, end position, and the tree.
    fn assert_warm_matches_the_walker(grammar: &Grammar, inputs: &[&str]) {
        let _program = cached_vm_program(grammar).expect("the grammar compiles");
        for &input in inputs {
            let mut walker_arena = AstArena::new();
            let walk = PortableParser::new_reference(grammar, input, &mut walker_arena)
                .parse_with_end_pos();
            let mut arena = AstArena::new();
            let front = PortableParser::new(grammar, input, &mut arena).parse_with_end_pos();
            match (&walk, &front) {
                (Ok(w), Ok(f)) => {
                    assert_eq!(f.end_pos, w.end_pos, "end_pos diverged for {input:?}");
                    // The bridge shape (class runs collapse to one span
                    // on both engines, like the #1157 warm-up test).
                    let f_tree = crate::ffi::shared::collapse_ast(&f.value, &mut arena);
                    let w_tree = crate::ffi::shared::collapse_ast(&w.value, &mut walker_arena);
                    assert_eq!(
                        materialize(&f_tree, &arena, input),
                        materialize(&w_tree, &walker_arena, input),
                        "the warm tree diverged for {input:?}"
                    );
                    if cached_program_ready(grammar) {
                        let mut gate_arena = AstArena::new();
                        assert!(
                            run_vm_front_door(grammar, input, &mut gate_arena).is_some(),
                            "the warm VM must serve the accepted input {input:?}"
                        );
                    }
                }
                (Err(_), Err(_)) => {}
                (w, f) => panic!(
                    "acceptance diverged for {input:?}: walker={:?} front={:?}",
                    w.as_ref().map(|r| r.end_pos).map_err(|e| format!("{e:?}")),
                    f.as_ref().map(|r| r.end_pos).map_err(|e| format!("{e:?}"))
                ),
            }
        }
    }

    #[test]
    fn the_lr_loop_rewind_matches_the_walker_across_the_warm_up() {
        // rs#1198 defect 1: `[1*("-" digit) as s] rest` on `-1-2-x` —
        // the walker rewinds the failed `-x` iteration; the LR lane
        // used to drop s and give rest the whole input.
        let grammar = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(
                        seq(vec![dynamic(str("-")), dynamic(re("[0-9]"))])
                            .repeat(1, None)
                            .label("s")
                            .optional(),
                    ),
                    dynamic(re("[a-z0-9-]").repeat(1, None).label("rest")),
                ]),
            )
            .build();
        assert_warm_matches_the_walker(&grammar, &["-1-2-x", "-x", "-1-2", "x", ""]);
    }

    #[test]
    fn bounded_lr_loops_keep_their_mandatory_iterations_across_the_warm_up() {
        // rs#1198 defect 2: `"x" 2*2item ";"` — the bounded lowering
        // dropped the mandatory copies (`x;` accepted, `x-1-2;`
        // refused). The warm VM must refuse `x;` and accept `x-1-2;`.
        let grammar = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(str("x")),
                    dynamic(ref_("item").repeat(2, Some(2))),
                    dynamic(str(";")),
                ])
                .label("closed"),
            )
            .rule(
                "item",
                seq(vec![dynamic(str("-")), dynamic(re("[0-9]").label("n"))]),
            )
            .build();
        assert_warm_matches_the_walker(&grammar, &["x;", "x-1;", "x-1-2;", "x-1-2-3;"]);
    }

    #[test]
    fn nested_lr_loops_keep_every_iteration_across_the_warm_up() {
        // rs#1198 defect 3: `"x" 2*(2*item / "a") ";"` on
        // `x-1-2a-3-4;` — the Repetition fold read the first `Rep`
        // as the tail and kept only the `-1-2` captures.
        let grammar = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(str("x")),
                    dynamic(
                        crate::portable::parser_dsl::choice(vec![
                            dynamic(ref_("item").repeat(2, None)),
                            dynamic(str("a")),
                        ])
                        .repeat(2, None),
                    ),
                    dynamic(str(";")),
                ])
                .label("closed"),
            )
            .rule(
                "item",
                seq(vec![dynamic(str("-")), dynamic(re("[0-9]").label("n"))]),
            )
            .build();
        assert_warm_matches_the_walker(
            &grammar,
            &["x-1-2a-3-4;", "x-1-2;", "x-1-2a;", "x-1-2a-3;", "x;"],
        );
    }

    #[test]
    fn a_reused_lr_loop_keeps_its_memo_entry_across_the_warm_up() {
        // rs#1198 defect 4: `R = 2*item` — the second R resolved to the
        // 0+-iteration tail (`x12.;` and `x12.3;` accepted). Check
        // both the capturing loop of the report (classic lowering) and
        // the atomic loop that still builds the LR table.
        let item = || {
            dynamic(seq(vec![
                dynamic(str("-")),
                dynamic(re("[0-9]").label("n")),
            ]))
        };
        let reused = |r_body: crate::portable::parser_dsl::ErasedParslet,
                      item_rule: crate::portable::parser_dsl::ErasedParslet| {
            GrammarBuilder::new()
                .rule(
                    "root",
                    seq(vec![
                        dynamic(str("x")),
                        dynamic(ref_("R")),
                        dynamic(str(".")),
                        dynamic(ref_("R")),
                        dynamic(str(";")),
                    ])
                    .label("closed"),
                )
                .rule("R", r_body)
                .rule("item", item_rule)
                .build()
        };
        let capturing = reused(dynamic(ref_("item").repeat(2, None)), item());
        assert_warm_matches_the_walker(
            &capturing,
            &["x-1-2.;", "x-1-2.-3;", "x-1-2.-3-4;", "x-1-2.-3-4-5;"],
        );
        let atomic = reused(dynamic(re("[0-9]").repeat(2, None)), item());
        assert_warm_matches_the_walker(&atomic, &["x12.;", "x12.3;", "x12.34;", "x1.23;"]);
    }

    /// rs#1211: the loop-tail `Attempt` across the warm front door for
    /// the shapes beyond the four rs#1198 repros — a Unicode `Ranges`
    /// loop (the fallible lead-byte codepoint check), the zero-or-more
    /// structured loop, a bounded structured loop, and a multi-byte
    /// literal body. Each grammar rides the LR lane in the warm program
    /// (`LrRun`) and matches the reference walker.
    #[test]
    fn ranges_and_structured_lr_loops_rewind_across_the_warm_up() {
        let lr_runs = |grammar: &Grammar| {
            let program = cached_vm_program(grammar).expect("the grammar compiles");
            program
                .instructions()
                .iter()
                .filter(|i| matches!(i, crate::portable::bytecode::Instruction::LrRun { .. }))
                .count()
        };

        let ranges = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(re("[α-ω]").repeat(1, None).label("run")),
                    dynamic(str("Ω")),
                ]),
            )
            .build();
        assert_warm_matches_the_walker(&ranges, &["αΩ", "Ω", "αβγΩ", "αβ", "Ωα"]);
        assert!(lr_runs(&ranges) >= 1, "the Ranges loop rides LrRun");

        let ranges_star = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(re("[α-ω]").repeat(0, None)),
                    dynamic(str("Ω")),
                ])
                .label("run"),
            )
            .build();
        assert_warm_matches_the_walker(&ranges_star, &["Ω", "αΩ", "αβγΩ", "Ωα", "aΩ"]);
        assert!(lr_runs(&ranges_star) >= 1, "the 0* Ranges loop rides LrRun");

        let structured_star = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(
                        seq(vec![dynamic(str("-")), dynamic(re("[0-9]"))])
                            .repeat(0, None)
                            .label("s"),
                    ),
                    dynamic(re("[a-z0-9-]").repeat(1, None).label("rest")),
                ]),
            )
            .build();
        assert_warm_matches_the_walker(&structured_star, &["-1-2-x", "-x", "-1-2", "x", ""]);
        assert!(
            lr_runs(&structured_star) >= 2,
            "both named rules (the 0* structured loop and rest) ride LrRun"
        );

        let bounded = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(str("x")),
                    dynamic(ref_("item").repeat(2, Some(4))),
                    dynamic(str(";")),
                ])
                .label("closed"),
            )
            .rule(
                "item",
                seq(vec![dynamic(str("-")), dynamic(re("[0-9]").label("n"))]),
            )
            .build();
        assert_warm_matches_the_walker(
            &bounded,
            &[
                "x-1-2-3-4;",
                "x-1-2-3-4-5;",
                "x-1-2-3;",
                "x-1-2-x;",
                "x-1-2-3-x;",
                "x-1;",
                "x;",
            ],
        );
        assert!(
            lr_runs(&bounded) >= 1,
            "the bounded structured loop rides LrRun"
        );

        let literal = GrammarBuilder::new()
            .rule(
                "root",
                seq(vec![
                    dynamic(str("ab").repeat(1, None).label("run")),
                    dynamic(str("a")),
                ]),
            )
            .build();
        assert_warm_matches_the_walker(&literal, &["aba", "ababa", "ab", "abx", "a"]);
        assert!(
            lr_runs(&literal) >= 1,
            "the multi-byte body loop rides LrRun"
        );
    }
}
