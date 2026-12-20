//! parsanol-ruby#668: a bounded repetition (`1*5(...)`) referenced inside
//! an unbounded repetition made the loop-DFA subset construction spin: the
//! per-byte move step scanned every NFA byte edge for every DFA state
//! (O(states * 256 * edges) on a 16,628-node NFA). The determinizer now
//! builds a (from, byte) -> to lookup once and caps the subset set at
//! MAX_DFA_STATES (1024).

use parsanol::portable::bytecode::compile_bytecode;
use parsanol::portable::grammar::Grammar;

const GRAMMAR_668: &str = r#"{"atoms":[{"Entity":{"atom":13}},{"Entity":{"atom":4}},{"Re":{"pattern":"[\\x41-\\x5a]"}},{"Re":{"pattern":"[\\x61-\\x7a]"}},{"Alternative":{"atoms":[2,3]}},{"Named":{"name":"c_letter","atom":1}},{"Entity":{"atom":10}},{"Re":{"pattern":"[\\p{L}]"}},{"Re":{"pattern":"[\\p{N}]"}},{"Str":{"pattern":"_"}},{"Alternative":{"atoms":[7,8,9]}},{"Named":{"name":"word","atom":6}},{"Repetition":{"atom":11,"min":1,"max":5,"tag":"Repetition"}},{"Sequence":{"atoms":[5,12]}},{"Str":{"pattern":"."}},{"Entity":{"atom":13}},{"Sequence":{"atoms":[14,15]}},{"Repetition":{"atom":16,"min":0,"max":null,"tag":"Repetition"}},{"Str":{"pattern":"::"}},{"Sequence":{"atoms":[0,17,18]}}],"root":19}"#;

#[test]
fn bounded_repeat_inside_unbounded_repeat_does_not_blow_up_the_loop_dfa() {
    let grammar = Grammar::from_json(GRAMMAR_668).expect("grammar json");
    let started = std::time::Instant::now();
    let program = compile_bytecode(grammar).expect("the classic path still compiles");
    assert!(
        started.elapsed().as_secs() < 30,
        "compile must not spin in determinize_marked: took {:?}",
        started.elapsed()
    );
    assert!(
        program.has_iteration_accept_tables(),
        "the loop DFA lane still engages (489 states, bounded)"
    );
}
