//! rs#298 slice 4a: the compiler parity gate. Every conformance
//! artifact is a RUBY-compiled envelope; this test parses the same
//! `.parg` source with the Rust parser, compiles it with the Rust
//! compiler, and requires the atom stream and root to match the
//! Ruby-built grammar byte-for-byte (JSON equality). Drift is a
//! release blocker for both compilers.
//!
//! Slice-4b scope is merged: trivia injection (the skip declaration
//! fixtures), left-recursion tier rewriting, use-import merging, and
//! table expressions all compile to the Ruby wire.

use std::collections::BTreeMap;

use parsanol::parg::frontend::parser;
use parsanol::parg::frontend::{compile, envelope, imports};
use parsanol::parg::PargArtifact;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn artifact_tables(artifact: &Value) -> compile::Tables {
    artifact
        .get("tables")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(name, manifest)| {
                    let rows = manifest["rows"]
                        .as_array()
                        .expect("table rows")
                        .iter()
                        .map(|row| {
                            let mut cells = BTreeMap::new();
                            for (key, value) in row.as_object().expect("row object") {
                                cells.insert(
                                    key.clone(),
                                    value.as_str().unwrap_or_default().to_string(),
                                );
                            }
                            cells
                        })
                        .collect();
                    (name.clone(), rows)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("corpus")
        .join("conformance")
}

/// Fixtures that compile through no default entry (support grammars)
/// are skipped at their artifact check below.
const SKIPPED: &[(&str, &str)] = &[];

#[test]
fn rust_compiler_matches_the_ruby_atom_streams() {
    let dir = corpus_dir();
    assert!(dir.is_dir(), "conformance corpus missing");

    let mut compared = 0usize;
    let mut skipped = 0usize;
    let mut entries = std::fs::read_dir(&dir)
        .expect("corpus dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    entries.sort();

    for path in &entries {
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        if SKIPPED.iter().any(|(skip, _)| *skip == name) {
            skipped += 1;
            eprintln!("skip: {name} — slice 4b");
            continue;
        }

        let source_path = dir.join(format!("{name}.parg"));
        if !source_path.exists() {
            // A json without a sibling .parg is a compile-input member
            // case (the envelope-members matrix, ruby#420): no source
            // pair exists, so no atom stream can be re-derived — the
            // envelope test's loader duty covers it instead.
            skipped += 1;
            eprintln!("skip: {name} — json-only member case");
            continue;
        }
        let source = std::fs::read_to_string(&source_path).expect("source readable");
        let (mut parsed, mode, glue_rules, state_decls) = parser::parse_grammar_with_state(&source)
            .unwrap_or_else(|err| panic!("{name}: rust parse failed: {err}"));
        parsed.docs.extend(
            imports::merge_with_atomic(
                &mut parsed.document,
                std::slice::from_ref(&dir),
                &mut Vec::new(),
            )
            .unwrap_or_else(|err| panic!("{name}: import merge failed: {err}")),
        );
        let artifact: Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("artifact")).expect("json");
        // Support grammars (shared helpers) ship no default entry —
        // every declared entry still compiles, and multi-entry
        // grammars (the atomic fixture) compile each side of the
        // exemption separately.
        let entries: Vec<String> = match artifact["default_entry"].as_str() {
            Some(entry) => vec![entry.to_string()],
            None => artifact["entries"]
                .as_object()
                .expect("entry map")
                .keys()
                .cloned()
                .collect(),
        };
        let tables = artifact_tables(&artifact);
        for entry in &entries {
            let grammar = compile::compile_entry_mode_glue_state(
                &parsed.document,
                entry,
                &tables,
                &parsed.atomic_rules,
                mode.as_deref(),
                &glue_rules,
                &state_decls,
            )
            .unwrap_or_else(|err| panic!("{name}/{entry}: rust compile failed: {err}"));
            let got = serde_json::to_value(&grammar).expect("grammar serializes");

            let want = &artifact["entries"][entry]["grammar"];
            assert_eq!(
                got["atoms"],
                want["atoms"],
                "{name}/{entry}: atom stream drift\n  got:  {}\n  want: {}",
                serde_json::to_string_pretty(&got["atoms"]).unwrap(),
                serde_json::to_string_pretty(&want["atoms"]).unwrap()
            );
            assert_eq!(got["root"], want["root"], "{name}/{entry}: root drift");
            compared += 1;
        }
    }
    assert!(compared >= 20, "parity corpus shrank: {compared}");
    eprintln!("compiler parity: {compared} atom streams identical, {skipped} skips");
}

/// The full-envelope gate: the Rust envelope assembly matches the
/// Ruby artifact on every field except `checksum` and
/// `compiler_version` (the compiling engine's own stamps).
#[test]
fn rust_envelope_matches_the_ruby_artifacts() {
    let dir = corpus_dir();
    let mut compared = 0usize;
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("corpus dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();

    for path in &paths {
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        let artifact: Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("artifact json"))
                .expect("json");
        // A json without a sibling .parg is a compile-input member case
        // (the --model-bindings embedding, ruby#420): the embedding is
        // an input, not source output, so there is no pair to
        // re-derive. Its loader duty is verified by the conformance
        // sweep; parity applies to paired cases only.
        if !dir.join(format!("{name}.parg")).exists() {
            continue;
        }
        // Normalize CRLF checkouts (Windows): the envelope's source,
        // docs, and hashes are LF (the Ruby bake's form).
        let source = std::fs::read_to_string(dir.join(format!("{name}.parg")))
            .expect("source")
            .replace("\r\n", "\n");
        let (mut parsed, mode, glue_rules, state_decls) = parser::parse_grammar_with_state(&source)
            .unwrap_or_else(|err| panic!("{name}: rust parse failed: {err}"));
        parsed.docs.extend(
            imports::merge_with_atomic(
                &mut parsed.document,
                std::slice::from_ref(&dir),
                &mut Vec::new(),
            )
            .unwrap_or_else(|err| panic!("{name}: import merge failed: {err}")),
        );
        let tables = artifact_tables(&artifact);
        let got = envelope::build_mode_glue_state(
            &parsed,
            &tables,
            None,
            mode.as_deref(),
            &glue_rules,
            &state_decls,
        )
        .unwrap_or_else(|err| panic!("{name}: rust envelope failed: {err}"));

        let engine_stamps = ["checksum", "compiler_version", "unicode_tables"];
        // The bake receipt (ruby#443): `byte_checksum` attests the
        // committed FILE's bytes and `validated` records the bake — a
        // compile cannot reproduce either; the ruby bake's receipt is
        // what every engine LOADS and verifies.
        let bake_receipt = ["byte_checksum", "validated"];
        for (key, want) in artifact.as_object().expect("artifact object") {
            if engine_stamps.contains(&key.as_str()) || bake_receipt.contains(&key.as_str()) {
                // The engine's own stamps: the compiling engine names
                // itself (and its Unicode table source) and the
                // checksum covers the stamp.
                continue;
            }
            if key == "semantics_hash" {
                // THE cross-compiler pin (ruby#377): the committed
                // artifact is baked by the Ruby reference compiler, the
                // `got` envelope by this crate — the two hashes may
                // only agree if the canonical JSON and the producer
                // exclusion set are identical on both sides.
                assert_eq!(
                    got.get(key),
                    Some(want),
                    "{name}: cross-compiler semantics hash drifts — \
                     the canonical JSON or the producer exclusion set \
                     diverges from the Ruby compiler (ruby#377)"
                );
                continue;
            }
            if key == "edition" {
                // Artifacts baked before the numeric surface spell the
                // edition "v1"/"v2"; the levels are the same, so both
                // sides normalize (the field still gates parity).
                assert_eq!(
                    parsanol::parg::normalize_edition(got.get("edition")),
                    parsanol::parg::normalize_edition(Some(want)),
                    "{name}: edition level drifts\n  got:  {got}\n  want: {want}",
                    got =
                        serde_json::to_string(got.get("edition").unwrap_or(&Value::Null)).unwrap(),
                    want = serde_json::to_string(want).unwrap(),
                );
                continue;
            }
            assert_eq!(
                got.get(key),
                Some(want),
                "{name}: envelope field {key:?} drifts\n  got:  {}\n  want: {}",
                serde_json::to_string_pretty(got.get(key).unwrap_or(&Value::Null)).unwrap(),
                serde_json::to_string_pretty(want).unwrap()
            );
        }
        // The reverse direction: a semantic field the rust envelope
        // carries that the ruby artifact lacks is drift too (the ruby
        // bake would be missing, say, `emission`).
        for key in got.as_object().expect("got object").keys() {
            assert!(
                artifact.get(key).is_some() || engine_stamps.contains(&key.as_str()),
                "{name}: the rust envelope carries {key:?} but the ruby artifact does not"
            );
        }
        compared += 1;
    }
    assert!(compared >= 20, "parity corpus shrank: {compared}");
    eprintln!("envelope parity: {compared} envelopes identical (minus engine stamps)");
}

/// The lint gate: order_warnings match the Ruby artifacts byte-for-byte
/// across the flavor corpus (33 flavors carry non-empty lists).
#[test]
fn rust_order_warnings_match_the_ruby_flavor_corpus() {
    let artifacts = match std::env::var("PARG_ARTIFACT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => {
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
            match manifest
                .ancestors()
                .map(|ancestor| {
                    ancestor
                        .join("pubid")
                        .join("pubid-grammar")
                        .join("artifacts")
                })
                .find(|candidate| candidate.is_dir())
            {
                Some(dir) => dir,
                None => {
                    eprintln!("skip: no sibling pubid-grammar checkout");
                    return;
                }
            }
        }
    };
    let entries = std::fs::read_dir(&artifacts).expect("artifacts dir");
    // An ambient sibling predating the artifact re-bake (pubid-grammar
    // #61) carries pre-lint-change order_warnings: its adobe.json is
    // still at the 1.3.93 bake. Pinned dirs (CI) and re-baked siblings
    // assert fully; stale ambient siblings skip with guidance (the
    // parg_corpus stale-sibling pattern).
    let sibling_is_stale = std::env::var("PARG_ARTIFACT_DIR").is_err()
        && serde_json::from_str::<Value>(
            &std::fs::read_to_string(artifacts.join("adobe.json")).expect("adobe artifact"),
        )
        .expect("adobe json")["compiler_version"]
            .as_str()
            == Some("1.3.93");
    if sibling_is_stale {
        eprintln!(
            "skip: the sibling pubid-grammar checkout predates the re-bake (adobe.json is 1.3.93); refresh the checkout or set PARG_ARTIFACT_DIR"
        );
        return;
    }
    let mut checked = 0usize;
    let mut warning_carrying = 0usize;
    let mut unparsable: Vec<String> = Vec::new();
    // rs#376: an ambient sibling mid-migration (the removed `mode`
    // alias, grammars mid-edit referencing rules that do not resolve,
    // artifacts from an in-flight re-bake) is the variable between
    // runs of the same code. The parse-coverage gate already treats
    // that debt as report-only; the lint gate gets the same
    // treatment, scoped to UNPINNED siblings — a pinned
    // PARG_ARTIFACT_DIR (CI) stays fully asserting.
    let pinned = std::env::var("PARG_ARTIFACT_DIR").is_ok();
    let mut migration_debt: Vec<String> = Vec::new();
    let mut drifts: Vec<String> = Vec::new();
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    for artifact_path in &paths {
        let name = artifact_path
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let artifact: Value =
            serde_json::from_str(&std::fs::read_to_string(artifact_path).expect("artifact json"))
                .expect("json");
        let Some(source) = artifact["source"].as_str() else {
            continue;
        };
        // Slice-5 scope: the frontend's parse coverage is the
        // conformance corpus; flavors it cannot parse yet are the
        // visible worklist, listed here. A parse failure on an
        // unpinned sibling is migration debt until proven otherwise.
        let Ok(mut parsed) = parser::parse_grammar(source) else {
            unparsable.push(name.clone());
            continue;
        };
        let grammars = artifacts.parent().expect("repo root").join("grammars");
        parsed.docs.extend(
            imports::merge_with_atomic(&mut parsed.document, &[grammars], &mut Vec::new())
                .unwrap_or_else(|err| panic!("{name}: import merge failed: {err}")),
        );
        let tables = artifact_tables(&artifact);
        let compiler = match compile::compiler_for(&parsed.document, &tables, &parsed.atomic_rules)
        {
            Ok(compiler) => compiler,
            Err(err) => {
                // The sibling's grammar is mid-edit (rs#376's
                // `unknown rule "alt"` shape): an unpinned sibling
                // reports it; a pinned one asserts.
                if pinned {
                    panic!("{name}: rust compile failed: {err}");
                }
                migration_debt.push(format!("{name}: {err}"));
                continue;
            }
        };
        let got = serde_json::to_value(compiler.order_warnings()).expect("warnings serialize");
        if got != artifact["lint"]["order_warnings"] && !pinned {
            // Defer unpinned drifts: on a mid-flight sibling the
            // artifact mirror is moving, so the drift joins the
            // skip-with-guidance verdict below; a clean unpinned
            // sibling asserts its drifts at the end.
            drifts.push(format!(
                "{name}: order_warnings drift\n  got:  {}\n  want: {}",
                serde_json::to_string_pretty(&got).unwrap(),
                serde_json::to_string_pretty(&artifact["lint"]["order_warnings"]).unwrap()
            ));
        } else {
            assert_eq!(
                got,
                artifact["lint"]["order_warnings"],
                "{name}: order_warnings drift\n  got:  {}\n  want: {}",
                serde_json::to_string_pretty(&got).unwrap(),
                serde_json::to_string_pretty(&artifact["lint"]["order_warnings"]).unwrap()
            );
        }
        if !artifact["lint"]["order_warnings"]
            .as_array()
            .unwrap()
            .is_empty()
        {
            warning_carrying += 1;
        }
        checked += 1;
    }
    assert!(checked >= 10, "flavor coverage shrank: {checked}");
    assert!(
        warning_carrying >= 5,
        "warning-carrying coverage shrank: {warning_carrying}"
    );
    // An unpinned sibling carrying migration debt is mid-flight: the
    // artifact mirror cannot be authoritative while it is being
    // re-baked, so the gate skips with guidance instead of asserting
    // against a moving mirror (rs#376) — local dev keeps moving; CI's
    // pinned environment asserted everything inline above. A CLEAN
    // unpinned sibling still asserts its drifts: there they are real
    // lint deltas, not sibling noise.
    if !pinned && !migration_debt.is_empty() {
        eprintln!(
            "skip: the sibling pubid-grammar checkout is mid-migration ({}) — refresh the checkout or set PARG_ARTIFACT_DIR for the authoritative gate; deferred drifts: {:?}",
            migration_debt.join("; "),
            drifts
        );
        return;
    }
    assert!(
        drifts.is_empty(),
        "order_warnings drift on a clean sibling:\n{}",
        drifts.join("\n")
    );
    eprintln!(
        "order_warnings parity: {checked} flavors identical ({warning_carrying} carrying warnings); unparsable: {:?}; migration debt: {:?}; drifts: {:?}",
        unparsable, migration_debt, drifts
    );
}

/// The flavor-source parse coverage gate (rs#298 closeout): every
/// pubid-grammar flavor source parses with the Rust frontend.
#[test]
fn rust_parses_every_flavor_source() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let grammars = manifest
        .ancestors()
        .map(|ancestor| {
            ancestor
                .join("pubid")
                .join("pubid-grammar")
                .join("grammars")
        })
        .find(|candidate| candidate.is_dir());
    let Some(grammars) = grammars else {
        eprintln!("skip: no sibling pubid-grammar checkout");
        return;
    };
    let mut parsed = 0usize;
    let mut failures = Vec::new();
    let mut pending_mode_migration = Vec::new();
    let mut sources: Vec<PathBuf> = std::fs::read_dir(&grammars)
        .expect("grammars dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "parg"))
        .collect();
    sources.sort();
    for path in &sources {
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        let source = std::fs::read_to_string(path).expect("grammar readable");
        match parser::parse_grammar(&source) {
            Ok(_) => parsed += 1,
            Err(err) => {
                // The removed `mode` alias and the removed edition 1
                // are migration debt in pubid-grammar (tracked there),
                // not a frontend gap: the flavor list shrinks as that
                // repo converts.
                if err
                    .message
                    .contains("mode (the pre-1.3.113 alias) was removed")
                    || err.message.contains("edition 1 was removed")
                {
                    pending_mode_migration.push(name);
                } else {
                    failures.push(format!("{name}: {}", err.message));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "flavor sources the frontend cannot parse yet:\n{}",
        failures.join("\n")
    );
    if !pending_mode_migration.is_empty() {
        eprintln!(
            "flavors pending the mode-to-edition migration (pubid-grammar): {:?}",
            pending_mode_migration
        );
    }
    // The floor counts parsed flavors plus the known migration debt:
    // what must never shrink is the corpus itself, not the parsed share
    // while pubid-grammar converts.
    assert!(
        parsed + pending_mode_migration.len() >= 45,
        "flavor corpus shrank: {parsed} parsed, {} pending migration",
        pending_mode_migration.len()
    );
    eprintln!("flavor parse coverage: {parsed} sources parse");
}
/// The browser compiler's engine, natively: source -> checksummed
/// artifact -> the artifact loader -> parse. The wasm `compileSource`
/// export delegates to this exact path (site#19).
#[test]
fn compile_source_round_trips_through_the_artifact_loader() {
    let dir = corpus_dir();
    for name in ["skip_trivia", "leftrec_arith", "unicode_fold"] {
        let source = std::fs::read_to_string(dir.join(format!("{name}.parg")))
            .expect("source")
            .replace("\r\n", "\n");
        let artifact = envelope::compile_source(&source)
            .unwrap_or_else(|err| panic!("{name}: compile failed: {err}"));
        let text = serde_json::to_string(&artifact).expect("serialize");
        let loaded = PargArtifact::from_json(&text)
            .unwrap_or_else(|err| panic!("{name}: artifact rejected: {err}"));
        let entry = artifact["default_entry"].as_str().expect("default entry");
        let accept = artifact["tests"]
            .as_array()
            .and_then(|tests| {
                tests
                    .iter()
                    .find(|test| test["kind"] == "accept" || test["kind"] == "shape")
                    .and_then(|test| test["input"].as_str())
            })
            .unwrap_or_else(|| panic!("{name}: no accept case"));
        let shape = loaded
            .parse_shape(entry, accept)
            .unwrap_or_else(|err| panic!("{name}: parse failed: {err}"));
        // The shape's top level is the root capture's value: an object
        // for named roots, an array for anonymous sequences — the
        // contract is "not the null the failed parse returns".
        assert!(!shape.is_null(), "{name}: shape emitted");
    }
}

/// The numeric edition surface (ruby#357's mirror): the header takes
/// the bare integer (canonical) and the quoted alias; edition 1 was
/// removed, so its spellings reject the parse with the fix named. The
/// pre-1.3.113 `mode` alias is removed too.
#[test]
fn header_edition_spellings_canonicalize() {
    let body = "  entry main: main\n  main = \"x\"\n";
    for header in ["edition 2", "edition \"v2\""] {
        let source = format!("grammar E version \"1.0.0\" {header} {{\n{body}}}\n");
        let (_, mode) = parser::parse_grammar_with_mode(&source)
            .unwrap_or_else(|err| panic!("{header}: parse failed: {err}"));
        assert_eq!(mode.as_deref(), Some("v2"), "header {header}");
    }

    for header in ["edition 1", "edition \"v1\"", "edition \"classic\""] {
        let source = format!("grammar E version \"1.0.0\" {header} {{\n{body}}}\n");
        let err = parser::parse_grammar_with_mode(&source)
            .expect_err("edition 1 is removed and must fail the parse");
        assert!(
            err.message.contains("edition 1 was removed"),
            "the rejection names the fix: {err}"
        );
    }

    let source = format!("grammar E version \"1.0.0\" mode \"v2\" {{\n{body}}}\n");
    let err = parser::parse_grammar_with_mode(&source)
        .expect_err("mode is removed and must fail the parse");
    assert!(
        err.message.contains("edition") && err.message.contains("removed"),
        "the rejection names the fix: {err}"
    );

    // No declaration = the default level, unpinned.
    let source = format!("grammar E version \"1.0.0\" {{\n{body}}}\n");
    let (_, mode) = parser::parse_grammar_with_mode(&source).unwrap();
    assert_eq!(mode, None);

    for header in ["edition 3", "edition \"future\"", "edition"] {
        let source = format!("grammar E version \"1.0.0\" {header} {{\n{body}}}\n");
        assert!(
            parser::parse_grammar_with_mode(&source).is_err(),
            "header {header:?} must be rejected"
        );
    }
}

#[test]
fn the_envelope_records_the_edition_as_an_integer() {
    for (header, want) in [("edition 2", 2u8), ("", 2)] {
        let source = format!(
            "grammar E version \"1.0.0\" {header} {{\n  entry main: main\n  main = \"x\"\n}}\n"
        );
        let (mut parsed, mode) = parser::parse_grammar_with_mode(&source)
            .unwrap_or_else(|err| panic!("{header:?}: parse failed: {err}"));
        imports::merge_with_atomic(&mut parsed.document, &[], &mut Vec::new()).expect("merge");
        let envelope =
            envelope::build_mode(&parsed, &compile::Tables::default(), None, mode.as_deref())
                .unwrap_or_else(|err| panic!("{header:?}: compile failed: {err}"));
        assert_eq!(
            envelope["edition"],
            serde_json::json!(want),
            "header {header:?}"
        );
    }
}

/// The edition-2 wrap exempts whitespace-only character classes too
/// (ruby#352): `%x20`-style rules compile to `Re("[ … ]")` patterns,
/// and only-Str detection named every gap in the tree.
#[test]
fn whitespace_classes_stay_glue_in_edition_2() {
    let source = concat!(
        "grammar G version \"1.0.0\" edition 2 {\n",
        "  entry main: main\n",
        "  ws = %x20 / %x09\n",
        "  padding = 1*ws\n",
        "  gap = %x09-0D / %x20\n",
        "  main = word padding word2 gap word3\n",
        "  word = 1*( %x61-7A )\n",
        "  word2 = 1*( %x61-7A )\n",
        "  word3 = 1*( %x61-7A )\n",
        "}\n",
    );
    let names = named_atoms(source, "main");
    assert!(!names.iter().any(|n| n == "ws"), "names: {names:?}");
    assert!(!names.iter().any(|n| n == "padding"), "names: {names:?}");
    assert!(!names.iter().any(|n| n == "gap"), "names: {names:?}");
    assert!(names.iter().any(|n| n == "word"), "names: {names:?}");

    // A class admitting non-whitespace stays named.
    let source = concat!(
        "grammar G version \"1.0.0\" edition 2 {\n",
        "  entry main: main\n",
        "  digit = %x30-39\n",
        "  main = digit \"x\"\n",
        "}\n",
    );
    let names = named_atoms(source, "main");
    assert!(names.iter().any(|n| n == "digit"), "names: {names:?}");
}

fn named_atoms(source: &str, entry: &str) -> Vec<String> {
    let (mut parsed, mode) =
        parser::parse_grammar_with_mode(source).unwrap_or_else(|err| panic!("parse failed: {err}"));
    imports::merge_with_atomic(&mut parsed.document, &[], &mut Vec::new()).expect("merge");
    let grammar = compile::compile_entry_mode(
        &parsed.document,
        entry,
        &compile::Tables::default(),
        &parsed.atomic_rules,
        mode.as_deref(),
    )
    .unwrap_or_else(|err| panic!("compile failed: {err}"));
    let value = serde_json::to_value(&grammar).expect("serialize");
    value["atoms"]
        .as_array()
        .expect("atom stream")
        .iter()
        .filter_map(|atom| {
            atom.get("Named")
                .and_then(|named| named.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// The `glue` declaration (parsanol-ruby#364): declared rules never
/// wrap — references to them stay bare and their own bodies compile
/// unwrapped, so the whole glue chain stays anonymous.
#[test]
fn glue_declaration_keeps_the_chain_anonymous() {
    let source = concat!(
        "grammar G version \"1.0.0\" edition 2 {\n",
        "  glue ws comment\n",
        "  entry main: main\n",
        "  ws = ( 1*\" \" ) / comment\n",
        "  comment = \"//\" ( *( !%x0A any_char ) )\n",
        "  any_char = %x00-10FFFF\n",
        "  main = \"a\" ws \"b\"\n",
        "}\n",
    );
    let (mut parsed, mode, glue_rules) =
        parser::parse_grammar_with_glue(source).unwrap_or_else(|err| panic!("parse failed: {err}"));
    imports::merge_with_atomic(&mut parsed.document, &[], &mut Vec::new()).expect("merge");
    let grammar = compile::compile_entry_mode_glue(
        &parsed.document,
        "main",
        &compile::Tables::default(),
        &parsed.atomic_rules,
        mode.as_deref(),
        &glue_rules,
    )
    .unwrap_or_else(|err| panic!("compile failed: {err}"));
    let value = serde_json::to_value(&grammar).expect("serialize");
    let names: Vec<String> = value["atoms"]
        .as_array()
        .expect("atom stream")
        .iter()
        .filter_map(|atom| {
            atom.get("Named")
                .and_then(|named| named.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert!(!names.iter().any(|n| n == "ws"), "names: {names:?}");
    assert!(!names.iter().any(|n| n == "comment"), "names: {names:?}");
    assert!(!names.iter().any(|n| n == "any_char"), "names: {names:?}");

    // A bare `glue` is a parse error, matching the Ruby parser.
    let bare =
        "grammar G version \"1.0.0\" edition 2 {\n  glue\n  entry main: main\n  main = \"a\"\n}\n";
    assert!(parser::parse_grammar_with_mode(bare).is_err());
}

// ruby#377: the semantics hash is byte-stable across RE-BAKES — a
// different compiler_version (the re-bake's producer change) must move
// the checksum but not the semantics hash, so freshness gates can tell
// "newer producer" from "the grammar changed".
#[test]
fn re_bake_with_a_newer_producer_keeps_the_semantics_hash() {
    let dir = corpus_dir();
    let source = std::fs::read_to_string(dir.join("leftrec_arith.parg"))
        .expect("source")
        .replace("\r\n", "\n");
    let mut artifact = envelope::compile_source(&source).expect("compile");
    let original_semantics = artifact["semantics_hash"]
        .as_str()
        .expect("stamped")
        .to_string();
    let original_checksum = artifact["checksum"].as_str().expect("stamped").to_string();

    // The re-bake: same grammar, a NEWER producer. Recompute the
    // checksum over the re-stamped envelope exactly as the bake does
    // (checksum_hex covers everything except the checksum itself).
    let version = format!("{}.99", env!("CARGO_PKG_VERSION"));
    artifact["compiler_version"] = serde_json::Value::String(version.clone());
    artifact.as_object_mut().expect("object").remove("checksum");
    let re_checksum = parsanol::parg::checksum_hex(&artifact).expect("checksum");
    artifact["checksum"] = serde_json::Value::String(re_checksum);

    assert_ne!(
        artifact["checksum"].as_str().expect("stamped"),
        original_checksum,
        "the checksum pins the producer: a newer compiler_version must move it"
    );
    assert_eq!(
        artifact["semantics_hash"].as_str().expect("stamped"),
        original_semantics,
        "the semantics hash excludes producer metadata: identical grammar + \
         different compiler_version must keep it byte-stable"
    );

    // The loader reader: present on new artifacts, and the round-trip
    // through the artifact loader preserves it.
    let text = serde_json::to_string(&artifact).expect("serialize");
    let loaded = PargArtifact::from_json(&text).expect("artifact accepted");
    assert_eq!(
        loaded.semantics_hash(),
        Some(original_semantics.as_str()),
        "the loader exposes the semantics hash"
    );
}

/// `merge_sources`: the in-memory resolver for embedded-grammar
/// consumers — same prefixing and entry re-keying as the directory
/// resolver, no filesystem.
#[test]
fn merge_sources_resolves_use_from_an_in_memory_map() {
    use parsanol::parg::frontend::imports;

    let main = concat!(
        "use comp\n",
        "grammar M version \"1\" edition \"v2\" {\n",
        "  entry main: main\n",
        "  main = comp.word\n",
        "}\n",
    );
    let comp = concat!(
        "grammar C version \"1\" edition \"v2\" {\n",
        "  ## the component word\n",
        "  word = ( 1*( %x61-7A ) ) as w\n",
        "}\n",
    );
    let sources = BTreeMap::from([("comp".to_string(), comp.to_string())]);

    let mut document = parsanol::parg::frontend::parser::parse_grammar(main)
        .expect("main parses")
        .document;
    let docs = imports::merge_sources(&mut document, &sources, &mut Vec::new()).expect("merge");
    assert_eq!(
        docs.get("comp.word").map(String::as_str),
        Some("the component word"),
        "rule docs merge under the prefixed name"
    );
    assert!(document.uses.is_empty(), "uses clear after the merge");
    assert!(
        document.rules.iter().any(|(name, _)| name == "comp.word"),
        "the imported rule lands prefixed"
    );

    let tables = parsanol::parg::frontend::compile::Tables::default();
    let mut compiler = parsanol::parg::frontend::compile::compiler_for(&document, &tables, &[])
        .expect("compiler builds");
    let grammar = compiler
        .compile_entry_grammar("main")
        .expect("entry compiles");
    let mut arena = parsanol::portable::AstArena::for_input("abc".len());
    arena.set_input("abc".to_string());
    let mut parser = parsanol::portable::PortableParser::new(&grammar, "abc", &mut arena);
    parser.parse().expect("parses through the imported rule");
}

/// `merge_sources` reports a missing embedded source by name.
#[test]
fn merge_sources_names_the_missing_import() {
    use parsanol::parg::frontend::imports;

    let main = concat!(
        "use gone\n",
        "grammar M version \"1\" edition \"v2\" {\n",
        "  entry main: main\n",
        "  main = \"x\"\n",
        "}\n",
    );
    let mut document = parsanol::parg::frontend::parser::parse_grammar(main)
        .expect("main parses")
        .document;
    let sources = BTreeMap::new();
    let err = imports::merge_sources(&mut document, &sources, &mut Vec::new())
        .expect_err("the missing import is an error");
    assert!(
        err.message.contains("use gone"),
        "the error names the missing import: {err}"
    );
}
