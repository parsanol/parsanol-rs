//! The EXPRESS arena probe, standalone (rs#1134): builds the embedded
//! expressir grammar from its `.parg` assets (the same construction as
//! `expressir::grammar()`), then reports the walker's and the bytecode
//! VM's arena footprint and parse time on one schema.
//!
//! Usage: `express_arena_probe <assets_dir> <file.exp> [rounds]`

use std::time::Instant;

use parsanol::portable::{compile_bytecode, parse_with_vm, to_parslet_compatible};
use parsanol::portable::{AstArena, Grammar, PortableParser};

fn build_grammar(assets: &str) -> Grammar {
    use parsanol::parg::frontend;
    let read = |name: &str| std::fs::read_to_string(format!("{assets}/{name}")).expect("asset");
    let main = read("express-grammar.parg");
    let mut parsed = frontend::parser::parse_grammar(&main).expect("express grammar parses");
    let sources = std::collections::BTreeMap::from([
        ("express_keywords".to_string(), read("express_keywords.parg")),
        ("express_operators".to_string(), read("express_operators.parg")),
        ("express_remarks".to_string(), read("express_remarks.parg")),
        ("express_literals".to_string(), read("express_literals.parg")),
    ]);
    frontend::imports::merge_sources(&mut parsed.document, &sources, &mut parsed.atomic_rules)
        .expect("express components merge");
    let tables = frontend::compile::Tables::default();
    let mut compiler =
        frontend::compile::compiler_for(&parsed.document, &tables, &parsed.atomic_rules)
            .expect("express compiler builds");
    compiler
        .compile_entry_grammar("syntax")
        .expect("express entry compiles")
}

fn main() {
    let mut args = std::env::args().skip(1);
    let assets = args.next().expect("usage: express_arena_probe <assets_dir> <file.exp> [rounds]");
    let path = args.next().expect("usage: express_arena_probe <assets_dir> <file.exp> [rounds]");
    let rounds: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let vm_only = args.next().is_some_and(|s| s == "vm-only");
    let source = std::fs::read_to_string(&path).expect("read input");

    let grammar = build_grammar(&assets);
    let program = compile_bytecode(grammar.clone()).expect("bytecode compile");

    for round in 0..rounds {
        let (walk_t, walk_mem, walk_norm_mem) = if vm_only {
            (0.0, 0, 0)
        } else {
            let mut wa = AstArena::for_input(source.len());
            wa.set_input(source.clone());
            let t0 = Instant::now();
            let mut parser = PortableParser::new(&grammar, &source, &mut wa);
            let raw = parser.parse().expect("walker parse");
            let walk_t = t0.elapsed().as_secs_f64();
            let walk_mem = wa.memory_usage();
            let _norm = to_parslet_compatible(&raw, &mut wa, &source);
            let walk_norm_mem = wa.memory_usage();
            (walk_t, walk_mem, walk_norm_mem)
        };

        let mut va = AstArena::for_input(source.len());
        va.set_input(source.clone());
        let t1 = Instant::now();
        let res = parse_with_vm(&program, &source, &mut va).expect("vm parse");
        let vm_t = t1.elapsed().as_secs_f64();
        let vm_mem = va.memory_usage();
        let (arr, hash) = va.pool_lens();
        let (vm_norm_mem, arr2, hash2) = if vm_only {
            (0, 0, 0)
        } else {
            let _norm = to_parslet_compatible(&res.value, &mut va, &source);
            let m = va.memory_usage();
            let (a, h) = va.pool_lens();
            (m, a, h)
        };

        println!(
            "round {round}: input={}B walker={walk_t:.3}s mem={walk_mem}B ({:.1}x) norm_mem={walk_norm_mem}B | vm={vm_t:.3}s mem={vm_mem}B ({:.1}x) arr={arr}/cap{} hash={hash} norm_mem={vm_norm_mem}B ({:.1}x) arr={arr2} hash={hash2}",
            source.len(),
            walk_mem as f64 / source.len() as f64,
            vm_mem as f64 / source.len() as f64,
            va.capacity(),
            vm_norm_mem as f64 / source.len() as f64,
        );
    }
}
