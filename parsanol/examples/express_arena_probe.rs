//! The EXPRESS arena probe, standalone (rs#1134): builds the embedded
//! expressir grammar from its `.parg` assets (the same construction as
//! `expressir::grammar()`), then reports the walker's and the bytecode
//! VM's arena footprint and parse time on one schema.
//!
//! Usage: `express_arena_probe <assets_dir> <file.exp> [rounds] [vm-only]`

use std::collections::HashSet;
use std::time::Instant;

use parsanol::portable::{compile_bytecode, parse_with_vm, to_parslet_compatible};
use parsanol::portable::{AstArena, AstNode, Grammar, PortableParser};

fn build_grammar(assets: &str) -> Grammar {
    use parsanol::parg::frontend;
    let read = |name: &str| std::fs::read_to_string(format!("{assets}/{name}")).expect("asset");
    let main = read("express-grammar.parg");
    let mut parsed = frontend::parser::parse_grammar(&main).expect("express grammar parses");
    let sources = std::collections::BTreeMap::from([
        (
            "express_keywords".to_string(),
            read("express_keywords.parg"),
        ),
        (
            "express_operators".to_string(),
            read("express_operators.parg"),
        ),
        ("express_remarks".to_string(), read("express_remarks.parg")),
        (
            "express_literals".to_string(),
            read("express_literals.parg"),
        ),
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

#[derive(Default)]
struct TreeStats {
    live_arr_slots: usize,
    live_hash_slots: usize,
    arr_nodes: usize,
    arr_seq: usize,
    arr_rep: usize,
    arr_maybe: usize,
    arr_untagged: usize,
    arr_items: usize,
    hash_nodes: usize,
    hash_single: usize,
    array_in_hash: usize,
    input_refs: usize,
    string_refs: usize,
    other: usize,
    max_depth: usize,
}

fn walk_stats(a: &AstArena, root: &AstNode) -> TreeStats {
    let mut st = TreeStats::default();
    let mut seen_a: HashSet<u32> = HashSet::new();
    let mut seen_h: HashSet<u32> = HashSet::new();
    // (node, depth)
    let mut stack: Vec<(AstNode, usize)> = vec![(root.clone(), 0)];
    while let Some((node, depth)) = stack.pop() {
        if depth > st.max_depth {
            st.max_depth = depth;
        }
        match node {
            AstNode::InputRef { .. } => st.input_refs += 1,
            AstNode::StringRef { .. } => st.string_refs += 1,
            AstNode::Array { pool_index, length } => {
                if !seen_a.insert(pool_index) {
                    continue;
                }
                st.arr_nodes += 1;
                st.live_arr_slots += length as usize;
                let items = a.get_array(pool_index as usize, length as usize);
                st.arr_items += items.len();
                let tag = items.first().and_then(|n| match n {
                    AstNode::StringRef { pool_index } => {
                        Some(a.get_string(*pool_index as usize).to_string())
                    }
                    _ => None,
                });
                match tag.as_deref() {
                    Some(":sequence") => st.arr_seq += 1,
                    Some(":repetition") => st.arr_rep += 1,
                    Some(":maybe") => st.arr_maybe += 1,
                    _ => st.arr_untagged += 1,
                }
                for it in items.into_iter().rev() {
                    stack.push((it, depth + 1));
                }
            }
            AstNode::Hash { pool_index, length } => {
                if !seen_h.insert(pool_index) {
                    continue;
                }
                st.hash_nodes += 1;
                st.live_hash_slots += length as usize;
                if length == 1 {
                    st.hash_single += 1;
                }
                let pairs = a.get_hash_items(pool_index as usize, length as usize);
                for (_k, v) in pairs.into_iter().rev() {
                    if matches!(v, AstNode::Array { .. }) {
                        st.array_in_hash += 1;
                    }
                    stack.push((v, depth + 1));
                }
            }
            _ => st.other += 1,
        }
    }
    st
}

fn report(name: &str, a: &AstArena, root: &AstNode, input: usize) {
    let (arr, hash, strs, strdata) = a.pool_stats();
    let mem = a.memory_usage();
    println!(
        "{name}: mem={mem}B ({:.1}x input) arr={arr}/cap{} hash={hash}/cap{} str={strs} strdata={strdata}",
        mem as f64 / input as f64,
        a.capacity(),
        a.hash_capacity(),
    );
    let st = walk_stats(a, root);
    println!(
        "    live: arr_slots={} hash_slots={} | arr_nodes={} seq={} rep={} maybe={} untagged={} items={} | hash_nodes={} single={} array_in_hash={} | inref={} sref={} other={} depth={}",
        st.live_arr_slots, st.live_hash_slots, st.arr_nodes, st.arr_seq, st.arr_rep,
        st.arr_maybe, st.arr_untagged, st.arr_items, st.hash_nodes, st.hash_single,
        st.array_in_hash, st.input_refs, st.string_refs, st.other, st.max_depth
    );
}

fn report_compacted(name: &str, a: &mut AstArena, root: &mut AstNode, input: usize) {
    let t = Instant::now();
    let ok = a.compact(std::slice::from_mut(root)).is_some();
    let dt = t.elapsed().as_secs_f64();
    let (arr, hash, strs, strdata) = a.pool_stats();
    let mem = a.memory_usage();
    println!(
        "{name} compacted({ok},{dt:.4}s): mem={mem}B ({:.1}x input) arr={arr}/cap{} hash={hash}/cap{} str={strs} strdata={strdata}",
        mem as f64 / input as f64,
        a.capacity(),
        a.hash_capacity(),
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let assets = args
        .next()
        .expect("usage: express_arena_probe <assets_dir> <file.exp> [rounds]");
    let path = args
        .next()
        .expect("usage: express_arena_probe <assets_dir> <file.exp> [rounds]");
    let rounds: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let vm_only = args.next().is_some_and(|s| s == "vm-only");
    let source = std::fs::read_to_string(&path).expect("read input");

    let grammar = build_grammar(&assets);
    let program = compile_bytecode(grammar.clone()).expect("bytecode compile");
    let n = source.len();

    for round in 0..rounds {
        if !vm_only {
            let mut wa = AstArena::for_input(n);
            wa.set_input(source.clone());
            let t0 = Instant::now();
            let mut parser = PortableParser::new(&grammar, &source, &mut wa);
            let mut raw = parser.parse().expect("walker parse");
            let walk_t = t0.elapsed().as_secs_f64();
            report(
                &format!("r{round} walker raw  ({walk_t:.4}s)"),
                &wa,
                &raw,
                n,
            );
            let t1 = Instant::now();
            let mut norm = to_parslet_compatible(&raw, &mut wa, &source);
            let norm_t = t1.elapsed().as_secs_f64();
            report(
                &format!("r{round} walker norm ({norm_t:.4}s)"),
                &wa,
                &norm,
                n,
            );
            report_compacted(&format!("r{round} walker raw "), &mut wa, &mut raw, n);
            let _ = &mut norm;
        }

        let mut va = AstArena::for_input(n);
        va.set_input(source.clone());
        let t1 = Instant::now();
        let mut res = parse_with_vm(&program, &source, &mut va).expect("vm parse");
        let vm_t = t1.elapsed().as_secs_f64();
        report(
            &format!("r{round} vm raw       ({vm_t:.4}s)"),
            &va,
            &res.value,
            n,
        );
        let t2 = Instant::now();
        let mut norm = to_parslet_compatible(&res.value, &mut va, &source);
        let norm_t = t2.elapsed().as_secs_f64();
        report(
            &format!("r{round} vm norm      ({norm_t:.4}s)"),
            &va,
            &norm,
            n,
        );
        report_compacted(&format!("r{round} vm raw "), &mut va, &mut res.value, n);
        let _ = &mut norm;
    }
}
