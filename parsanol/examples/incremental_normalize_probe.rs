//! The incremental normalize probe (parsanol-rs#1169): the edit-aware
//! `VmSession` plus its normalized-subtree cache over the embedded
//! EXPRESS grammar, on one schema.
//!
//! Builds the same grammar construction as `expressir::grammar()` from
//! the `.parg` assets and checks the incrementally normalized tree
//! against a fresh full parse + `to_parslet_compatible` after edits.
//!
//! Usage:
//!   incremental_normalize_probe <assets_dir> <file.exp> [scenarios]
//!
//! Timings are process CPU time (load-immune on a shared host).

use std::time::Instant;

use parsanol::portable::{compile_bytecode, parse_with_vm, to_parslet_compatible, AstArena};
use parsanol::portable::{AstNode, Grammar};
use parsanol::{Edit, VmSession};

#[cfg(unix)]
mod cpu {
    use std::ffi::c_int;

    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }

    extern "C" {
        fn clock_gettime(clk: c_int, tp: *mut Timespec) -> c_int;
    }

    pub fn cpu_secs() -> f64 {
        let mut ts = Timespec { sec: 0, nsec: 0 };
        #[cfg(target_os = "macos")]
        const CLK: c_int = 12;
        #[cfg(not(target_os = "macos"))]
        const CLK: c_int = 2;
        unsafe {
            clock_gettime(CLK, &mut ts);
        }
        ts.sec as f64 + ts.nsec as f64 / 1e9
    }
}

#[cfg(not(unix))]
mod cpu {
    use std::sync::OnceLock;
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();

    /// Non-unix hosts have no `clock_gettime` here: the probe falls back
    /// to a monotonic wall clock, so differences remain valid timings.
    pub fn cpu_secs() -> f64 {
        START.get_or_init(Instant::now).elapsed().as_secs_f64()
    }
}

fn cpu_secs() -> f64 {
    cpu::cpu_secs()
}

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

/// Canonical tree text over resolved arena reads (values + shapes +
/// slice text; pool indices are not part of tree equality).
fn materialize(node: &AstNode, arena: &AstArena, input: &str) -> String {
    let mut out = String::new();
    materialize_into(node, arena, input, &mut out);
    out
}

fn materialize_into(node: &AstNode, arena: &AstArena, input: &str, out: &mut String) {
    use std::fmt::Write as _;
    match node {
        AstNode::Nil => out.push_str("nil;"),
        AstNode::Bool(b) => {
            let _ = write!(out, "b:{b};");
        }
        AstNode::Int(i) => {
            let _ = write!(out, "i:{i};");
        }
        AstNode::Float(f) => {
            let _ = write!(out, "f:{f};");
        }
        AstNode::StringRef { pool_index } => {
            let _ = write!(out, "s:{:?};", arena.get_string(*pool_index as usize));
        }
        AstNode::InputRef { offset, length } => {
            let end = *offset as usize + *length as usize;
            let _ = write!(out, "in:{:?};", &input[*offset as usize..end]);
        }
        AstNode::Array { pool_index, length } => {
            let _ = write!(out, "[{}(", length);
            for child in arena.get_array(*pool_index as usize, *length as usize) {
                materialize_into(&child, arena, input, out);
            }
            out.push_str(")];");
        }
        AstNode::Hash { pool_index, length } => {
            out.push('{');
            for (k, v) in arena.get_hash_items(*pool_index as usize, *length as usize) {
                let _ = write!(out, "{k:?}->");
                materialize_into(&v, arena, input, out);
            }
            out.push_str("};");
        }
        other => {
            let _ = write!(out, "other:{other:?};");
        }
    }
}

/// Fresh full parse + `to_parslet_compatible` materialized (the parity
/// reference).
fn reference(program: &parsanol::portable::Program, input: &str) -> String {
    let mut arena = AstArena::for_input(input.len());
    arena.set_input(input.to_string());
    let result = parse_with_vm(program, input, &mut arena).expect("reference parse");
    assert_eq!(result.end_pos, input.len(), "reference short match");
    let root = to_parslet_compatible(&result.value, &mut arena, input);
    materialize(&root, &arena, input)
}

fn apply(text: &str, offset: usize, old_len: usize, replacement: &str) -> String {
    let mut next = String::with_capacity(text.len() + replacement.len());
    next.push_str(&text[..offset]);
    next.push_str(replacement);
    next.push_str(&text[offset + old_len..]);
    next
}

fn main() {
    let mut args = std::env::args().skip(1);
    let assets = args.next().expect("usage: <assets_dir> <file.exp>");
    let path = args.next().expect("usage: <assets_dir> <file.exp>");
    let source = std::fs::read_to_string(&path).expect("read schema");
    println!("file: {path} ({} bytes)", source.len());

    let t = Instant::now();
    let grammar = build_grammar(&assets);
    let program = compile_bytecode(grammar).expect("compile");
    println!(
        "build grammar + compile_bytecode: {:.2} s",
        t.elapsed().as_secs_f64()
    );

    // Reference full parse + normalize (best of 3, process CPU).
    let mut best_full = f64::MAX;
    for _ in 0..3 {
        let t = cpu_secs();
        let ref_tree = reference(&program, &source);
        std::hint::black_box(ref_tree.len());
        best_full = best_full.min(cpu_secs() - t);
    }
    println!("full parse+normalize (fresh): {:8.2} ms", best_full * 1e3);

    // Cold open.
    let mut session = VmSession::new(program.clone());
    let t = cpu_secs();
    let r = session.parse(&source).expect("cold parse");
    let parse_ms = (cpu_secs() - t) * 1e3;
    let t = cpu_secs();
    let root = session.normalize(&source).expect("cold normalize");
    let norm_ms = (cpu_secs() - t) * 1e3;
    let cold_norm_stats = session.normalize_stats();
    println!(
        "cold parse {parse_ms:.2} ms | cold normalize {norm_ms:.2} ms ({} misses, {} entries) | pools={:?}",
        cold_norm_stats.misses,
        cold_norm_stats.entries,
        session.arena().pool_lens()
    );
    std::hint::black_box(&r);
    let initial_tree = materialize(&root, session.arena(), &source);
    let _ = initial_tree.len();

    // Scenarios: (name, edits as (offset, old_len, replacement) against
    // the running text).
    let mid = source.len() / 2;
    let mid_line = source[..mid].rfind('\n').map(|i| i + 1).unwrap_or(mid);
    type EditSpec = (usize, usize, String);
    let mut scenarios: Vec<(&str, Vec<EditSpec>)> = Vec::new();
    scenarios.push((
        "insert comment at offset 0",
        vec![(0, 0, String::from("-- incremental note\n"))],
    ));
    scenarios.push((
        "insert comment at middle declaration boundary",
        vec![(mid_line, 0, String::from("-- middle edit comment\n"))],
    ));
    // Rename the first ENTITY identifier past the midpoint.
    {
        let ent = source[mid..].find("ENTITY").map(|i| mid + i).unwrap_or(mid);
        let name_start = source[ent..]
            .find(char::is_whitespace)
            .map(|i| ent + i)
            .unwrap_or(mid)
            + 1;
        let name_len = source[name_start..]
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(0);
        let old_name = &source[name_start..name_start + name_len];
        let new_name = format!("{old_name}_x");
        scenarios.push((
            "rename an entity in a middle declaration",
            vec![(name_start, name_len, new_name)],
        ));
    }
    // 20 repeated edits in one region.
    {
        let mut edits = Vec::new();
        let mut cur_pos = mid_line;
        for k in 0..20 {
            if k % 2 == 0 {
                let txt = format!("-- r{k}\n");
                edits.push((cur_pos, 0, txt.clone()));
                cur_pos += txt.len();
            } else {
                let len = format!("-- r{}\n", k - 1).len();
                edits.push((cur_pos - len, len, String::new()));
                cur_pos -= len;
            }
        }
        scenarios.push(("20 repeated edits in the same region", edits));
    }
    scenarios.push((
        "prepend + append comments",
        vec![
            (0, 0, String::from("-- head\n")),
            (
                source.len() + "-- head\n".len(),
                0,
                String::from("-- tail\n"),
            ),
        ],
    ));

    for (name, edits) in &scenarios {
        println!("\n== scenario: {name} ==");
        let mut session = VmSession::new(program.clone());
        let mut text = source.clone();
        session.parse(&text).expect("cold parse");
        session.normalize(&text).expect("cold normalize");
        let mut parse_ms_v = Vec::new();
        let mut norm_ms_v = Vec::new();
        let mut norm_misses = Vec::new();
        let mut norm_hits = Vec::new();
        let mut parity_ok = true;
        for (offset, old_len, replacement) in edits {
            let edit = Edit::replace(*offset, *old_len, replacement.len());
            let next = apply(&text, *offset, *old_len, replacement);
            let t = cpu_secs();
            session
                .parse_with_edit(&next, edit)
                .unwrap_or_else(|e| panic!("edit parse: {e:?}"));
            parse_ms_v.push((cpu_secs() - t) * 1e3);
            let t = cpu_secs();
            let root = session.normalize(&next).expect("edit normalize: no tree");
            norm_ms_v.push((cpu_secs() - t) * 1e3);
            let stats = session.normalize_stats();
            norm_misses.push(stats.misses);
            norm_hits.push(stats.hits);
            let got = materialize(&root, session.arena(), &next);
            let want = reference(&program, &next);
            if got != want {
                parity_ok = false;
                println!("  PARITY MISMATCH at edit {offset}/{old_len}");
            }
            text = next;
        }
        let best_parse = parse_ms_v.iter().cloned().fold(f64::MAX, f64::min);
        let best_norm = norm_ms_v.iter().cloned().fold(f64::MAX, f64::min);
        let avg_norm = norm_ms_v.iter().sum::<f64>() / norm_ms_v.len() as f64;
        println!(
            "  parse best {:.2} ms avg {:.2} | norm best {:.2} ms avg {:.2} | hits {:?} | misses {:?} | parity={}",
            best_parse,
            parse_ms_v.iter().sum::<f64>() / parse_ms_v.len() as f64,
            best_norm,
            avg_norm,
            norm_hits,
            norm_misses,
            parity_ok
        );
    }

    // Memory: 200 same-region edits, normalizing after each edit.
    {
        println!("\n== memory: 200 same-region edits (parse + incremental normalize) ==");
        let mut session = VmSession::new(program.clone());
        let mut text = source.clone();
        session.parse(&text).expect("cold parse");
        session.normalize(&text).expect("cold normalize");
        let base = session.arena().pool_lens();
        let anchor = mid_line;
        let mut repl_len = 0usize;
        let mut worst_edit_ms = f64::MIN;
        let mut total_ms = 0.0;
        for step in 0..200 {
            let repl = format!("-- {}{step}\n", "x".repeat(step % 7));
            let next = apply(&text, anchor, repl_len, &repl);
            let edit = Edit::replace(anchor, repl_len, repl.len());
            let t = cpu_secs();
            session.parse_with_edit(&next, edit).expect("edit");
            session.normalize(&next).expect("normalize");
            let ms = (cpu_secs() - t) * 1e3;
            worst_edit_ms = worst_edit_ms.max(ms);
            total_ms += ms;
            text = next;
            repl_len = repl.len();
            if step % 50 == 0 || step == 199 {
                let (a, h) = session.arena().pool_lens();
                println!(
                    "  step {:3}: pools={}+{}={} (+{} over cold) compactions={} cache={}",
                    step,
                    a,
                    h,
                    a + h,
                    (a + h) as i64 - (base.0 + base.1) as i64,
                    session.compactions(),
                    session.normalize_cache_len()
                );
            }
        }
        println!(
            "  total {total_ms:.1} ms, avg {:.2} ms/edit, worst {worst_edit_ms:.2} ms",
            total_ms / 200.0
        );
    }
}
