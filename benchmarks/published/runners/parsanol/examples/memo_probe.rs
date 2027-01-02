//! rs#1134 memo probe: VM memo stats + time over the JSON docs.
//!
//! Usage: `memo_probe <artifact.json> <entry> <doc>...`

use parsanol::portable::bytecode::vm::{BytecodeVM, VMConfig};
use parsanol::portable::bytecode::compile_bytecode;
use parsanol::portable::AstArena;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(args.len() >= 3, "usage: memo_probe <artifact> <entry> <doc>...");
    let text = std::fs::read_to_string(&args[0]).expect("artifact");
    let artifact = parsanol::PargArtifact::from_json(&text).expect("artifact loads");
    let grammar = artifact.grammar(&args[1]).expect("entry");
    let program = compile_bytecode(grammar.clone()).expect("compile");
    for path in &args[2..] {
        let input = std::fs::read_to_string(path).expect("doc");
        let mut arena = AstArena::for_input(input.len());
        let mut vm = BytecodeVM::new(&program, &input, &mut arena, VMConfig::default());
        vm.enable_profiling();
        let t = Instant::now();
        let r = vm.run().expect("vm parse");
        let dt = t.elapsed().as_secs_f64();
        let s = vm.memo_stats().unwrap();
        println!(
            "{}: bytes={} end={} time={:.3}s lookups={} hits={} misses={} stores={} skipped={} max={} final={} init_cap={} gated={} backtracks={}",
            path,
            input.len(),
            r.end_pos,
            dt,
            s.lookups,
            s.hits_success,
            s.misses,
            s.stores_success,
            s.stores_skipped,
            s.max_entries,
            s.final_entries,
            s.initial_capacity,
            s.gated_rules,
            vm.backtrack_count()
        );
    }
}
