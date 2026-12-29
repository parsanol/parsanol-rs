//! Shared implementation for the parsanol benchmark receipt harness
//! (parsanol-rs#1011).
//!
//! The harness measures four lanes against committed fixtures:
//!   - artifact load (JSON + packed `.pargc`, fresh subprocess per sample)
//!   - full parse (JSON corpus + a synthetic EXPRESS-sized grammar)
//!   - state-atom grammars (counter + stack entries)
//!   - incremental edits and error recovery
//!
//! `gen-fixtures` deterministically builds the large EXPRESS-sized
//! grammar artifact and the state-atom artifact from source (the
//! compiled files are committed, with sizes and sha256 in
//! `fixtures/manifest.json`).

use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use serde_json::{json, Value};

pub const EXPRESS_RULE_COUNT: usize = 128;
pub const EXPRESS_FULL_BLOCKS: usize = 16;
pub const EXPRESS_HALF_BLOCKS: usize = 8;
pub const STATE_COUNTER_LINES: usize = 2500;
pub const STATE_STACK_BLOCKS: usize = 400;

pub fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    hex
}

/// Peak RSS of this process in KiB (macOS `ru_maxrss` is bytes; Linux KiB).
pub fn max_rss_kb() -> u64 {
    let mut usage = libc::rusage {
        ru_utime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_stime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    #[cfg(target_os = "macos")]
    {
        usage.ru_maxrss as u64 / 1024
    }
    #[cfg(not(target_os = "macos"))]
    {
        usage.ru_maxrss as u64
    }
}

fn write_fixture(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The synthetic EXPRESS-sized grammar source: 128 distinct entity rules
/// over a shared expression vocabulary, sequenced into one block rule.
pub fn express_source() -> String {
    let mut s = String::new();
    s.push_str("## Synthetic EXPRESS-sized grammar (parsanol-rs#1011).\n");
    s.push_str("## Generated deterministically by `parsanol-receipts gen-fixtures`.\n");
    s.push_str("## 128 distinct rules, each with three statement forms, sequenced by `block`.\n\n");
    s.push_str("grammar ExpressSized version \"1.0.0\" edition \"v2\" {\n\n");
    s.push_str("  ws = 1*( %x20 / %x09 / %x0A / %x0D )\n");
    s.push_str("  letter = %x41-5A / %x61-7A\n");
    s.push_str("  digit = %x30-39\n");
    s.push_str("  ident = 1*( letter / digit / %x5F )\n");
    s.push_str("  reference = ident *( \".\" ident )\n");
    s.push_str("  string = \"\\\"\" *( %x20-21 / %x23-5B / %x5D-7E ) \"\\\"\"\n");
    s.push_str("  number = [ \"-\" ] 1*digit [ \".\" 1*digit ]\n");
    s.push_str("  expr = string / number / reference / \"(\" ws [ expr *( ws \",\" ws expr ) ] ws \")\"\n\n");
    for i in 0..EXPRESS_RULE_COUNT {
        let _ = writeln!(
            s,
            "  rule_{i:03} = ( \
             %i\"ENTITY_{i:03}\" ws ident ws \"=\" ws expr ws \";\" ws \
             / %i\"TYPE_{i:03}\" ws ident ws \":\" ws \"(\" ws [ expr *( ws \",\" ws expr ) ] ws \")\" ws \";\" ws \
             / %i\"RULE_{i:03}\" ws ident ws \"WHERE\" ws reference ws \";\" ws \
             ) as ent_{i:03}"
        );
    }
    s.push_str("\n  block =");
    for i in 0..EXPRESS_RULE_COUNT {
        let _ = write!(s, " rule_{i:03}");
    }
    s.push_str("\n  doc = 1*block\n\n");
    s.push_str("  entry main: doc\n");
    s.push_str("}\n");
    s
}

fn express_value(i: usize, block: usize, slot: usize) -> String {
    match (i + block + slot) % 4 {
        0 => format!("\"text_{i:03}_{block}_{slot} more\""),
        1 if slot % 2 == 0 => format!("{}", 100 + i * 7 + block),
        1 => format!("-{}.5", 10 + (i + block) % 90),
        2 => format!("ref_{i:03}_{block}.part_{slot}"),
        _ => format!("( \"x{slot}\" , {} , ref_{}_{} )", 3 + slot, block, i),
    }
}

fn express_statement(i: usize, block: usize) -> String {
    match (i + block) % 3 {
        0 => format!(
            "ENTITY_{i:03} item_{i}_{block} = {} ;\n",
            express_value(i, block, 0)
        ),
        1 => format!(
            "TYPE_{i:03} item_{i}_{block} : ( {} , {} , {} ) ;\n",
            express_value(i, block, 0),
            express_value(i, block, 1),
            express_value(i, block, 2)
        ),
        _ => format!("RULE_{i:03} item_{i}_{block} WHERE ref_{i:03}_{block}.part ;\n"),
    }
}

/// Deterministic EXPRESS-sized input: `blocks` repetitions of `block`
/// (every rule exactly once per block, cycling the three statement forms).
pub fn express_input(blocks: usize) -> String {
    let mut s = String::new();
    for block in 0..blocks {
        for i in 0..EXPRESS_RULE_COUNT {
            s.push_str(&express_statement(i, block));
        }
    }
    s
}

fn state_counter_grammar() -> parsanol::portable::Grammar {
    use parsanol::portable::grammar::RepetitionTag;
    use parsanol::portable::{Atom, Grammar};
    let mut g = Grammar::new();
    let set = g.add_atom(Atom::Str {
        pattern: "set ".to_string(),
    });
    let ident = g.add_atom(Atom::Re {
        pattern: "[a-z0-9]+".to_string(),
    });
    let space_quote = g.add_atom(Atom::Str {
        pattern: " \"".to_string(),
    });
    let open = g.add_atom(Atom::Str {
        pattern: "{".to_string(),
    });
    let inc = g.add_atom(Atom::StateInc {
        slot: "brace".to_string(),
    });
    let open_branch = g.add_atom(Atom::Sequence {
        atoms: vec![open, inc],
    });
    let close = g.add_atom(Atom::Str {
        pattern: "}".to_string(),
    });
    let dec = g.add_atom(Atom::StateDec {
        slot: "brace".to_string(),
    });
    let close_branch = g.add_atom(Atom::Sequence {
        atoms: vec![close, dec],
    });
    let word = g.add_atom(Atom::Re {
        pattern: "[a-z]+".to_string(),
    });
    let char_alt = g.add_atom(Atom::Alternative {
        atoms: vec![open_branch, close_branch, word],
    });
    let body = g.add_atom(Atom::Repetition {
        atom: char_alt,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let quote_nl = g.add_atom(Atom::Str {
        pattern: "\"\n".to_string(),
    });
    let line = g.add_atom(Atom::Sequence {
        atoms: vec![set, ident, space_quote, body, quote_nl],
    });
    let lines = g.add_atom(Atom::Repetition {
        atom: line,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let zero = g.add_atom(Atom::StateCount {
        slot: "brace".to_string(),
        value: 0,
    });
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![lines, zero],
    });
    g.root = root;
    g
}

fn state_stack_grammar() -> parsanol::portable::Grammar {
    use parsanol::portable::grammar::RepetitionTag;
    use parsanol::portable::{Atom, Grammar};
    let mut g = Grammar::new();
    let prefix = g.add_atom(Atom::Str {
        pattern: "x = ".to_string(),
    });
    let arrow = g.add_atom(Atom::Str {
        pattern: "<<-".to_string(),
    });
    let name = g.add_atom(Atom::Re {
        pattern: "[A-Z]".to_string(),
    });
    let push = g.add_atom(Atom::StatePush {
        slot: "q".to_string(),
        value: None,
        expr: Some(name),
    });
    let opener = g.add_atom(Atom::Sequence {
        atoms: vec![arrow, push],
    });
    let space = g.add_atom(Atom::Str {
        pattern: " ".to_string(),
    });
    let newline = g.add_atom(Atom::Str {
        pattern: "\n".to_string(),
    });
    let header = g.add_atom(Atom::Sequence {
        atoms: vec![prefix, opener, space, opener, newline.clone()],
    });
    let text = g.add_atom(Atom::Re {
        pattern: "[a-z ]+".to_string(),
    });
    let shift = g.add_atom(Atom::StateShift {
        slot: "q".to_string(),
    });
    let body = g.add_atom(Atom::Sequence {
        atoms: vec![text, newline.clone(), shift, newline],
    });
    let block = g.add_atom(Atom::Sequence {
        atoms: vec![header, body.clone(), body],
    });
    let root = g.add_atom(Atom::Repetition {
        atom: block,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    g.root = root;
    g
}

/// Build the state-atom artifact envelope with two entries:
/// `counter` (StateInc/StateDec/StateCount brace balance) and `stack`
/// (StatePush/StateShift FIFO heredoc queue).
pub fn state_artifact() -> Result<Value, String> {
    let counter = state_counter_grammar();
    let stack = state_stack_grammar();
    let counter_value = serde_json::to_value(&counter).map_err(|e| e.to_string())?;
    let stack_value = serde_json::to_value(&stack).map_err(|e| e.to_string())?;
    let mut value = json!({
        "bindings": null,
        "version": "1.0.0",
        "grammar": "StateAtoms",
        "shape": "parsanol-tree/v2",
        "binding_version": 1,
        "entries": {
            "counter": {
                "root": "doc",
                "grammar": counter_value,
                "bindings": [],
            },
            "stack": {
                "root": "doc",
                "grammar": stack_value,
                "bindings": [],
            },
        },
        "preprocess": {},
        "tables": {},
        "lint": { "order_warnings": [] },
        "default_entry": "counter",
        "render": {},
        "derive": {},
        "tests": [],
        "docs": {},
        "edition": 2,
        "dynamic": true,
        "states": { "brace": "counter", "q": "stack" },
    });
    let checksum = parsanol::parg::checksum_hex(&value).map_err(|e| e.to_string())?;
    value["checksum"] = Value::String(checksum);
    Ok(value)
}

pub fn state_counter_input() -> String {
    let mut s = String::new();
    for i in 0..STATE_COUNTER_LINES {
        let _ = writeln!(s, "set v{i} \"alpha{{beta}}gamma{{delta}}\"");
    }
    s
}

pub fn state_stack_input() -> String {
    let block = "x = <<-A <<-B\nbody a\nA\nbody b\nB\n";
    block.repeat(STATE_STACK_BLOCKS)
}

/// Generate every committed fixture plus `manifest.json` (sizes, hashes,
/// rule/atom counts). Deterministic: same compiler + same generator ->
/// byte-identical files.
pub fn generate_fixtures(out_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;

    let source = express_source();
    write_fixture(&out_dir.join("express_sized.parg"), source.as_bytes())?;
    let envelope = parsanol::parg::frontend::envelope::compile_source(&source)
        .map_err(|e| format!("express_sized.parg compile: {e}"))?;
    let artifact_text = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    write_fixture(
        &out_dir.join("express_sized.artifact.json"),
        artifact_text.as_bytes(),
    )?;
    let full_input = express_input(EXPRESS_FULL_BLOCKS);
    let half_input = express_input(EXPRESS_HALF_BLOCKS);
    write_fixture(&out_dir.join("express_sized.input"), full_input.as_bytes())?;
    write_fixture(
        &out_dir.join("express_sized.half.input"),
        half_input.as_bytes(),
    )?;

    let state = state_artifact()?;
    let state_text = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    write_fixture(&out_dir.join("state_atoms.json"), state_text.as_bytes())?;
    let counter_input = state_counter_input();
    let stack_input = state_stack_input();
    write_fixture(
        &out_dir.join("state_atoms.counter.input"),
        counter_input.as_bytes(),
    )?;
    write_fixture(
        &out_dir.join("state_atoms.stack.input"),
        stack_input.as_bytes(),
    )?;

    let atlas = artifact_text.as_bytes();
    let source_bytes = source.as_bytes();
    let manifest = json!({
        "schema": "parsanol-bench-fixtures/v1",
        "issue": "parsanol/parsanol-rs#1011",
        "generator": "parsanol-receipts gen-fixtures",
        "fixtures": {
            "express_sized": {
                "source": "express_sized.parg",
                "source_bytes": source_bytes.len(),
                "source_sha256": hex_sha256(source_bytes),
                "artifact": "express_sized.artifact.json",
                "artifact_bytes": atlas.len(),
                "artifact_sha256": hex_sha256(atlas),
                "rules": EXPRESS_RULE_COUNT,
                "atoms": envelope["entries"]["main"]["grammar"]["atoms"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0),
                "input": "express_sized.input",
                "input_bytes": full_input.len(),
                "input_sha256": hex_sha256(full_input.as_bytes()),
                "half_input": "express_sized.half.input",
                "half_input_bytes": half_input.len(),
                "half_input_sha256": hex_sha256(half_input.as_bytes()),
            },
            "state_atoms": {
                "artifact": "state_atoms.json",
                "artifact_bytes": state_text.len(),
                "artifact_sha256": hex_sha256(state_text.as_bytes()),
                "entries": {
                    "counter": {
                        "atoms": state["entries"]["counter"]["grammar"]["atoms"]
                            .as_array()
                            .map(|a| a.len())
                            .unwrap_or(0),
                        "input": "state_atoms.counter.input",
                        "input_bytes": counter_input.len(),
                        "input_sha256": hex_sha256(counter_input.as_bytes()),
                    },
                    "stack": {
                        "atoms": state["entries"]["stack"]["grammar"]["atoms"]
                            .as_array()
                            .map(|a| a.len())
                            .unwrap_or(0),
                        "input": "state_atoms.stack.input",
                        "input_bytes": stack_input.len(),
                        "input_sha256": hex_sha256(stack_input.as_bytes()),
                    },
                },
            },
        },
    });
    let manifest_text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    write_fixture(
        &out_dir.join("manifest.json"),
        format!("{manifest_text}\n").as_bytes(),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Parse lanes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum Engine {
    Vm,
    Walker,
}

impl Engine {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "vm" => Some(Engine::Vm),
            "walker" | "interpreter" => Some(Engine::Walker),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Engine::Vm => "vm",
            Engine::Walker => "walker",
        }
    }
}

/// Parse one document once in the requested engine and assert full
/// consumption. Returns `(process CPU ns, wall ns)` around the parse.
fn parse_once(
    engine: Engine,
    grammar: &parsanol::portable::Grammar,
    program: Option<&parsanol::portable::bytecode::program::Program>,
    input: &str,
) -> (u128, u128) {
    use parsanol::portable::bytecode::parse_with_vm_diag;
    use parsanol::portable::{AstArena, PortableParser};
    let cpu0 = cpu_time_ns();
    let t = Instant::now();
    match engine {
        Engine::Vm => {
            let program = program.expect("VM program compiled");
            let mut arena = AstArena::for_input(input.len());
            let (vm, _) = parse_with_vm_diag(program, input, &mut arena);
            let vm = vm.expect("the VM must parse the document");
            assert_eq!(vm.end_pos, input.len(), "the VM must consume the document");
        }
        Engine::Walker => {
            let mut arena = AstArena::for_input(input.len());
            let mut parser = PortableParser::new(grammar, input, &mut arena);
            let parsed = parser
                .parse_with_end_pos()
                .expect("the walker must parse the document");
            assert_eq!(
                parsed.end_pos,
                input.len(),
                "the walker must consume the document"
            );
        }
    }
    let wall = t.elapsed().as_nanos();
    let cpu = cpu_time_ns().saturating_sub(cpu0);
    (cpu, wall)
}

pub struct ParsedDoc {
    pub name: String,
    pub bytes: usize,
    pub min_cpu_ns: u128,
    pub min_wall_ns: u128,
}

pub struct ParseOutcome {
    pub engine: &'static str,
    pub documents: Vec<ParsedDoc>,
    pub total_bytes: usize,
    pub total_cpu_ns: u128,
    pub total_wall_ns: u128,
}

/// Parse every `*.json` file in `corpus_dir` (sorted) with `rounds`
/// samples per document; report per-document minima and their sum.
pub fn parse_corpus(
    artifact_path: &Path,
    entry: &str,
    corpus_dir: &Path,
    rounds: usize,
    engine: Engine,
) -> Result<ParseOutcome, String> {
    use parsanol::portable::bytecode::compiler::compile;
    let artifact = parsanol::PargArtifact::from_path(artifact_path)
        .map_err(|e| format!("load {}: {e:?}", artifact_path.display()))?;
    let grammar = artifact
        .grammar(entry)
        .map_err(|e| format!("grammar {entry}: {e:?}"))?;
    let program = match engine {
        Engine::Vm => Some(compile(grammar.clone()).map_err(|e| format!("compile: {e:?}"))?),
        Engine::Walker => None,
    };
    let mut paths: Vec<_> = std::fs::read_dir(corpus_dir)
        .map_err(|e| format!("read {}: {e}", corpus_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err(format!("no JSON documents in {}", corpus_dir.display()));
    }
    let mut docs = Vec::new();
    for path in paths {
        let input = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // Warm-up pass verifies full consumption before timing.
        let _ = parse_once(engine, &grammar, program.as_ref(), &input);
        let mut best_cpu = u128::MAX;
        let mut best_wall = u128::MAX;
        for _ in 0..rounds.max(1) {
            let (cpu, wall) = parse_once(engine, &grammar, program.as_ref(), &input);
            if cpu < best_cpu {
                best_cpu = cpu;
            }
            if wall < best_wall {
                best_wall = wall;
            }
        }
        docs.push(ParsedDoc {
            name,
            bytes: input.len(),
            min_cpu_ns: best_cpu,
            min_wall_ns: best_wall,
        });
    }
    let total_bytes = docs.iter().map(|d| d.bytes).sum();
    let total_cpu_ns = docs.iter().map(|d| d.min_cpu_ns).sum();
    let total_wall_ns = docs.iter().map(|d| d.min_wall_ns).sum();
    Ok(ParseOutcome {
        engine: engine.name(),
        documents: docs,
        total_bytes,
        total_cpu_ns,
        total_wall_ns,
    })
}

/// Parse one input file `rounds` times (min), after a full-consumption
/// warm-up pass.
pub fn parse_file(
    artifact_path: &Path,
    entry: &str,
    input_path: &Path,
    rounds: usize,
    engine: Engine,
) -> Result<ParseOutcome, String> {
    use parsanol::portable::bytecode::compiler::compile;
    let artifact = parsanol::PargArtifact::from_path(artifact_path)
        .map_err(|e| format!("load {}: {e:?}", artifact_path.display()))?;
    let grammar = artifact
        .grammar(entry)
        .map_err(|e| format!("grammar {entry}: {e:?}"))?;
    let program = match engine {
        Engine::Vm => Some(compile(grammar.clone()).map_err(|e| format!("compile: {e:?}"))?),
        Engine::Walker => None,
    };
    let input = std::fs::read_to_string(input_path)
        .map_err(|e| format!("read {}: {e}", input_path.display()))?;
    let _ = parse_once(engine, &grammar, program.as_ref(), &input);
    let mut best_cpu = u128::MAX;
    let mut best_wall = u128::MAX;
    for _ in 0..rounds.max(1) {
        let (cpu, wall) = parse_once(engine, &grammar, program.as_ref(), &input);
        if cpu < best_cpu {
            best_cpu = cpu;
        }
        if wall < best_wall {
            best_wall = wall;
        }
    }
    let name = input_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    Ok(ParseOutcome {
        engine: engine.name(),
        documents: vec![ParsedDoc {
            name,
            bytes: input.len(),
            min_cpu_ns: best_cpu,
            min_wall_ns: best_wall,
        }],
        total_bytes: input.len(),
        total_cpu_ns: best_cpu,
        total_wall_ns: best_wall,
    })
}

/// Pack a verified JSON artifact into the `.pargc` carrier.
pub fn pack_artifact(input: &Path, output: &Path) -> Result<Value, String> {
    let text =
        std::fs::read_to_string(input).map_err(|e| format!("read {}: {e}", input.display()))?;
    let bytes = parsanol::PargArtifact::pack(&text).map_err(|e| format!("pack: {e:?}"))?;
    std::fs::write(output, &bytes).map_err(|e| format!("write {}: {e}", output.display()))?;
    Ok(json!({
        "input": input.display().to_string(),
        "output": output.display().to_string(),
        "bytes": bytes.len(),
        "sha256": hex_sha256(&bytes),
        "magic": "PARGBIN1",
    }))
}

// ---------------------------------------------------------------------------
// Incremental lane
// ---------------------------------------------------------------------------

fn variant_name(n: &parsanol::portable::AstNode) -> &'static str {
    use parsanol::portable::AstNode as N;
    match n {
        N::Nil => "Nil",
        N::Bool(_) => "Bool",
        N::Int(_) => "Int",
        N::Float(_) => "Float",
        N::StringRef { .. } => "StringRef",
        N::InputRef { .. } => "InputRef",
        N::Array { .. } => "Array",
        N::Hash { .. } => "Hash",
        _ => "Other",
    }
}

fn deep_eq(
    a: parsanol::portable::AstNode,
    aa: &parsanol::portable::AstArena,
    b: parsanol::portable::AstNode,
    ab: &parsanol::portable::AstArena,
    depth: usize,
) -> bool {
    use parsanol::portable::AstNode as N;
    if variant_name(&a) != variant_name(&b) || depth > 48 {
        return false;
    }
    match (&a, &b) {
        (N::Nil, N::Nil) => true,
        (N::Bool(x), N::Bool(y)) => x == y,
        (N::Int(x), N::Int(y)) => x == y,
        (N::Float(x), N::Float(y)) => x == y,
        (N::StringRef { pool_index: x }, N::StringRef { pool_index: y }) => {
            aa.get_string(*x as usize) == ab.get_string(*y as usize)
        }
        (
            N::InputRef {
                offset: o1,
                length: l1,
            },
            N::InputRef {
                offset: o2,
                length: l2,
            },
        ) => {
            let i1 = aa.get_input();
            let i2 = ab.get_input();
            let (o1, l1, o2, l2) = (*o1 as usize, *l1 as usize, *o2 as usize, *l2 as usize);
            o1 == o2 && l1 == l2 && i1.get(o1..o1 + l1) == i2.get(o2..o2 + l2)
        }
        (
            N::Array {
                pool_index: p1,
                length: l1,
            },
            N::Array {
                pool_index: p2,
                length: l2,
            },
        ) => {
            if l1 != l2 {
                return false;
            }
            let a_items = aa.get_array(*p1 as usize, *l1 as usize);
            let b_items = ab.get_array(*p2 as usize, *l2 as usize);
            a_items
                .into_iter()
                .zip(b_items)
                .all(|(x, y)| deep_eq(x, aa, y, ab, depth + 1))
        }
        (
            N::Hash {
                pool_index: p1,
                length: l1,
            },
            N::Hash {
                pool_index: p2,
                length: l2,
            },
        ) => {
            if l1 != l2 {
                return false;
            }
            let a_items = aa.get_hash_items(*p1 as usize, *l1 as usize);
            let b_items = ab.get_hash_items(*p2 as usize, *l2 as usize);
            a_items
                .into_iter()
                .zip(b_items)
                .all(|((k1, x), (k2, y))| k1 == k2 && deep_eq(x, aa, y, ab, depth + 1))
        }
        _ => false,
    }
}

pub fn cpu_time_ns() -> u128 {
    let mut usage = libc::rusage {
        ru_utime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_stime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    (usage.ru_utime.tv_sec as u128 * 1_000_000_000
        + usage.ru_utime.tv_usec as u128 * 1_000
        + usage.ru_stime.tv_sec as u128 * 1_000_000_000
        + usage.ru_stime.tv_usec as u128 * 1_000) as u128
}

fn percentile(sorted: &[u128], q: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((q * (sorted.len() - 1) as f64).round()) as usize]
}

/// Replay a keystroke trace against the retained-tree incremental parser,
/// optionally verifying byte-identical tree identity against a fresh
/// parse at every step.
pub fn incremental_run(
    artifact_path: &Path,
    trace_path: &Path,
    source_path: &Path,
    identity_check: bool,
) -> Result<Value, String> {
    use parsanol::portable::incremental::{Edit, IncrementalParser};
    use parsanol::portable::{AstArena, PortableParser};
    let artifact = parsanol::PargArtifact::from_path(artifact_path)
        .map_err(|e| format!("load {}: {e:?}", artifact_path.display()))?;
    let grammar = artifact
        .grammar("main")
        .map_err(|e| format!("grammar main: {e:?}"))?;
    let trace: Value =
        serde_json::from_str(&std::fs::read_to_string(trace_path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("trace json: {e}"))?;
    let edits = trace["edits"]
        .as_array()
        .ok_or_else(|| "trace has no edits array".to_string())?
        .clone();
    let mut text = std::fs::read_to_string(source_path).map_err(|e| e.to_string())?;

    let mut incr = IncrementalParser::new(&grammar);
    let _ = incr
        .parse_retained(&text)
        .map_err(|e| format!("initial parse: {e:?}"))?;

    let mut latencies: Vec<u128> = Vec::new();
    let mut cpu_latencies: Vec<u128> = Vec::new();
    let mut fresh_latencies: Vec<u128> = Vec::new();
    let mut steps = Vec::new();
    let mut identity_failures = 0usize;
    let mut total_reused = 0usize;
    let mut total_invalidated = 0usize;

    for (i, e) in edits.iter().enumerate() {
        let pos = e["pos"].as_u64().expect("pos") as usize;
        let del = e["del"].as_u64().expect("del") as usize;
        let ins = e["text"].as_str().expect("text").to_string();
        let mut next = String::with_capacity(text.len() + ins.len());
        next.push_str(&text[..pos]);
        next.push_str(&ins);
        next.push_str(&text[pos + del..]);

        let t = Instant::now();
        let cpu0 = cpu_time_ns();
        let fastpath_before = incr.spliced_fastpath();
        let result = incr
            .parse_with_edit_retained(&next, Edit::new(pos, del, ins.len()))
            .map_err(|e| format!("incremental parse at step {i}: {e:?}"))?;
        let ns = t.elapsed().as_nanos();
        let cpu_ns = cpu_time_ns().saturating_sub(cpu0);
        latencies.push(ns);
        cpu_latencies.push(cpu_ns);
        total_reused += result.reused_cache_entries;
        total_invalidated += result.invalidated_cache_entries;
        let tier = if incr.spliced_fastpath() > fastpath_before {
            "F"
        } else {
            "i"
        };

        let mut identity_ok = true;
        if identity_check {
            let mut scratch = AstArena::for_input(next.len());
            scratch.set_input(next.clone());
            let mut fresh = PortableParser::new(&grammar, &next, &mut scratch);
            let tf = Instant::now();
            let fresh_res = fresh
                .parse_with_end_pos()
                .map_err(|e| format!("fresh parse at step {i}: {e:?}"))?;
            fresh_latencies.push(tf.elapsed().as_nanos());
            identity_ok = fresh_res.end_pos == next.len()
                && deep_eq(
                    result.ast,
                    incr.retained_arena(),
                    fresh_res.value,
                    &scratch,
                    0,
                );
            if !identity_ok {
                identity_failures += 1;
            }
        }
        steps.push(json!({
            "step": i + 1,
            "ns": ns,
            "cpu_ns": cpu_ns,
            "tier": tier,
            "identity_ok": identity_ok,
        }));
        text = next;
    }

    let mut sorted = latencies.clone();
    sorted.sort_unstable();
    let mut sorted_cpu = cpu_latencies.clone();
    sorted_cpu.sort_unstable();
    let mut sorted_fresh = fresh_latencies.clone();
    sorted_fresh.sort_unstable();
    let n = sorted.len();
    Ok(json!({
        "trace": trace_path.display().to_string(),
        "source": source_path.display().to_string(),
        "source_bytes": std::fs::metadata(source_path).map(|m| m.len()).unwrap_or(0),
        "steps": n,
        "p50_ns": percentile(&sorted, 0.50),
        "p95_ns": percentile(&sorted, 0.95),
        "max_ns": sorted.last().copied().unwrap_or(0),
        "mean_ns": if n > 0 { sorted.iter().sum::<u128>() / n as u128 } else { 0 },
        "cpu_p50_ns": percentile(&sorted_cpu, 0.50),
        "cpu_p95_ns": percentile(&sorted_cpu, 0.95),
        "fresh_p50_ns": percentile(&sorted_fresh, 0.50),
        "fresh_p95_ns": percentile(&sorted_fresh, 0.95),
        "sum_ns": sorted.iter().sum::<u128>(),
        "identity_failures": identity_failures,
        "reused_cache_entries": total_reused,
        "invalidated_cache_entries": total_invalidated,
        "spliced_parses": incr.spliced_parses(),
        "spliced_fastpath": incr.spliced_fastpath(),
        "fastpath_steps": steps.iter().filter(|s| s["tier"] == "F").count(),
        "maxrss_kb": max_rss_kb(),
        "per_step": steps,
    }))
}

// ---------------------------------------------------------------------------
// Recovery lane
// ---------------------------------------------------------------------------

fn recovery_covered(envelope: &Value, input_len: usize) -> (bool, usize, Option<usize>) {
    let ok = envelope["ok"].as_bool() == Some(true);
    if ok {
        return (true, input_len, None);
    }
    let mut junk_end: usize = 0;
    if let Some(spans) = envelope["resyncs"].as_array() {
        for span in spans {
            let off = span["offset"].as_u64().unwrap_or(0) as usize;
            let resumed = span["resumed_at"].as_u64().unwrap_or(off as u64) as usize;
            junk_end += resumed.saturating_sub(off);
        }
    }
    let consumed = envelope["consumed_upto"].as_u64().unwrap_or(0) as usize;
    let mut covered_bound = consumed;
    if let Some(spans) = envelope["recovered_spans"].as_array() {
        if let Some(last) = spans.last() {
            let end = last["end"].as_u64().unwrap_or(0) as usize;
            covered_bound = covered_bound.max(end);
        }
    }
    let covered = covered_bound.saturating_sub(junk_end).min(input_len);
    let first_err = envelope["error"]["offset"].as_u64().map(|v| v as usize);
    (false, covered, first_err)
}

/// Run the recovery envelope over the corrupted JSON corpus (manifest
/// `cases`), timing each case with `rounds` samples and emitting the
/// per-case coverage/diagnostic rows plus the totals the receipt uses.
pub fn recovery_run(
    artifact_path: &Path,
    corrupted_dir: &Path,
    manifest_path: &Path,
    rounds: usize,
) -> Result<Value, String> {
    let artifact = parsanol::PargArtifact::from_path(artifact_path)
        .map_err(|e| format!("load {}: {e:?}", artifact_path.display()))?;
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(manifest_path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("manifest json: {e}"))?;
    let cases = manifest["cases"]
        .as_array()
        .ok_or_else(|| "manifest has no cases".to_string())?;
    let mut rows = Vec::new();
    let mut total_bytes = 0usize;
    let mut total_wall_ns = 0u128;
    let mut total_cpu_ns = 0u128;
    for case in cases {
        let file = case["file"].as_str().unwrap_or_default();
        let path = corrupted_dir.join(file);
        let input =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        // warm-up
        let _ = artifact.parse_shape_recovering("main", &input);
        let mut best_wall = u128::MAX;
        let mut best_cpu = u128::MAX;
        let mut last_envelope = Value::Null;
        for _ in 0..rounds.max(1) {
            let cpu0 = cpu_time_ns();
            let t = Instant::now();
            let env = artifact
                .parse_shape_recovering("main", &input)
                .map_err(|e| format!("recovering parse {file}: {e:?}"))?;
            let wall = t.elapsed().as_nanos();
            let cpu = cpu_time_ns().saturating_sub(cpu0);
            if wall < best_wall {
                best_wall = wall;
            }
            if cpu < best_cpu {
                best_cpu = cpu;
            }
            last_envelope = env;
        }
        let (ok, covered, first_err) = recovery_covered(&last_envelope, input.len());
        let site = case["corruption_sites"]
            .as_array()
            .and_then(|sites| sites.iter().filter_map(Value::as_u64).min())
            .map(|v| v as usize);
        total_bytes += input.len();
        total_wall_ns += best_wall;
        total_cpu_ns += best_cpu;
        rows.push(json!({
            "file": file,
            "class": case["class"],
            "depth": case["depth"],
            "bytes": input.len(),
            "ok": ok,
            "covered": covered,
            "first_error": first_err,
            "corruption_site": site,
            "min_wall_ns": best_wall,
            "min_cpu_ns": best_cpu,
        }));
    }
    Ok(json!({
        "corridor": "json-corrupted",
        "cases": rows,
        "case_count": rows.len(),
        "total_bytes": total_bytes,
        "total_wall_ns": total_wall_ns,
        "total_cpu_ns": total_cpu_ns,
        "maxrss_kb": max_rss_kb(),
    }))
}

/// The constrained-decoding mask lane (rs#1079): the stateful session
/// mask step over the official 28-step JSON trajectory at the given
/// vocabulary size (the `constrained_decode_bench.py` vocabulary shape:
/// all 256 single-character tokens plus `zzNNNNNN` fillers). The
/// comparator is process CPU: each round's total CPU over the trajectory
/// steps divided by the step count, min over rounds; the per-step wall
/// median is recorded alongside. `mask_for` returns the mask wire in the
/// same id-indexed form the benchmark binding emits, and an all-zero
/// mask fails the lane.
pub fn mask_run(
    artifact_path: &Path,
    entry: &str,
    vocab_size: usize,
    steps: usize,
    rounds: usize,
) -> Result<Value, String> {
    use parsanol::constrain::{SessionOracle, Token};
    let raw = std::fs::read_to_string(artifact_path).map_err(|e| format!("read artifact: {e}"))?;
    let artifact = parsanol::PargArtifact::from_json(&raw).map_err(|e| format!("artifact: {e}"))?;
    let mut vocab: Vec<Token> = Vec::with_capacity(vocab_size);
    for b in 0..256u32 {
        vocab.push(Token {
            id: b as u64,
            text: char::from_u32(b)
                .ok_or_else(|| format!("invalid scalar {b}"))?
                .to_string(),
        });
    }
    let mut i = 0usize;
    while vocab.len() < vocab_size {
        vocab.push(Token {
            id: vocab.len() as u64,
            text: format!("zz{i:06}"),
        });
        i += 1;
    }
    const DOC: &str = "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}";
    let traj: Vec<char> = DOC.chars().take(steps).collect();
    let t0 = Instant::now();
    let mut session =
        SessionOracle::new(artifact, entry, vocab).map_err(|e| format!("session open: {e}"))?;
    let compile_ns = t0.elapsed().as_nanos() as u128;
    // Warm: the first traversal pays the cold regex compiles.
    let mut warm = String::new();
    for ch in &traj {
        let _ = session.mask_for(&warm);
        warm.push(*ch);
    }
    let mut round_cpu_ns: Vec<u128> = Vec::with_capacity(rounds);
    let mut step_wall_ns: Vec<u128> = Vec::with_capacity(rounds * traj.len());
    for _ in 0..rounds {
        let mut prefix = String::new();
        let cpu0 = cpu_time_ns();
        for ch in &traj {
            let w0 = Instant::now();
            let mask = session.mask_for(&prefix);
            step_wall_ns.push(w0.elapsed().as_nanos() as u128);
            if !mask.words.iter().any(|&w| w != 0) {
                return Err(format!("empty mask at step prefix {prefix:?}"));
            }
            prefix.push(*ch);
        }
        let cpu = cpu_time_ns().saturating_sub(cpu0);
        round_cpu_ns.push(cpu / traj.len().max(1) as u128);
    }
    let cpu_min = round_cpu_ns.iter().copied().min().unwrap_or(0);
    step_wall_ns.sort_unstable();
    let wall_median = if step_wall_ns.is_empty() {
        0
    } else {
        step_wall_ns[step_wall_ns.len() / 2]
    };
    Ok(json!({
        "vocab_size": vocab_size,
        "steps": traj.len(),
        "rounds": rounds,
        "compile_ns": compile_ns,
        "cpu_ns_per_token_min": cpu_min,
        "cpu_ns_per_token_rounds": round_cpu_ns,
        "wall_ns_per_token_median": wall_median,
        "maxrss_kb": max_rss_kb(),
    }))
}
