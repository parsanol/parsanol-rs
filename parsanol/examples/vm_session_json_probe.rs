//! Native probe for the wasm incremental session (parsanol-rs#1208):
//! the `VmSession` edit path over the shared JSON corpus/traces with the
//! PARG JSON artifact grammar.
//!
//! Usage:
//!   vm_session_json_probe <artifact.json> <corpus-dir> <traces-dir> [doc0 doc3]
//!
//! Prints per-phase medians (parse_with_edit, normalize) and a parity
//! check of the normalized tree against a fresh `parse_shape` value.

use parsanol::parg::PargArtifact;
use parsanol::portable::{compile_bytecode, to_parslet_compatible_compact, AstArena, AstNode};
use parsanol::{Edit, VmSession};
use std::time::Instant;

fn apply(text: &str, pos: usize, del: usize, ins: &str) -> String {
    let mut next = String::with_capacity(text.len() + ins.len());
    next.push_str(&text[..pos]);
    next.push_str(ins);
    next.push_str(&text[pos + del..]);
    next
}

fn ast_to_value(node: &AstNode, arena: &AstArena, input: &str) -> serde_json::Value {
    use serde_json::Value;
    match node {
        AstNode::Nil => Value::Null,
        AstNode::Bool(b) => Value::Bool(*b),
        AstNode::Int(i) => Value::from(*i),
        AstNode::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        AstNode::StringRef { pool_index } => {
            Value::String(arena.get_string(*pool_index as usize).to_string())
        }
        AstNode::InputRef { offset, length } => {
            let end = *offset as usize + *length as usize;
            Value::String(input[*offset as usize..end].to_string())
        }
        AstNode::Array { pool_index, length } => Value::Array(
            arena
                .get_array(*pool_index as usize, *length as usize)
                .iter()
                .map(|item| ast_to_value(item, arena, input))
                .collect(),
        ),
        AstNode::Hash { pool_index, length } => {
            let mut map = serde_json::Map::new();
            for (key, value) in arena.get_hash_items(*pool_index as usize, *length as usize) {
                map.insert(key, ast_to_value(&value, arena, input));
            }
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

fn stat(times: &mut [f64]) -> (f64, f64, f64) {
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = times.len();
    let p50 = times[n / 2];
    let p95 = times[(n * 95) / 100];
    (times[0], p50, p95)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let artifact_path = &args[1];
    let corpus = &args[2];
    let traces = &args[3];
    let docs: Vec<String> = if args.len() > 4 {
        args[4..].to_vec()
    } else {
        vec!["doc0".to_string(), "doc3".to_string()]
    };
    let artifact = PargArtifact::from_path(artifact_path).expect("artifact loads");
    let grammar = artifact.grammar("main").expect("entry grammar");
    let program = compile_bytecode(grammar).expect("json grammar compiles to bytecode");
    println!(
        "artifact {} instructions {} reusable {}",
        artifact_path,
        program.instruction_count(),
        VmSession::new(program.clone()).is_reusable()
    );
    for doc in docs {
        let text = std::fs::read_to_string(format!("{corpus}/{doc}.json")).expect("doc");
        let trace: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(format!("{traces}/{doc}-trace.json")).expect("trace"),
        )
        .expect("trace json");
        let edits = trace["edits"].as_array().expect("edits");
        let mut session = VmSession::new(program.clone());
        let t0 = Instant::now();
        session.parse(&text).expect("cold parse");
        let cold_us = t0.elapsed().as_secs_f64() * 1e6;
        let cold_stats = session.last_stats();
        let mut current = text.clone();
        let mut parse_us = Vec::with_capacity(edits.len());
        let mut norm_us = Vec::with_capacity(edits.len());
        let mut shape_us = Vec::with_capacity(edits.len());
        let mut fresh_us = Vec::with_capacity(edits.len());
        let mut parity_ok = 0usize;
        let mut hits = Vec::new();
        for (i, edit) in edits.iter().enumerate() {
            let pos = edit["pos"].as_u64().unwrap() as usize;
            let del = edit["del"].as_u64().unwrap() as usize;
            let ins = edit["text"].as_str().unwrap();
            current = apply(&current, pos, del, ins);
            let t = Instant::now();
            session
                .parse_with_edit(&current, Edit::replace(pos, del, ins.len()))
                .expect("edit parse");
            parse_us.push(t.elapsed().as_secs_f64() * 1e6);
            let st = session.last_stats();
            hits.push(st.hits);
            let t = Instant::now();
            let root = session.normalize(&current).expect("normalize");
            norm_us.push(t.elapsed().as_secs_f64() * 1e6);
            // Parity: the session's normalized tree equals a fresh parse_shape value.
            let t = Instant::now();
            let session_value = ast_to_value(&root, session.arena(), &current);
            shape_us.push(t.elapsed().as_secs_f64() * 1e6);
            let t = Instant::now();
            let fresh_value = artifact.parse_shape("main", &current).expect("fresh parse");
            fresh_us.push(t.elapsed().as_secs_f64() * 1e6);
            if i % 25 == 0 || i == edits.len() - 1 {
                if session_value == fresh_value {
                    parity_ok += 1;
                } else {
                    eprintln!("PARITY MISMATCH step {i}");
                }
            }
        }
        let (pmin, p50, p95) = stat(&mut parse_us);
        let (nmin, n50, n95) = stat(&mut norm_us);
        let (smin, s50, s95) = stat(&mut shape_us);
        let (fmin, f50, f95) = stat(&mut fresh_us);
        println!(
            "{doc}: bytes {} edits {} cold_parse {:.1}us (hits {} misses {} entries {})",
            text.len(),
            edits.len(),
            cold_us,
            cold_stats.hits,
            cold_stats.misses,
            cold_stats.entries
        );
        println!(
            "  parse_with_edit us: min {:.1} p50 {:.1} p95 {:.1}; normalize us: min {:.1} p50 {:.1} p95 {:.1}; ast_to_value us: min {:.1} p50 {:.1} p95 {:.1}; fresh parse_shape us: min {:.1} p50 {:.1} p95 {:.1}",
            pmin, p50, p95, nmin, n50, n95, smin, s50, s95, fmin, f50, f95
        );
        let nh = session.normalize_stats();
        println!(
            "  last normalize hits {} misses {} entries {}; parity checked steps ok {parity_ok}; last hits {}",
            nh.hits,
            nh.misses,
            nh.entries,
            hits.last().unwrap_or(&0)
        );
        // Keep the compact helper referenced (it is the fresh boundary
        // normalize; only used to sanity check it stays callable).
        let mut probe_arena = AstArena::for_input(16);
        let _ = to_parslet_compatible_compact(&AstNode::Nil, &mut probe_arena, "");
    }
}
