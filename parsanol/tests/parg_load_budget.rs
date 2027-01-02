//! The EXPRESS-sized artifact load gate (rs#1009): compile-time metadata
//! (`lint`, `source`, `docs`, `tests`) is skipped on the load path, a
//! metadata-stripped runtime artifact loads identically with its own
//! checksum, and the cold load stays inside its budget.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::Instant;

use parsanol::parg::PargArtifact;
use serde_json::{json, Value};

/// The synthetic EXPRESS-sized grammar: 128 statement rules over a
/// shared expression vocabulary (the shape the issue calls EXPRESS-sized;
/// the compiled runtime artifact is ~224 KB).
const RULES: usize = 128;

fn express_source() -> String {
    let mut s = String::new();
    s.push_str("grammar ExpressSized version \"1.0.0\" edition \"v2\" {\n\n");
    s.push_str("  ws = 1*( %x20 / %x09 / %x0A / %x0D )\n");
    s.push_str("  letter = %x41-5A / %x61-7A\n");
    s.push_str("  digit = %x30-39\n");
    s.push_str("  ident = 1*( letter / digit / %x5F )\n");
    s.push_str("  reference = ident *( \".\" ident )\n");
    s.push_str("  string = \"\\\"\" *( %x20-21 / %x23-5B / %x5D-7E ) \"\\\"\"\n");
    s.push_str("  number = [ \"-\" ] 1*digit [ \".\" 1*digit ]\n");
    s.push_str("  expr = string / number / reference / \"(\" ws [ expr *( ws \",\" ws expr ) ] ws \")\"\n\n");
    for i in 0..RULES {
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
    for i in 0..RULES {
        let _ = write!(s, " rule_{i:03}");
    }
    s.push_str("\n  doc = 1*block\n\n  entry main: doc\n}\n");
    s
}

fn express_input() -> String {
    let mut s = String::new();
    for i in 0..RULES {
        let _ = writeln!(s, "ENTITY_{i:03} item_{i} = \"value {i}\" ;");
    }
    s
}

/// The lint payload: the compile-time order-dependence warnings whose
/// bulk dominated the EXPRESS artifact before the keyword-trie fix
/// (7,503 entries, ~800 KB of JSON text).
fn express_lint() -> Value {
    let warnings: Vec<Value> = (0..7503)
        .map(|i| {
            Value::String(format!(
                "rule rule_{:03}: branches {} and {} are order-dependent \
                 (shared first bytes; ordered choice is decisive)",
                i % RULES,
                1 + i % 3,
                2 + i % 3
            ))
        })
        .collect();
    json!({"order_warnings": warnings})
}

/// The canonical checksum over the envelope minus its digest keys.
fn resign(envelope: &mut Value) {
    if let Some(obj) = envelope.as_object_mut() {
        obj.remove("checksum");
        obj.remove("byte_checksum");
    }
    let checksum = parsanol::parg::checksum_hex(envelope).expect("checksums");
    envelope["checksum"] = Value::String(checksum);
}

/// Seal an envelope with the byte tier (parsanol-ruby#443): the
/// placeholder is 64 zeros; the stored digest replaces it.
fn seal(envelope: &mut Value) -> String {
    envelope["byte_checksum"] = Value::String("0".repeat(64));
    let zero_text = serde_json::to_string(envelope).expect("serializes");
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(zero_text.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    envelope["byte_checksum"] = Value::String(format!("sha256:{hex}"));
    serde_json::to_string(envelope).expect("serializes")
}

struct Fixture {
    /// The full sealed envelope (metadata and `byte_checksum` included).
    full: Value,
    /// The sealed legacy artifact text (byte tier).
    sealed_text: String,
    /// The stripped runtime artifact text (its own canonical checksum).
    stripped_text: String,
    lint: Value,
    input: String,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let source = express_source();
        let mut envelope = parsanol::parg::frontend::envelope::compile_source(&source)
            .expect("the synthetic EXPRESS-sized grammar compiles");
        let input = express_input();
        let lint = express_lint();
        let object = envelope.as_object_mut().expect("envelope object");
        object.insert("lint".to_string(), lint.clone());
        object.insert(
            "docs".to_string(),
            json!({"rule_000": "the first entity statement rule"}),
        );
        object.insert(
            "tests".to_string(),
            json!([
                {"entry": "main", "kind": "accept", "input": input},
                {"entry": "main", "kind": "reject", "input": "NOPE"},
            ]),
        );
        resign(&mut envelope);
        let mut sealed = envelope.clone();
        let sealed_text = seal(&mut sealed);
        let stripped_text =
            PargArtifact::strip_metadata_json(&sealed_text).expect("strips the sealed artifact");
        Fixture {
            full: sealed,
            sealed_text,
            stripped_text,
            lint,
            input,
        }
    })
}

/// Drop the `rule_path: [...], ` segment of a ParseWire Debug string.
fn without_rule_path(text: &str) -> String {
    let Some(start) = text.find("rule_path: [") else {
        return text.to_string();
    };
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut end = start;
    for (i, &b) in bytes[start..].iter().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    end = start + i + 1;
                    break;
                }
            }
            _ => {}
        }
    }
    let mut rest = end;
    if text[rest..].starts_with(", ") {
        rest += 2;
    }
    format!("{}{}", &text[..start], &text[rest..])
}

fn shape_text(artifact: &PargArtifact, input: &str) -> Result<String, String> {
    match artifact.parse_shape("main", input) {
        Ok(tree) => Ok(serde_json::to_string(&tree).expect("serializes")),
        Err(err) => Err(format!("{err:?}")),
    }
}

/// rs#1009: the sealed artifact's metadata is skipped at load — absent
/// from the runtime envelope until asked — and the whole tree still
/// reassembles exactly.
#[test]
fn compile_time_metadata_is_skipped_at_load_and_lazily_restored() {
    let fx = fixture();
    assert!(
        fx.sealed_text.len() > 900_000,
        "the fixture carries EXPRESS-sized metadata, got {} bytes",
        fx.sealed_text.len()
    );
    let artifact = PargArtifact::from_json(&fx.sealed_text).expect("the sealed artifact loads");
    assert!(artifact.metadata_skipped(), "metadata is skipped at load");
    assert_eq!(artifact.checksum(), fx.full["checksum"].as_str());
    assert_eq!(artifact.source_hash(), fx.full["source_hash"].as_str());
    assert_eq!(
        artifact.semantics_hash(),
        fx.full["semantics_hash"].as_str()
    );

    // The metadata fields decode lazily and are the originals.
    assert_eq!(artifact.source(), fx.full["source"].as_str());
    assert_eq!(
        artifact.tests(),
        fx.full["tests"].as_array().unwrap().as_slice()
    );
    assert!(
        artifact.run_tests().is_empty(),
        "the embedded tests are green"
    );

    // The whole envelope reassembles in the original member order.
    assert_eq!(artifact.envelope_value(), &fx.full);
    let original: Vec<&String> = fx.full.as_object().unwrap().keys().collect();
    let restored: Vec<&String> = artifact
        .envelope_value()
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(
        restored, original,
        "the top-level member order is the JSON's"
    );
}

/// rs#1009: the stripped runtime artifact has its own checksum and byte
/// seal and loads identically — every tree byte-identical, the pairing
/// fields untouched.
#[test]
fn a_stripped_runtime_artifact_loads_identically_with_its_own_checksum() {
    let fx = fixture();
    let legacy = PargArtifact::from_json(&fx.sealed_text).expect("legacy loads");
    let stripped = PargArtifact::from_json(&fx.stripped_text).expect("stripped loads");
    assert!(!stripped.metadata_skipped());
    assert!(fx.stripped_text.len() < fx.sealed_text.len() / 4);
    assert_ne!(
        stripped.checksum(),
        legacy.checksum(),
        "the stripped artifact carries its own checksum"
    );
    assert!(stripped.checksum().unwrap().starts_with("sha256:"));
    assert_eq!(stripped.source_hash(), legacy.source_hash());
    assert_eq!(stripped.semantics_hash(), legacy.semantics_hash());
    assert_eq!(stripped.entry_names(), legacy.entry_names());

    let stripped_value: Value = serde_json::from_str(&fx.stripped_text).unwrap();
    assert!(
        stripped_value.get("byte_checksum").is_some(),
        "the stripped runtime text is re-sealed with the byte tier"
    );
    for field in parsanol::parg::metadata::METADATA_FIELDS {
        assert!(
            stripped_value.get(field).is_none(),
            "{field} is absent from the runtime artifact"
        );
    }
    assert_eq!(stripped.source(), None);
    assert!(stripped.tests().is_empty());

    // Byte-identical wire trees on accept and reject.
    assert_eq!(
        shape_text(&stripped, &fx.input),
        shape_text(&legacy, &fx.input)
    );
    // Reject wire: identical except the rule_path — the stripped artifact
    // carries no source, so rule names cannot be derived (rs#1010 keeps
    // rule_path empty there); offset/expected/ranked/code/message match.
    let legacy_err = shape_text(&legacy, "NOPE").expect_err("legacy rejects");
    let stripped_err = shape_text(&stripped, "NOPE").expect_err("stripped rejects");
    assert!(stripped_err.contains("rule_path: []"));
    assert_eq!(
        without_rule_path(&stripped_err),
        without_rule_path(&legacy_err)
    );
    assert_eq!(
        stripped.entry_grammar_json("main"),
        legacy.entry_grammar_json("main")
    );
    assert_eq!(stripped.terminal_vocabulary(), legacy.terminal_vocabulary());

    // Checksum pairing: a bindings artifact emitted from the full
    // envelope still pairs with the stripped runtime artifact (the
    // grammar/version/source_hash pins are runtime fields, kept).
    let bindings_payload =
        parsanol::parg::bindings_artifact::bindings_envelope(&fx.full, "rs").expect("emits");
    let bindings = parsanol::parg::bindings_artifact::PargBindingsArtifact::from_value(
        bindings_payload,
        Some("rs"),
    )
    .expect("the bindings artifact verifies");
    let shape = stripped.parse_shape("main", &fx.input).expect("parses");
    let _ = bindings
        .apply(&stripped, "main", &shape)
        .expect("the stripped artifact still pairs with its bindings artifact");

    // The stripped artifact's own checksum and byte seal verify; a
    // tampered stripped byte refuses through the byte tier.
    assert!(fx.stripped_text.contains("ExpressSized"));
    let damaged = fx.stripped_text.replacen("ExpressSized", "ExpressSizeX", 1);
    assert_ne!(damaged, fx.stripped_text);
    match PargArtifact::from_json(&damaged) {
        Err(parsanol::parg::PargError::ChecksumMismatch { .. }) => {}
        other => panic!("expected the byte tier to refuse the flip, got {other:?}"),
    }
}

/// rs#1009: the lint sidecar is bound to the stripped artifact's
/// checksum and carries the omitted lint payload unchanged
/// (parsanol-ruby#650 `parg.lint-meta`).
#[test]
fn the_lint_sidecar_pairs_with_the_stripped_runtime_artifact() {
    let fx = fixture();
    let (text, sidecar) =
        PargArtifact::strip_metadata_with_lint_sidecar(&fx.sealed_text).expect("strips");
    assert_eq!(text, fx.stripped_text);
    let sidecar = sidecar.expect("the artifact carried lint");
    assert!(sidecar.ends_with('\n'));
    let parsed: Value = serde_json::from_str(&sidecar).expect("sidecar is JSON");
    let stripped = PargArtifact::from_json(&text).expect("stripped loads");
    assert_eq!(parsed["kind"], "parg.lint-meta");
    assert_eq!(parsed["schema_version"], parsanol::parg::SCHEMA_VERSION);
    assert_eq!(parsed["artifact_checksum"], stripped.checksum().unwrap());
    assert_eq!(parsed["lint"], fx.lint);
    let keys: Vec<&str> = parsed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["artifact_checksum", "kind", "lint", "schema_version"]
    );
}

/// rs#1009: legacy sealed artifacts with lint/source still load, parse
/// and expose their metadata (lazily); a false byte-checksum hint falls
/// back to the full-tree parse for the canonical tier.
#[test]
fn a_legacy_artifact_with_lint_and_source_still_loads() {
    let fx = fixture();
    let legacy = PargArtifact::from_json(&fx.sealed_text).expect("legacy loads");
    assert!(legacy.parse_shape("main", &fx.input).is_ok());
    // The lint field is present in the whole tree, decoded on demand.
    assert_eq!(legacy.envelope_value()["lint"], fx.lint);

    // Unsealed legacy artifact: the canonical tier covers the metadata,
    // so the full tree parses (and loads).
    let mut unsealed_value = fx.full.clone();
    unsealed_value
        .as_object_mut()
        .unwrap()
        .remove("byte_checksum");
    resign(&mut unsealed_value);
    let unsealed = serde_json::to_string(&unsealed_value).unwrap();
    let artifact = PargArtifact::from_json(&unsealed).expect("unsealed legacy loads");
    assert!(!artifact.metadata_skipped());
    assert_eq!(artifact.envelope_value(), &unsealed_value);

    // A false-positive raw byte_checksum hint (a nested key of the same
    // name) must not skip metadata without a verified byte tier: the
    // loader falls back to the full parse and verifies canonically.
    let mut hinted = unsealed_value.clone();
    hinted.as_object_mut().unwrap().insert(
        "extra".to_string(),
        json!({"byte_checksum": "sha256:deadbeef"}),
    );
    resign(&mut hinted);
    let text = serde_json::to_string(&hinted).unwrap();
    let artifact = PargArtifact::from_json(&text).expect("hinted envelope loads");
    assert!(!artifact.metadata_skipped());
    assert_eq!(artifact.source(), hinted["source"].as_str());
}

/// rs#1009: packed artifacts carry the metadata as lazy blocks (index
/// format 2), skip it at load, and reassemble the same tree.
#[test]
fn packed_artifacts_skip_metadata_and_round_trip() {
    let fx = fixture();
    let bytes = PargArtifact::pack(&fx.sealed_text).expect("packs");
    let packed = PargArtifact::from_bytes(&bytes).expect("packed loads");
    assert!(packed.is_packed());
    assert!(packed.metadata_skipped());
    let json = PargArtifact::from_json(&fx.sealed_text).expect("json loads");
    assert_eq!(packed.envelope_value(), json.envelope_value());
    assert_eq!(
        shape_text(&packed, &fx.input),
        shape_text(&json, &fx.input),
        "packed and JSON trees are byte-identical"
    );
    // The small envelope still carries the metadata members (decoded on
    // this ask), without the entry grammar bodies.
    let small = packed.small_envelope();
    assert!(small.get("lint").is_some() && small.get("tests").is_some());
    assert!(small["entries"]["main"].get("grammar").is_none());

    // Stripped runtime artifact packed: no metadata blocks at all.
    let stripped_packed = PargArtifact::pack(&fx.stripped_text).expect("stripped packs");
    let packed = PargArtifact::from_bytes(&stripped_packed).expect("packed stripped loads");
    assert!(!packed.metadata_skipped());
    assert_eq!(
        packed.checksum(),
        json_stripped_checksum(&fx.stripped_text).as_deref()
    );
}

fn json_stripped_checksum(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).expect("json");
    value["checksum"].as_str().map(str::to_string)
}

/// rs#1007/#1009: the schema_version gate runs on the skipped and
/// stripped paths alike.
#[test]
fn schema_version_checks_are_unaffected_by_metadata_skipping() {
    let fx = fixture();
    // Sealed artifact with an unsupported schema_version refuses through
    // the skipping path.
    let mut bad = fx.full.clone();
    bad["schema_version"] = json!("2.0.0");
    resign(&mut bad);
    let sealed = seal(&mut bad);
    match PargArtifact::from_json(&sealed) {
        Err(parsanol::parg::PargError::UnsupportedSchemaVersion(version)) => {
            assert_eq!(version, "2.0.0")
        }
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
    // Malformed schema_version refuses too.
    let mut malformed = fx.full.clone();
    malformed["schema_version"] = json!("1.0");
    resign(&mut malformed);
    let sealed = seal(&mut malformed);
    assert!(matches!(
        PargArtifact::from_json(&sealed),
        Err(parsanol::parg::PargError::UnsupportedSchemaVersion(_))
    ));
    // The stripped artifact keeps its schema_version and loads.
    let stripped = PargArtifact::from_json(&fx.stripped_text).expect("stripped loads");
    assert_eq!(stripped.schema_version(), Some("1.0.0"));
}

/// The documented release cold-load budget: a floor plus a per-KB
/// allowance. The EXPRESS-sized measurement and the budget table live in
/// `benchmarks/published/results/2026-12-18-artifact-metadata-load.md`.
const LOAD_FLOOR_MS: f64 = 2.0;
const LOAD_MS_PER_KB: f64 = 0.02;
const PACKED_FLOOR_MS: f64 = 0.5;
const PACKED_MS_PER_KB: f64 = 0.002;

/// rs#1009: the documented cold-load budget on the EXPRESS-sized
/// artifact (~1 MB with ~800 KB of lint metadata). Generous for debug
/// test builds and loaded hosts (debug runs at ~20x release).
#[test]
fn express_sized_load_stays_within_budget() {
    let fx = fixture();
    // Warm the fixture once, then time a cold load of the sealed text.
    let start = Instant::now();
    let artifact = PargArtifact::from_json(&fx.sealed_text).expect("loads");
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(artifact.metadata_skipped());
    let bytes = fx.sealed_text.len() as f64;
    // Debug builds pay unoptimised serde/alloc costs; debug legs vary widely
    // (Windows 24.5 ms, macos-15-intel 38.3 ms on the packed EXPRESS load
    // in debug) — x200 keeps this a catastrophic-regression gate only.
    let scale = if cfg!(debug_assertions) { 200.0 } else { 1.0 };
    let budget_ms = scale * (LOAD_FLOOR_MS + LOAD_MS_PER_KB * bytes / 1024.0);
    assert!(
        elapsed_ms <= budget_ms,
        "EXPRESS-sized sealed load took {elapsed_ms:.2} ms, budget {budget_ms:.2} ms \
         ({} bytes)",
        fx.sealed_text.len()
    );
    // A stripped runtime artifact is within the same budget.
    let start = Instant::now();
    let stripped = PargArtifact::from_json(&fx.stripped_text).expect("stripped loads");
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(!stripped.metadata_skipped());
    let budget_ms =
        scale * (LOAD_FLOOR_MS + LOAD_MS_PER_KB * fx.stripped_text.len() as f64 / 1024.0);
    assert!(
        elapsed_ms <= budget_ms,
        "EXPRESS-sized stripped load took {elapsed_ms:.2} ms, budget {budget_ms:.2} ms"
    );

    // Packed runtime artifact: the compact carrier's cold-load budget.
    let packed = PargArtifact::pack(&fx.stripped_text).expect("the stripped artifact packs");
    let start = Instant::now();
    let loaded = PargArtifact::from_bytes(&packed).expect("the packed artifact loads");
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(loaded.is_packed());
    let budget_ms = scale * (PACKED_FLOOR_MS + PACKED_MS_PER_KB * packed.len() as f64 / 1024.0);
    assert!(
        elapsed_ms <= budget_ms,
        "EXPRESS-sized packed load took {elapsed_ms:.2} ms, budget {budget_ms:.2} ms"
    );
}
