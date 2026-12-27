//! The interpreter tier's compiled front door (rs#1081).
//!
//! A static grammar's first large parse compiles the bytecode program the
//! VM runs, once, memoized by grammar content; every later parse of an
//! equal grammar runs the VM. The tree-walker stops being a parallel slow
//! tier at this size: it is the front door (small inputs, dynamic/state
//! atoms, VM refusals) and the fallback.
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

/// Inputs at or above this size try the compiled VM first — the same
/// threshold as the ruby ffi tier's `VM_INPUT_THRESHOLD` (8 KiB): below
/// it the walker's setup cost is the smaller one.
pub(crate) const VM_FRONT_DOOR_THRESHOLD: usize = 8 * 1024;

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
}

const FRONT_DOOR_CACHE_CAP: usize = 16;

fn front_door() -> &'static Mutex<FrontDoor> {
    static FRONT_DOOR: OnceLock<Mutex<FrontDoor>> = OnceLock::new();
    FRONT_DOOR.get_or_init(|| {
        Mutex::new(FrontDoor {
            programs: HashMap::new(),
            sticky_off: HashSet::new(),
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
        )
    })
}

/// Content fingerprint of the grammar (all atoms + root): the cache key
/// for a compiled program. `Grammar` and `Atom` derive `Hash` for this.
fn grammar_fingerprint(grammar: &Grammar) -> u64 {
    let mut hasher = ahash::AHasher::default();
    grammar.hash(&mut hasher);
    hasher.finish()
}

/// The compiled program for a grammar, compiling on first use. `None`
/// when the grammar is ineligible (non-static), the compiler declined
/// it, or a previous parse tripped the backtrack budget (sticky-off).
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
    // Compile outside the lock and on this thread's parser stack: the
    // caller reaches here inside `on_parser_stack`, whose worker thread
    // carries the large parser stack a deep grammar's compile needs.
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
pub(crate) fn run_vm_front_door(
    grammar: &Grammar,
    input: &str,
    arena: &mut crate::portable::arena::AstArena,
) -> Option<crate::portable::ast::ParseResult> {
    let program = cached_vm_program(grammar)?;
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
    use crate::portable::parser_dsl::{re, GrammarBuilder};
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
        let grammar = ab_grammar();
        let small = "abab";
        let mut arena = AstArena::new();
        assert!(!PortableParser::new(&grammar, small, &mut arena).vm_front_door_eligible());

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
}
