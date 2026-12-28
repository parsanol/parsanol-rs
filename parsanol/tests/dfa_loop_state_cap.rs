//! parsanol-ruby#668: a bounded repetition (`1*5(...)`) referenced inside
//! an unbounded repetition made the loop-DFA subset construction spin: the
//! per-byte move step scanned every NFA byte edge for every DFA state
//! (O(states * 256 * edges) on a 16,628-node NFA). The determinizer now
//! builds a (from, byte) -> to lookup once and caps the subset set at
//! MAX_DFA_STATES (1024).
//!
//! rs#1122: the same body ends with the bounded envelope `1*5(word)`.
//! Its optional copies keep the iteration-accept state growable past the
//! first accept — the dirty-accept law refuses the table and the classic
//! path serves the grammar (the routed table lost the last word of
//! `ax.yz::` and hit the leaf-span underflow on longer inputs).

use parsanol::portable::bytecode::{compile_bytecode, parse_with_vm, Program};
use parsanol::portable::grammar::Grammar;
use parsanol::portable::transform::{ast_to_value, Value};
use parsanol::portable::{to_parslet_compatible, AstArena, PortableParser};

const GRAMMAR_668: &str = r#"{"atoms":[{"Entity":{"atom":13}},{"Entity":{"atom":4}},{"Re":{"pattern":"[\\x41-\\x5a]"}},{"Re":{"pattern":"[\\x61-\\x7a]"}},{"Alternative":{"atoms":[2,3]}},{"Named":{"name":"c_letter","atom":1}},{"Entity":{"atom":10}},{"Re":{"pattern":"[\\p{L}]"}},{"Re":{"pattern":"[\\p{N}]"}},{"Str":{"pattern":"_"}},{"Alternative":{"atoms":[7,8,9]}},{"Named":{"name":"word","atom":6}},{"Repetition":{"atom":11,"min":1,"max":5,"tag":"Repetition"}},{"Sequence":{"atoms":[5,12]}},{"Str":{"pattern":"."}},{"Entity":{"atom":13}},{"Sequence":{"atoms":[14,15]}},{"Repetition":{"atom":16,"min":0,"max":null,"tag":"Repetition"}},{"Str":{"pattern":"::"}},{"Sequence":{"atoms":[0,17,18]}}],"root":19}"#;

fn walker_shape(grammar: &Grammar, input: &str) -> Option<Value> {
    let mut arena = AstArena::for_input(input.len().max(1 << 16));
    let raw = PortableParser::new_reference(grammar, input, &mut arena)
        .parse()
        .ok()?;
    let shaped = to_parslet_compatible(&raw, &mut arena, input);
    Some(ast_to_value(&shaped, &arena, input))
}

fn vm_shape(program: &Program, input: &str) -> Option<Value> {
    let mut arena = AstArena::for_input(input.len().max(1 << 16));
    let raw = parse_with_vm(program, input, &mut arena).ok()?;
    let shaped = to_parslet_compatible(&raw.value, &mut arena, input);
    Some(ast_to_value(&shaped, &arena, input))
}

#[test]
fn bounded_repeat_inside_unbounded_repeat_does_not_blow_up_the_loop_dfa() {
    let grammar = Grammar::from_json(GRAMMAR_668).expect("grammar json");
    let started = std::time::Instant::now();
    let program = compile_bytecode(grammar.clone()).expect("the classic path still compiles");
    assert!(
        started.elapsed().as_secs() < 30,
        "compile must not spin in determinize_marked: took {:?}",
        started.elapsed()
    );
    // The subset construction is still bounded by MAX_DFA_STATES; the
    // dirty-accept law (rs#1122) then refuses the table — the loop body
    // ends with the bounded envelope `1*5(word)`.
    assert!(
        !program.has_iteration_accept_tables(),
        "the trailing bounded envelope's loop must be refused (dirty-accept law)"
    );
    // The classic path is the walker's: the body's word tail is greedily
    // consumed inside the iteration (the routed table lost the last word
    // of `ax.yz::` and hit the leaf-span underflow on longer inputs).
    for input in ["ax::", "axy::", "axyzuv::", "ax.yz::", "ax.yz.uv::"] {
        let walker = walker_shape(&grammar, input);
        assert!(walker.is_some(), "the walker parses {input:?}");
        assert_eq!(
            walker,
            vm_shape(&program, input),
            "the classic path agrees with the walker for {input:?}"
        );
    }
}
