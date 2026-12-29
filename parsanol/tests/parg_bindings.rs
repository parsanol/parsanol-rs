//! C7 parity gate: the Rust bindings runtime must reproduce the Ruby
//! `Parsanol::PARG::Bindings` outputs byte-for-byte. The fixture is
//! generated from Ruby (`/tmp/gen_fixture.rb` → regenerated with the
//! Ruby toolchain) and replays here unchanged.

use parsanol::PargArtifact;
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::PathBuf;

/// Where the baked pubid-grammar artifacts live: PARG_ARTIFACT_DIR when
/// set, else the host layout (parsanol-rs beside pubid/pubid-grammar).
/// None means the inputs are absent — the artifact-gated tests skip;
/// they run in the sibling layout and wherever the env is exported
/// (e.g. the cross-repo conformance CI).
fn baked_artifacts_dir() -> Option<PathBuf> {
    if let Ok(from_env) = std::env::var("PARG_ARTIFACT_DIR") {
        return Some(PathBuf::from(from_env));
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest.ancestors().skip(1) {
        let candidate = ancestor
            .join("pubid")
            .join("pubid-grammar")
            .join("artifacts");
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn fixture() -> Value {
    let text = include_str!("fixtures/parg_bindings.json");
    serde_json::from_str(text).expect("fixture is valid JSON")
}

#[test]
fn replay_ruby_fixture_cases() {
    for case in fixture()["cases"].as_array().unwrap() {
        let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
        let artifact = PargArtifact::from_json(&envelope_text)
            .unwrap_or_else(|err| panic!("{}: envelope rejected: {err}", case["grammar"]));
        let bound = artifact
            .apply_bindings(case["entry"].as_str().unwrap(), &case["shape"])
            .unwrap_or_else(|err| panic!("{}: bindings failed: {err}", case["grammar"]));
        assert_eq!(
            &bound, &case["bound"],
            "bindings diverge from Ruby for {} / {:?}",
            case["grammar"], case["input"]
        );
    }
}

#[test]
fn synthetic_array_and_preprocess_artifact() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "grammar": "Synth",
        "shape": "parsanol-tree/v2",
        "binding_version": 1,
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "part", "path": "parts[]", "type": "integer" },
                    { "capture": "code", "path": "parts[].code", "type": "string" },
                    { "capture": "raw", "path": "label", "type": "string", "preprocess": "upcase_map" }
                ]
            }
        },
        "preprocess": {
            "upcase_map": [
                { "op": "table_lookup", "table": "codes", "from": "lower", "to": "upper" }
            ]
        },
        "tables": {
            "codes": {
                "file": "codes.yaml",
                "rows": [
                    { "lower": "ab", "upper": "AB" },
                    { "lower": "cd", "upper": "CD" }
                ]
            }
        }
    });

    // Bake a valid checksum so the artifact verifies.
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();

    let shape: Value = serde_json::json!({
        "part": "1",
        "code_holder": { "part": "2", "code": "x" },
        "raw": "ab"
    });
    let bound = artifact.apply_bindings("identifier", &shape).unwrap();
    assert_eq!(
        bound,
        serde_json::json!({
            "parts": [
                { "parts[]": 1, "code": "x" },
                { "parts[]": 2 }
            ],
            "label": "AB"
        })
    );
}

#[test]
fn null_captures_bind_nothing() {
    // ts#34 / jis amd_reaffirmed: `( ["R" (*"R")] ) as amd_reaffirmed`
    // unmatched leaves `amd_reaffirmed: null` in the tree; Ruby's
    // Bindings.assign_scalar (`return if value.nil?`) and
    // assign_array (`next if value.nil?`) bind nothing for it —
    // the key is skipped, never cast to "".
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v2",
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "year", "path": "year", "type": "string" },
                    { "capture": "amd_reaffirmed", "path": "amd_reaffirmed", "type": "string" },
                    { "capture": "part", "path": "parts[].part", "type": "string" }
                ]
            }
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();

    let shape: Value = serde_json::json!({
        "year": { "value": "1997", "line": 1, "column": 12, "offset": 11, "length": 4 },
        "amd_reaffirmed": Value::Null,
        "parts": [
            { "part": Value::Null },
            { "part": { "value": "R", "line": 1, "column": 27, "offset": 26, "length": 1 } }
        ]
    });
    let bound = artifact.apply_bindings("identifier", &shape).unwrap();
    assert_eq!(
        bound,
        serde_json::json!({
            "year": "1997",
            "parts": [{}, { "part": "R" }]
        })
    );
}

#[test]
fn zero_instance_array_binding_binds_nothing() {
    // rs#370: the tree carries `parts: []` for a repetition that fired
    // zero iterations (the tgpp/bsi/jis corpus cases). The occurrence
    // path binds nothing when count == 0; the instance-pairing path
    // (ruby#381) pre-inserted the array before iterating and bound an
    // empty `parts: []` where the recorded native expectations — and
    // the pubid builders (ruby#394's resolution) — have the key
    // absent.
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v2",
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "type", "path": "type", "type": "string" },
                    { "capture": "number", "path": "number", "type": "string" },
                    { "capture": "part", "path": "parts[].part", "type": "string" }
                ]
            }
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();

    let shape: Value = serde_json::json!({
        "type": { "value": "TS", "line": 1, "column": 6, "offset": 5, "length": 2 },
        "number": { "value": "21.101", "line": 1, "column": 9, "offset": 8, "length": 6 },
        "parts": []
    });
    let bound = artifact.apply_bindings("identifier", &shape).unwrap();
    assert_eq!(
        bound,
        serde_json::json!({ "type": "TS", "number": "21.101" })
    );
}

#[test]
fn unknown_preprocess_and_tables_raise() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v2",
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "raw", "path": "label", "type": "string", "preprocess": "missing" }
                ]
            }
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
    let shape: Value = serde_json::json!({ "raw": "ab" });
    let err = artifact.apply_bindings("identifier", &shape).unwrap_err();
    assert!(matches!(err, parsanol::PargError::UnknownPreprocess(_)));
}

/// F9 v1.1 (rs#147): the declarative preprocess vocabulary gains
/// const_map, default_when_absent (hash members — scalar nulls never
/// reach the pipeline), and rename (key order preserved on the wire).
#[test]
fn preprocess_v11_ops_execute() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "grammar": "Synth",
        "shape": "parsanol-tree/v2",
        "binding_version": 2,
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "code", "path": "code", "type": "string", "preprocess": "chain" },
                    { "capture": "grp", "path": "aligned", "preprocess": "align" }
                ]
            }
        },
        "preprocess": {
            "chain": [
                { "op": "const_map", "table": "", "from": "ab", "to": "AB" },
                { "op": "const_map", "table": "", "from": "cd", "to": "CD" }
            ],
            "align": [
                { "op": "default_when_absent", "table": "", "from": "", "to": "-" },
                { "op": "rename", "table": "", "from": "sub", "to": "supplement" }
            ]
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();

    let shape: Value = serde_json::json!({
        "code": "ab",
        "grp": { "sub": null, "code": "DIS" }
    });
    let bound = artifact.apply_bindings("identifier", &shape).unwrap();
    assert_eq!(
        bound,
        serde_json::json!({
            "code": "AB",
            // default fills the nil member in place, then rename moves
            // the key KEEPING ITS POSITION (canonical JSON parity).
            "aligned": { "supplement": "-", "code": "DIS" }
        })
    );
}

/// Grow-with-minor: binding_version 2 loads; an unknown level refuses
/// at load instead of executing steps it does not know wrongly.
#[test]
fn binding_version_policy() {
    let base: Value = serde_json::json!({
        "version": "0.0.0",
        "grammar": "Synth",
        "shape": "parsanol-tree/v2",
        "entries": {}
    });
    for version in [1, 2] {
        let mut envelope = base.as_object().unwrap().clone();
        envelope.insert("binding_version".to_string(), Value::from(version));
        let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
        envelope.insert("checksum".to_string(), Value::String(checksum));
        let text = serde_json::to_string(&envelope).unwrap();
        assert!(
            PargArtifact::from_json(&text).is_ok(),
            "binding_version {version} loads"
        );
    }
    let mut envelope = base.as_object().unwrap().clone();
    envelope.insert("binding_version".to_string(), Value::from(3));
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let text = serde_json::to_string(&envelope).unwrap();
    let err = PargArtifact::from_json(&text).unwrap_err();
    assert!(matches!(
        err,
        parsanol::PargError::UnsupportedBindingVersion(3)
    ));
}

#[test]
fn nested_binding_paths_are_refused() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v2",
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "raw", "path": "a.b", "type": "string" }
                ]
            }
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();
    let shape: Value = serde_json::json!({ "raw": "ab" });
    let err = artifact.apply_bindings("identifier", &shape).unwrap_err();
    assert!(matches!(err, parsanol::PargError::NestedBindingPath { .. }));
}

#[test]
fn rust_native_parse_and_bind_matches_ruby_shape_and_bound() {
    for case in fixture()["cases"].as_array().unwrap() {
        if case["bound"]
            .as_object()
            .is_none_or(|bound| bound.is_empty())
        {
            continue; // grammars without bindings have nothing to compare
        }
        let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
        let artifact = PargArtifact::from_json(&envelope_text).unwrap();
        let entry = case["entry"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let shape = artifact
            .parse_shape(entry, input)
            .unwrap_or_else(|err| panic!("rust parse failed for {input:?}: {err}"));
        assert_eq!(
            &shape, &case["shape"],
            "rust shape diverges from Ruby for {input:?}"
        );
        let bound = artifact.apply_bindings(entry, &shape).unwrap();
        assert_eq!(&bound, &case["bound"], "bound diverges for {input:?}");
    }
}

#[test]
fn rust_runs_embedded_suites_green() {
    for case in fixture()["cases"].as_array().unwrap() {
        let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
        let artifact = PargArtifact::from_json(&envelope_text).unwrap();
        let failures = artifact.run_tests();
        assert!(
            failures.is_empty(),
            "{} embedded suite failures: {failures:?}",
            case["grammar"]
        );
    }
}

#[test]
fn schema_from_artifact_matches_contract() {
    let case = &fixture()["cases"][1]; // iso
    let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
    let artifact = PargArtifact::from_json(&envelope_text).unwrap();
    let schema = parsanol::parg::schema::from_artifact(&artifact).unwrap();
    let entry = case["entry"].as_str().unwrap();
    let fields = schema[entry]["fields"].as_object().unwrap();
    assert_eq!(fields["publisher"]["type"].as_str().unwrap(), "string");
    assert_eq!(fields["year"]["type"].as_str().unwrap(), "integer");
    assert_eq!(
        fields["publisher_name"]["preprocess"].as_str().unwrap(),
        "publisher_names"
    );
    let ts = parsanol::parg::schema::to_typescript(&schema);
    assert!(ts.contains("export interface Identifier {"));
    assert!(ts.contains("  publisherName: string;"));
}

#[test]
fn unsupported_shapes_are_refused_at_load() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v1",
        "entries": {}
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let err = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap_err();
    assert!(matches!(err, parsanol::PargError::UnsupportedShape(_)));
}

/// C13: every baked flavor artifact in pubid-grammar/artifacts runs its
/// embedded suite green on the Rust VM.
#[test]
fn every_baked_artifact_runs_green_on_the_rust_vm() {
    let Some(dir) = baked_artifacts_dir() else {
        eprintln!("skipping: baked artifacts not present (set PARG_ARTIFACT_DIR)");
        return;
    };
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).expect("artifacts dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let artifact = PargArtifact::from_json(&text)
            .unwrap_or_else(|err| panic!("{} rejected: {err}", path.display()));
        eprintln!("[sweep] {} ...", path.display());
        for test in artifact.tests() {
            eprintln!(
                "[sweep]   entry={:?} kind={:?} input={:?}",
                test.get("entry").and_then(Value::as_str),
                test.get("kind").and_then(Value::as_str),
                test.get("input").and_then(Value::as_str)
            );
        }
        let failures = artifact.run_tests();
        assert!(
            failures.is_empty(),
            "{} embedded suite failures: {failures:?}",
            path.display()
        );
        checked += 1;
    }
    assert!(checked >= 40, "expected the full flavor set, ran {checked}");
}

/// F6: all engines must render the same string from the same artifact.
#[test]
fn render_string_parity_with_ruby() {
    // the fixture's iso envelope predates the render spec; read the
    // current baked artifact
    let Some(dir) = baked_artifacts_dir() else {
        eprintln!("skipping: baked artifacts not present (set PARG_ARTIFACT_DIR)");
        return;
    };
    let artifact =
        PargArtifact::from_json(&std::fs::read_to_string(dir.join("iso.json")).unwrap()).unwrap();
    let rendered = artifact
        .render_string("identifier", "ISO 5537:2025", "default")
        .unwrap();
    assert_eq!(rendered, "ISO 5537:2025");
}

/// F7 C-ABI mapping: the wire functions round-trip through C strings.
#[test]
fn c_abi_parse_and_error_wire() {
    use parsanol::portable::{AstArena, Grammar, PortableParser};
    let case = &fixture()["cases"][1]; // iso
    let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
    let artifact = PargArtifact::from_json(&envelope_text).unwrap();
    let grammar = artifact.grammar("identifier").unwrap();
    let grammar_json = serde_json::to_string(&grammar).unwrap();

    // drive the same code path the C ABI uses via the portable engine
    let mut arena = AstArena::for_input(1 << 12);
    let mut parser = PortableParser::new(&grammar, "nonsense", &mut arena);
    let failed = parser.parse().is_err();
    let wire = parser.failure_wire();
    let _ = Grammar::from_json(&grammar_json).unwrap();
    assert!(failed);
    let (offset, expected) = wire.expect("failure wire present");
    assert_eq!(offset, 0);
    assert!(!expected.is_empty());
}

/// #906 leg 1: the C ABI tier replays the SAME fixture — every case's
/// bound map must equal the recorded Ruby `bound` value through all
/// three new entries: `parsanol_parg_apply_bindings` (shape -> bound),
/// `parsanol_parg_parse_and_bind` (input -> bound) and
/// `parsanol_parg_artifact_parse_and_bind` (the packed-artifact handle).
/// This is the parity proof for the C tier: one artifact, the same
/// attribute map the in-process runtime (and the Ruby tier it pins)
/// produces.
#[test]
fn c_abi_bindings_replay_the_ruby_fixture() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_apply_bindings, parsanol_parg_artifact_free,
        parsanol_parg_artifact_load, parsanol_parg_artifact_parse_and_bind, parsanol_parg_free,
        parsanol_parg_pack, parsanol_parg_pack_free, parsanol_parg_parse_and_bind,
    };
    fn take(ptr: *mut std::os::raw::c_char) -> String {
        assert!(!ptr.is_null());
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { parsanol_parg_free(ptr) };
        text
    }

    for case in fixture()["cases"].as_array().unwrap() {
        let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
        let envelope = CString::new(envelope_text.as_str()).unwrap();
        let entry = CString::new(case["entry"].as_str().unwrap()).unwrap();
        let input = CString::new(case["input"].as_str().unwrap()).unwrap();
        let shape = CString::new(serde_json::to_string(&case["shape"]).unwrap()).unwrap();

        // The apply half: the fixture's shape binds to the fixture's map.
        let bound = take(unsafe {
            parsanol_parg_apply_bindings(envelope.as_ptr(), entry.as_ptr(), shape.as_ptr())
        });
        let bound: Value = serde_json::from_str(&bound).expect("the C wire is JSON");
        assert_eq!(
            &bound, &case["bound"],
            "C apply_bindings diverges from Ruby for {} / {:?}",
            case["grammar"], case["input"]
        );

        // The parse half: one call takes the document text to the map.
        let bound = take(unsafe {
            parsanol_parg_parse_and_bind(envelope.as_ptr(), entry.as_ptr(), input.as_ptr())
        });
        let bound: Value = serde_json::from_str(&bound).expect("the C wire is JSON");
        assert_eq!(
            &bound, &case["bound"],
            "C parse_and_bind diverges from Ruby for {} / {:?}",
            case["grammar"], case["input"]
        );

        // A NULL entry selects the artifact's default entry, exactly
        // like parsanol_parg_parse_recovering.
        let via_default = take(unsafe {
            parsanol_parg_parse_and_bind(envelope.as_ptr(), std::ptr::null(), input.as_ptr())
        });
        let via_default: Value = serde_json::from_str(&via_default).expect("the C wire is JSON");
        assert_eq!(
            via_default, bound,
            "NULL entry must select the default for {}",
            case["grammar"]
        );

        // The packed-artifact handle (#851): pack once, load once, bind.
        let mut packed_len = 0usize;
        let packed = unsafe { parsanol_parg_pack(envelope.as_ptr(), &mut packed_len) };
        assert!(!packed.is_null(), "pack: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let packed_bytes = unsafe { std::slice::from_raw_parts(packed, packed_len) }.to_vec();
        unsafe { parsanol_parg_pack_free(packed, packed_len) };
        let artifact =
            unsafe { parsanol_parg_artifact_load(packed_bytes.as_ptr(), packed_bytes.len()) };
        assert!(!artifact.is_null(), "load: {}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let bound = take(unsafe {
            parsanol_parg_artifact_parse_and_bind(artifact, entry.as_ptr(), input.as_ptr())
        });
        unsafe { parsanol_parg_artifact_free(artifact) };
        let bound: Value = serde_json::from_str(&bound).expect("the C wire is JSON");
        assert_eq!(
            &bound, &case["bound"],
            "packed-artifact parse_and_bind diverges from Ruby for {} / {:?}",
            case["grammar"], case["input"]
        );
    }
}

/// The C bindings protocol on rejection: a rejected input is NULL with
/// the failure diagnosis in the last error, and a tampered envelope is
/// refused by the checksum gate — no silent empty maps.
#[test]
fn c_abi_bindings_rejections() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_apply_bindings, parsanol_parg_free,
        parsanol_parg_parse_and_bind,
    };
    let case = &fixture()["cases"][1]; // iso
    let envelope_text = serde_json::to_string(&case["envelope"]).unwrap();
    let envelope = CString::new(envelope_text.as_str()).unwrap();
    let entry = CString::new("identifier").unwrap();

    // A rejected input: NULL, and the last error names the failure.
    let bad = CString::new("nonsense").unwrap();
    let refused =
        unsafe { parsanol_parg_parse_and_bind(envelope.as_ptr(), entry.as_ptr(), bad.as_ptr()) };
    assert!(refused.is_null(), "a rejected input binds nothing");
    let error = unsafe { CStr::from_ptr(parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned();
    assert!(
        error.contains("Parse failed at offset"),
        "the rejection diagnosis is the failure wire's: {error}"
    );

    // A tampered envelope is refused by the checksum gate.
    let tampered =
        CString::new(envelope_text.replace("parsanol-tree/v2", "parsanol-tree/v9")).unwrap();
    let shape = CString::new(serde_json::to_string(&case["shape"]).unwrap()).unwrap();
    assert!(
        unsafe { parsanol_parg_apply_bindings(tampered.as_ptr(), entry.as_ptr(), shape.as_ptr()) }
            .is_null(),
        "a tampered envelope never binds"
    );
    unsafe { parsanol_parg_free(std::ptr::null_mut()) };
}

/// F6 derive: all engines must derive the same string.
#[test]
fn derive_string_parity_with_ruby() {
    let Some(dir) = baked_artifacts_dir() else {
        eprintln!("skipping: baked artifacts not present (set PARG_ARTIFACT_DIR)");
        return;
    };
    let artifact =
        PargArtifact::from_json(&std::fs::read_to_string(dir.join("iso.json")).unwrap()).unwrap();
    let derived = artifact
        .derive_string("identifier", "ISO 5537:2025", "urn")
        .unwrap();
    assert_eq!(derived, "urn:iso:std:5537:2025");
}

// ruby#383: the (any) cast reduces to the plain cross-engine shape —
// wire capture leaves render as their value's text, groups as
// string-keyed plain objects — identical to the Ruby Bindings output.
#[test]
fn any_binding_reduces_to_the_plain_shape() {
    let envelope: Value = serde_json::json!({
        "version": "0.0.0",
        "shape": "parsanol-tree/v2",
        "entries": {
            "identifier": {
                "root": "identifier",
                "grammar": {},
                "bindings": [
                    { "capture": "name", "path": "name", "type": "any" },
                    { "capture": "group", "path": "group", "type": "any" }
                ]
            }
        }
    });
    let mut envelope = envelope.as_object().unwrap().clone();
    let checksum = parsanol::parg::checksum_hex(&Value::Object(envelope.clone())).unwrap();
    envelope.insert("checksum".to_string(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap()).unwrap();

    let shape: Value = serde_json::json!({
        "name": { "value": "ABC", "offset": 0, "length": 3, "line": 1, "column": 1 },
        "group": { "num": { "value": "12", "offset": 4, "length": 2, "line": 1, "column": 5 } }
    });
    let bound = artifact.apply_bindings("identifier", &shape).unwrap();
    assert_eq!(
        bound,
        serde_json::json!({
            "name": "ABC",
            "group": { "num": "12" }
        })
    );
}

/// parsanol-rs#1119: the space-separated adopted chain the BSI catalogue
/// prints (`BS ISO IEC 80079-34:2020`, `BS EN IEC IEEE 60534-1:2016`)
/// and the three-body family, spaced or slashed, parse on the Rust engine
/// with the `adopted_string` capture the Ruby reference produces
/// (pubid#934). The bsi artifact's embedded suite carries the attested
/// spellings too; this pins the capture on the same artifact.
#[test]
fn bsi_spaced_adopted_chain_matches_the_ruby_capture() {
    let Some(dir) = baked_artifacts_dir() else {
        eprintln!("skipping: baked artifacts not present (set PARG_ARTIFACT_DIR)");
        return;
    };
    let path = dir.join("bsi.json");
    if !path.is_file() {
        eprintln!("skipping: {} not present", path.display());
        return;
    }
    let artifact = PargArtifact::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let entry = artifact.default_entry().unwrap_or("identifier");
    for (input, adopted) in [
        ("BS ISO IEC 80079-34:2020", "ISO IEC 80079-34:2020"),
        ("BS EN IEC IEEE 60534-1:2016", "EN IEC IEEE 60534-1:2016"),
        ("BS ISO/IEC 80079-34:2020", "ISO/IEC 80079-34:2020"),
        ("BS EN IEC/IEEE 60534-1:2016", "EN IEC/IEEE 60534-1:2016"),
        ("BS ISO IEC IEEE 24765:2010", "ISO IEC IEEE 24765:2010"),
        ("BS ISO/IEC IEEE 24765:2010", "ISO/IEC IEEE 24765:2010"),
    ] {
        let shape = artifact
            .parse_shape(entry, input)
            .unwrap_or_else(|err| panic!("{input}: rejected: {err}"));
        let bound = artifact
            .apply_bindings(entry, &shape)
            .unwrap_or_else(|err| panic!("{input}: bindings failed: {err}"));
        assert_eq!(bound["publisher"], "BS", "{input}");
        assert_eq!(bound["adopted_string"], adopted, "{input}");
    }
}
