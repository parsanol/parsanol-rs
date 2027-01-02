//! rs#1100 measurement harness: the interpreter's walker lanes, the
//! per-parse fixed costs, the cold compile, and the stateful lane.
//!
//! Usage:
//!   measure lanes <artifact.json> <entry> <corpus-dir> <rounds> [stateful]
//!   measure file <artifact.json> <entry> <input-file> <rounds>
//!   measure sweep <artifact.json> <entry> <seed-doc> <rounds>
//!   measure state <target-bytes> <rounds>
//!
//! `lanes`/`file` print one line per doc with the three lanes (VM,
//! interpreter front door, walker-only through `with_analysis` — `new`'s
//! walker semantics with the front door off), the construction fixed
//! costs, verifying byte-identical materialized trees. `stateful` wraps
//! the grammar root in `StateSeed`+`StateEq` (ineligible for the VM).
//! `sweep` slices the seed package-lock document into controlled sizes.
//! `state` builds a heredoc-style StatePush/StateShift grammar and its
//! static twin; `fail` and `budget` are the front-door fallback lanes.

use parsanol::portable::arena::AstArena;
use parsanol::portable::ast::AstNode;
use parsanol::portable::bytecode::compiler::compile as compile_bytecode;
use parsanol::portable::bytecode::parse_with_vm_diag;
use parsanol::portable::bytecode::Program;
use parsanol::portable::cache::DenseCache;
use parsanol::portable::grammar::{Atom, Grammar};
use parsanol::portable::parser::PortableParser;
use parsanol::portable::parser_analysis::ParserAnalysis;
use parsanol::portable::visitor::{walk, Visitor};
use parsanol::PargArtifact;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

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
    walk(
        root,
        arena,
        input,
        TreeMaterializer { out: String::new() },
    )
    .out
}

fn min_n<F: FnMut()>(rounds: u32, mut f: F) -> u128 {
    let mut best = u128::MAX;
    for _ in 0..rounds {
        let t = Instant::now();
        f();
        let ns = t.elapsed().as_nanos();
        if ns < best {
            best = ns;
        }
    }
    best
}

fn load(artifact_path: &str, entry: &str) -> Grammar {
    let artifact_text = std::fs::read_to_string(artifact_path).expect("artifact");
    let artifact = PargArtifact::from_json(&artifact_text).expect("artifact loads");
    artifact.grammar(entry).expect("the entry decodes")
}

/// Wrap a grammar's root in state atoms (the receipts harness's
/// counter/stack idiom): `StateSeed` installs a default, `StateEq`
/// asserts it zero-width, then the root runs.
fn make_stateful(grammar: &Grammar) -> Grammar {
    let mut g = grammar.clone();
    let eq = g.add_atom(Atom::StateEq {
        slot: "mode".to_string(),
        value: "go".to_string(),
    });
    let seq = g.add_atom(Atom::Sequence {
        atoms: vec![eq, g.root],
    });
    let mut defaults = std::collections::BTreeMap::new();
    defaults.insert(
        "mode".to_string(),
        parsanol::portable::grammar::StateDefaultValue::Text("go".to_string()),
    );
    g.root = g.add_atom(Atom::StateSeed {
        defaults,
        atom: seq,
    });
    g
}

fn fixed_costs(grammar: &Grammar, rounds: u32) {
    let clone_ns = min_n(rounds, || {
        let _ = std::hint::black_box(grammar.clone());
    });
    let compile_ns = min_n(rounds.min(3), || {
        let _ = std::hint::black_box(compile_bytecode(grammar.clone()));
    });
    let analysis_ns = min_n(rounds.max(5), || {
        let _ = std::hint::black_box(ParserAnalysis::compute(grammar));
    });
    println!(
        "FIXED atoms={} grammar_clone {clone_ns} cold_compile {compile_ns} parser_analysis {analysis_ns}",
        grammar.atoms.len()
    );
}

fn measure_doc(
    grammar: &Grammar,
    program: Option<&Program>,
    name: &str,
    input: &str,
    rounds: u32,
) {
    let len = input.len();
    // The walker-only lane uses `with_analysis`: the same walker semantics
    // as `new` (rollback_on_failure = false, for_input cache), without the
    // front door. (new_with_cache sets rollback_on_failure = cache.is_empty()
    // = true, which is the fresh-parse rollback path, not `new`'s.)
    let analysis = Arc::new(ParserAnalysis::compute(grammar));
    let vm_tree = program.map(|program| {
        let mut vm_arena = AstArena::for_input(len);
        let (vm, _) = parse_with_vm_diag(program, input, &mut vm_arena);
        let vm = vm.expect("vm parses");
        assert_eq!(vm.end_pos, len);
        materialize(&vm.value, &vm_arena, input)
    });

    let mut front_arena = AstArena::for_input(len);
    let front = PortableParser::new(grammar, input, &mut front_arena)
        .parse_with_end_pos()
        .expect("front parses");
    assert_eq!(front.end_pos, len);
    let front_tree = materialize(&front.value, &front_arena, input);

    let mut walk_arena = AstArena::for_input(len);
    let walk = PortableParser::with_analysis(grammar, input, &mut walk_arena, &analysis)
        .parse_with_end_pos()
        .expect("walker parses");
    assert_eq!(walk.end_pos, len);
    let walk_tree = materialize(&walk.value, &walk_arena, input);
    assert_eq!(walk_tree, front_tree, "{name}: walker != front");
    if let Some(vm_tree) = &vm_tree {
        assert_eq!(vm_tree, &front_tree, "{name}: front != vm");
    }

    let vm_ns = program.map(|program| {
        min_n(rounds, || {
            let mut arena = AstArena::for_input(len);
            let (vm, _) = parse_with_vm_diag(program, input, &mut arena);
            let vm = std::hint::black_box(vm).expect("parse");
            assert_eq!(vm.end_pos, len);
        })
    });
    let front_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::new(grammar, input, &mut arena);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let walker_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::with_analysis(grammar, input, &mut arena, &analysis);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let construct_ns = min_n(rounds.max(5), || {
        let mut arena = AstArena::for_input(len);
        let parser = PortableParser::new(grammar, input, &mut arena);
        std::hint::black_box(&parser);
    });
    let with_cache_construct_ns = min_n(rounds.max(5), || {
        let mut arena = AstArena::for_input(len);
        let parser =
            PortableParser::new_with_cache(grammar, input, &mut arena, DenseCache::new(64));
        std::hint::black_box(&parser);
    });
    let cache_ns = min_n(rounds.max(5), || {
        let c = DenseCache::for_input(len, grammar.atom_count());
        std::hint::black_box(&c);
    });
    let arena_ns = min_n(rounds.max(5), || {
        let a = AstArena::for_input(len);
        std::hint::black_box(&a);
    });
    let rate = |ns: u128| ns as f64 / len as f64 / 1000.0;
    let vm_col = match vm_ns {
        Some(ns) => format!("vm={ns} ({:.4})", rate(ns)),
        None => "vm=declined".to_string(),
    };
    println!(
        "DOC {name} bytes={len} {vm_col} front={front_ns} ({:.4}) walker={walker_ns} ({:.4}) construct={construct_ns} with_cache_construct={with_cache_construct_ns} cache_for_input={cache_ns} arena={arena_ns}",
        rate(front_ns),
        rate(walker_ns)
    );
}

fn lanes(artifact_path: &str, entry: &str, corpus_dir: &str, rounds: u32, stateful: bool) {
    let grammar = load(artifact_path, entry);
    let grammar = if stateful {
        make_stateful(&grammar)
    } else {
        grammar
    };
    let program = compile_bytecode(grammar.clone()).ok();
    if stateful {
        assert!(
            program.is_none(),
            "a stateful grammar must decline the compiler"
        );
    }
    fixed_costs(&grammar, rounds);

    let mut docs: Vec<(String, String)> = Vec::new();
    for entry in std::fs::read_dir(corpus_dir).expect("corpus dir") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|x| x == "json") {
            let input = std::fs::read_to_string(&path).expect("doc");
            docs.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                input,
            ));
        }
    }
    docs.sort();
    for (name, input) in &docs {
        measure_doc(&grammar, program.as_ref(), name, input, rounds);
    }
}

fn file(artifact_path: &str, entry: &str, input_path: &str, rounds: u32) {
    let grammar = load(artifact_path, entry);
    let program = compile_bytecode(grammar.clone()).ok();
    fixed_costs(&grammar, rounds);
    let input = std::fs::read_to_string(input_path).expect("input");
    measure_doc(&grammar, program.as_ref(), input_path, &input, rounds);
}

/// Size sweep over slices of the seed document: the first N package
/// entries under `packages`, pretty-printed — realistic JSON of a
/// controlled size.
fn sweep(artifact_path: &str, entry: &str, seed_path: &str, rounds: u32) {
    let grammar = load(artifact_path, entry);
    let program = compile_bytecode(grammar.clone()).expect("the program compiles");
    let seed_text = std::fs::read_to_string(seed_path).expect("seed doc");
    let seed: serde_json::Value = serde_json::from_str(&seed_text).expect("seed json");
    let obj = seed.as_object().expect("seed object");
    let packages = obj
        .get("packages")
        .and_then(|p| p.as_object())
        .expect("seed packages");
    let keys: Vec<&String> = packages.keys().collect();
    let mut inputs: Vec<String> = Vec::new();
    for &target in &[512usize, 1024, 2044, 4096, 8192, 16384, 65536] {
        let mut n = 1;
        let candidate = loop {
            let mut pick = serde_json::Map::new();
            for (k, v) in obj {
                if k == "packages" {
                    let mut sub = serde_json::Map::new();
                    for pk in keys.iter().take(n) {
                        sub.insert((*pk).clone(), packages[*pk].clone());
                    }
                    pick.insert("packages".to_string(), serde_json::Value::Object(sub));
                } else {
                    pick.insert(k.clone(), v.clone());
                }
            }
            let text =
                serde_json::to_string_pretty(&serde_json::Value::Object(pick)).expect("pretty");
            if text.len() >= target || n >= keys.len() {
                break text;
            }
            n += 1.max(n / 8);
        };
        inputs.push(candidate);
    }
    for input in &inputs {
        measure_doc(&grammar, Some(&program), "sweep", input, rounds);
    }
}

/// Heredoc-style stateful grammar (#994/#644): each block pushes a name
/// onto the queue, matches the body text, then shifts the same name back
/// from the queue — the classic StatePush/StateShift idiom. The twin
/// drops the state atoms (plain name re-match) so the VM can parse the
/// same document.
fn heredoc_grammar(with_state: bool) -> Grammar {
    let mut g = Grammar::new();
    let name = g.add_atom(Atom::Re {
        pattern: "[\\x41-\\x5a]+".to_string(),
    });
    let arrow = g.add_atom(Atom::Str {
        pattern: ">>".to_string(),
    });
    let nl = g.add_atom(Atom::Str {
        pattern: "\n".to_string(),
    });
    let text = g.add_atom(Atom::Re {
        pattern: "[\\x61-\\x7a]+".to_string(),
    });
    let push = if with_state {
        g.add_atom(Atom::StatePush {
            slot: "q".to_string(),
            value: None,
            expr: Some(name),
        })
    } else {
        name
    };
    let header = g.add_atom(Atom::Sequence {
        atoms: vec![arrow, push, nl],
    });
    let close = if with_state {
        g.add_atom(Atom::StateShift {
            slot: "q".to_string(),
        })
    } else {
        name
    };
    let body = g.add_atom(Atom::Sequence {
        atoms: vec![text, nl, close, nl],
    });
    let block = g.add_atom(Atom::Sequence {
        atoms: vec![header, body],
    });
    let rep = g.add_atom(Atom::Repetition {
        atom: block,
        min: 1,
        max: None,
        tag: parsanol::portable::grammar::RepetitionTag::Repetition,
    });
    g.root = rep;
    g
}

fn state(target_bytes: usize, rounds: u32) {
    let with_state = heredoc_grammar(true);
    let twin = heredoc_grammar(false);
    // 61 B per block: ">>" + name(8) + "\n" + text(40) + "\n" + name(8) + "\n"
    let n = (target_bytes / 61).max(1);
    let mut input = String::with_capacity(n * 61);
    for i in 0..n {
        let name: String = (0..8)
            .map(|j| (b'A' + ((i * 7 + j * 13) % 26) as u8) as char)
            .collect();
        input.push_str(">>");
        input.push_str(&name);
        input.push('\n');
        input.push_str(&"a".repeat(40));
        input.push('\n');
        input.push_str(&name);
        input.push('\n');
    }
    let len = input.len();

    let state_analysis = Arc::new(ParserAnalysis::compute(&with_state));
    let twin_analysis = Arc::new(ParserAnalysis::compute(&twin));
    let mut w_arena = AstArena::for_input(len);
    let mut w_parser =
        PortableParser::with_analysis(&with_state, &input, &mut w_arena, &state_analysis);
    let w = w_parser.parse_with_end_pos().expect("stateful walker parses");
    assert_eq!(w.end_pos, len);

    let program_twin = compile_bytecode(twin.clone()).expect("twin compiles");
    let mut v_arena = AstArena::for_input(len);
    let (v, _) = parse_with_vm_diag(&program_twin, &input, &mut v_arena);
    let v = v.expect("twin vm parses");
    assert_eq!(v.end_pos, len);

    let mut wt_arena = AstArena::for_input(len);
    let mut wt_parser = PortableParser::with_analysis(&twin, &input, &mut wt_arena, &twin_analysis);
    let wt = wt_parser.parse_with_end_pos().expect("twin walker parses");
    assert_eq!(wt.end_pos, len);

    let state_walker_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser =
            PortableParser::with_analysis(&with_state, &input, &mut arena, &state_analysis);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let twin_walker_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::with_analysis(&twin, &input, &mut arena, &twin_analysis);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let twin_vm_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let (v, _) = parse_with_vm_diag(&program_twin, &input, &mut arena);
        let v = std::hint::black_box(v).expect("parse");
        assert_eq!(v.end_pos, len);
    });
    let twin_front_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::new(&twin, &input, &mut arena);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let rate = |ns: u128| ns as f64 / len as f64 / 1000.0;
    println!(
        "STATE bytes={len} blocks={n} stateful_walker={state_walker_ns} ({:.4}) twin_walker={twin_walker_ns} ({:.4}) twin_front={twin_front_ns} ({:.4}) twin_vm={twin_vm_ns} ({:.4})",
        rate(state_walker_ns),
        rate(twin_walker_ns),
        rate(twin_front_ns),
        rate(twin_vm_ns)
    );
}

/// Lane 3 (rs#1100): the front-door fallback. A failing input: the VM
/// runs (the program is warm), refuses / stops short, and the walker
/// produces the error surface. Measures the front lane against the
/// walker-only lane on the same failing input and asserts error parity.
fn fail(artifact_path: &str, entry: &str, doc_path: &str, rounds: u32) {
    let grammar = load(artifact_path, entry);
    let program = compile_bytecode(grammar.clone()).expect("the program compiles");
    let doc = std::fs::read_to_string(doc_path).expect("doc");
    let failing = format!("{doc}x"); // trailing junk: the root matches a prefix, consume-all fails
    let len = failing.len();

    let analysis = Arc::new(ParserAnalysis::compute(&grammar));
    let mut wl_arena = AstArena::for_input(len);
    let walker_err = PortableParser::with_analysis(&grammar, &failing, &mut wl_arena, &analysis)
        .parse()
        .expect_err("the walker fails the doc");
    let mut f_arena = AstArena::for_input(len);
    let front_err = PortableParser::new(&grammar, &failing, &mut f_arena)
        .parse()
        .expect_err("the front door falls back and fails");
    assert_eq!(
        format!("{walker_err:?}"),
        format!("{front_err:?}"),
        "the fallback error must be the walker's"
    );

    let vm_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let (vm, _) = parse_with_vm_diag(&program, &failing, &mut arena);
        std::hint::black_box(vm.is_ok());
    });
    let walker_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::with_analysis(&grammar, &failing, &mut arena, &analysis);
        let r = std::hint::black_box(parser.parse());
        assert!(r.is_err());
    });
    let front_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::new(&grammar, &failing, &mut arena);
        let r = std::hint::black_box(parser.parse());
        assert!(r.is_err());
    });
    let rate = |ns: u128| ns as f64 / len as f64 / 1000.0;
    println!(
        "FAIL bytes={len} front={front_ns} ({:.4}) walker={walker_ns} ({:.4}) vm={vm_ns} ({:.4})",
        rate(front_ns),
        rate(walker_ns),
        rate(vm_ns)
    );
}

/// Lane 3 (rs#1100): a backtrack-budget overrun. A repetition whose
/// body is an ordered alternative spends a VM choice frame per
/// iteration, so the len/64+16 budget trips and the grammar is marked
/// sticky-off: the front lane becomes the walker's rate.
fn budget(rounds: u32) {
    use parsanol::portable::grammar::RepetitionTag;
    let mut g = Grammar::new();
    let a = g.add_atom(Atom::Str {
        pattern: "a".to_string(),
    });
    let z = g.add_atom(Atom::Str {
        pattern: "z".to_string(),
    });
    // Every iteration tries `"az"` first: it matches "a", misses "z", and
    // backtracks to the single-"a" arm — one VM backtrack per byte
    // against a len/64+16 budget, so the budget trips early.
    let seq = g.add_atom(Atom::Sequence {
        atoms: vec![a, z],
    });
    let alt = g.add_atom(Atom::Alternative {
        atoms: vec![seq, a],
    });
    let rep = g.add_atom(Atom::Repetition {
        atom: alt,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    g.root = rep;
    let input = "a".repeat(10_000); // above the 8 KiB threshold
    let len = input.len();
    let program = compile_bytecode(g.clone()).expect("the program compiles");

    // The first front-door parse trips the budget and marks sticky-off.
    let mut f_arena = AstArena::for_input(len);
    let first = PortableParser::new(&g, &input, &mut f_arena)
        .parse_with_end_pos()
        .expect("the fallback walker parses");
    assert_eq!(first.end_pos, len);

    let analysis = Arc::new(ParserAnalysis::compute(&g));
    let walker_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::with_analysis(&g, &input, &mut arena, &analysis);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let front_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let mut parser = PortableParser::new(&g, &input, &mut arena);
        let end = std::hint::black_box(parser.parse_with_end_pos()).expect("parse");
        assert_eq!(end.end_pos, len);
    });
    let vm_ns = min_n(rounds, || {
        let mut arena = AstArena::for_input(len);
        let (vm, _) = parse_with_vm_diag(&program, &input, &mut arena);
        let vm = std::hint::black_box(vm).expect("parse");
        assert_eq!(vm.end_pos, len);
    });
    let rate = |ns: u128| ns as f64 / len as f64 / 1000.0;
    println!(
        "BUDGET bytes={len} front_sticky={front_ns} ({:.4}) walker={walker_ns} ({:.4}) vm_nobudget={vm_ns} ({:.4})",
        rate(front_ns),
        rate(walker_ns),
        rate(vm_ns)
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("lanes") if args.len() == 6 || args.len() == 7 => lanes(
            &args[2],
            &args[3],
            &args[4],
            args[5].parse().expect("rounds"),
            args.get(6).is_some_and(|a| a == "stateful"),
        ),
        Some("file") if args.len() == 6 => file(
            &args[2],
            &args[3],
            &args[4],
            args[5].parse().expect("rounds"),
        ),
        Some("sweep") if args.len() == 6 => sweep(
            &args[2],
            &args[3],
            &args[4],
            args[5].parse().expect("rounds"),
        ),
        Some("state") if args.len() == 4 => state(
            args[2].parse().expect("target-bytes"),
            args[3].parse().expect("rounds"),
        ),
        Some("fail") if args.len() == 6 => fail(
            &args[2],
            &args[3],
            &args[4],
            args[5].parse().expect("rounds"),
        ),
        Some("budget") if args.len() == 3 => budget(args[2].parse().expect("rounds")),
        _ => {
            eprintln!("usage: measure lanes <artifact> <entry> <corpus-dir> <rounds> [stateful]");
            eprintln!("       measure file <artifact> <entry> <input-file> <rounds>");
            eprintln!("       measure sweep <artifact> <entry> <seed-doc> <rounds>");
            eprintln!("       measure state <target-bytes> <rounds>");
            eprintln!("       measure fail <artifact> <entry> <doc> <rounds>");
            eprintln!("       measure budget <rounds>");
            std::process::exit(2);
        }
    }
}
