//! C-ABI differential: the recovery export returns the SAME envelope the
//! artifact-level `parse_shape_recovering` (the wasm wire) returns —
//! including the spans of declared `resync` policies.

use parsanol::parg::PargArtifact;
use std::ffi::{CStr, CString};

fn corpus_dir() -> Option<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()?
        .join("corpus")
        .join("conformance");
    dir.is_dir().then_some(dir)
}

fn take(ptr: *mut std::os::raw::c_char) -> String {
    assert!(!ptr.is_null());
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { parsanol::ffi::c::parsanol_parg_free(ptr) };
    text
}

/// The packed-artifact ABI (format v2): `parsanol_parg_pack` verifies a
/// JSON artifact and packs it, `parsanol_parg_artifact_load` verifies the
/// bytes, and an entry prepared from the loaded artifact parses exactly
/// like the same entry prepared from its grammar JSON. A flipped byte
/// refuses with NULL and the last error.
#[test]
fn c_abi_packed_artifact_matches_the_json_path() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_artifact_free, parsanol_parg_artifact_load,
        parsanol_parg_artifact_prepare, parsanol_parg_grammar_free, parsanol_parg_grammar_prepare,
        parsanol_parg_pack, parsanol_parg_pack_free, parsanol_parg_parse_prepared,
    };
    let Some(dir) = corpus_dir() else {
        eprintln!("skipping: corpus not present outside the workspace");
        return;
    };
    let text = std::fs::read_to_string(dir.join("recovery_resync_declared.json"))
        .expect("artifact readable");
    let reference = PargArtifact::from_json(&text).expect("the JSON verifies");
    let json = CString::new(text).expect("NUL-free JSON");
    let entry = CString::new(reference.default_entry().expect("default entry")).expect("entry");

    let mut len = 0usize;
    let packed = unsafe { parsanol_parg_pack(json.as_ptr(), &mut len) };
    assert!(!packed.is_null(), "pack: {}", unsafe {
        CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
    });
    assert!(
        len > 44,
        "a packed artifact carries its header, got {len} bytes"
    );
    let bytes = unsafe { std::slice::from_raw_parts(packed, len) }.to_vec();
    unsafe { parsanol_parg_pack_free(packed, len) };

    let artifact = unsafe { parsanol_parg_artifact_load(bytes.as_ptr(), bytes.len()) };
    assert!(!artifact.is_null(), "load: {}", unsafe {
        CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
    });
    // The accessors a runtime builds on: the small envelope carries every
    // member but the grammar bodies; the whole envelope is the JSON's.
    // Both read here, before the handle is freed below.
    let small: serde_json::Value = serde_json::from_str(&take(unsafe {
        parsanol::ffi::c::parsanol_parg_artifact_small_envelope_json(artifact)
    }))
    .expect("the small envelope is JSON");
    let whole: serde_json::Value = serde_json::from_str(&take(unsafe {
        parsanol::ffi::c::parsanol_parg_artifact_envelope_json(artifact)
    }))
    .expect("the whole envelope is JSON");
    assert!(
        small["entries"]
            .as_object()
            .unwrap()
            .values()
            .all(|entry| entry.get("grammar").is_none()),
        "the grammar bodies stay out of the small envelope"
    );
    assert!(small.get("tests").is_some() && small.get("checksum").is_some());
    assert_eq!(
        whole,
        *reference.envelope_value(),
        "the whole tree is the JSON's"
    );
    let prepared = unsafe { parsanol_parg_artifact_prepare(artifact, entry.as_ptr()) };
    assert!(!prepared.is_null(), "prepare: {}", unsafe {
        CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
    });
    unsafe { parsanol_parg_artifact_free(artifact) };

    let grammar_json = CString::new(
        serde_json::to_string(
            &serde_json::to_value(reference.grammar(entry.to_str().unwrap()).unwrap()).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let reference_prepared = unsafe { parsanol_parg_grammar_prepare(grammar_json.as_ptr()) };
    assert!(!reference_prepared.is_null());

    let input = CString::new("a=1;b=2;c=3;").unwrap();
    let via_packed = take(unsafe { parsanol_parg_parse_prepared(prepared, input.as_ptr()) });
    let via_json =
        take(unsafe { parsanol_parg_parse_prepared(reference_prepared, input.as_ptr()) });
    assert_eq!(via_packed, via_json);
    assert_ne!(via_packed, "", "the sample parses");
    unsafe {
        parsanol_parg_grammar_free(prepared);
        parsanol_parg_grammar_free(reference_prepared);
    }

    let mut damaged = bytes.clone();
    *damaged.last_mut().unwrap() ^= 0x01;
    let refused = unsafe { parsanol_parg_artifact_load(damaged.as_ptr(), damaged.len()) };
    assert!(refused.is_null(), "a flipped byte must refuse");
    assert!(unsafe {
        !CStr::from_ptr(parsanol_c_last_error())
            .to_string_lossy()
            .is_empty()
    });
}

#[test]
fn c_abi_recovery_matches_the_artifact_wire() {
    let Some(dir) = corpus_dir() else {
        eprintln!("skipping: corpus not present outside the workspace");
        return;
    };

    let path = dir.join("recovery_resync_declared.json");
    let text = std::fs::read_to_string(&path).expect("artifact readable");
    let artifact = PargArtifact::from_json(&text).expect("artifact verifies");
    let entry = artifact.default_entry().expect("default entry").to_string();
    let input = "a=1;b=2;@@junk@@;c=3;d=4;";

    let reference = artifact
        .parse_shape_recovering(&entry, input)
        .expect("recovery wire");

    let envelope = CString::new(text).unwrap();
    let entry_c = CString::new(entry).unwrap();
    let input_c = CString::new(input).unwrap();

    let wire = take(unsafe {
        parsanol::ffi::c::parsanol_parg_parse_recovering(
            envelope.as_ptr(),
            entry_c.as_ptr(),
            input_c.as_ptr(),
        )
    });
    let wire: serde_json::Value = serde_json::from_str(&wire).expect("C wire is valid JSON");

    // Canonical comparison: the C ABI's envelope equals the artifact-level
    // wire (the wasm reference), canonical-form rendered.
    let expected = parsanol::parg::canonical_json(&reference).expect("canonical");
    let actual = parsanol::parg::canonical_json(&wire).expect("canonical");
    assert_eq!(
        actual, expected,
        "C recovery wire diverged from the artifact wire"
    );

    // And the declared resync span is the pinned one.
    let spans = wire["resyncs"].as_array().expect("resyncs array");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["skipped"], "@@junk@@;");
    assert_eq!(spans[0]["offset"], 8);
    assert_eq!(spans[0]["resumed_at"], 17);
}

#[test]
fn c_abi_null_entry_selects_the_default() {
    let Some(dir) = corpus_dir() else {
        eprintln!("skipping: corpus not present outside the workspace");
        return;
    };
    let text =
        std::fs::read_to_string(dir.join("recovery_resync_declared.json")).expect("readable");
    let envelope = CString::new(text).unwrap();
    let input = CString::new("a=1;b=2;").unwrap();

    let with_entry = CString::new("main").unwrap();
    let named = take(unsafe {
        parsanol::ffi::c::parsanol_parg_parse_recovering(
            envelope.as_ptr(),
            with_entry.as_ptr(),
            input.as_ptr(),
        )
    });
    let default = take(unsafe {
        parsanol::ffi::c::parsanol_parg_parse_recovering(
            envelope.as_ptr(),
            std::ptr::null(),
            input.as_ptr(),
        )
    });
    assert_eq!(named, default);
}

/// The constrained-decoder export through the C ABI returns the same
/// bytes as the artifact-level lowering (the Rust-authoritative
/// export; Python inherits it through this surface), and an unknown
/// target names itself in last_error.
#[test]
fn c_abi_export_matches_the_artifact_lowering() {
    let Some(dir) = corpus_dir() else {
        eprintln!("skipping: corpus not present outside the workspace");
        return;
    };

    let text =
        std::fs::read_to_string(dir.join("recovery_resync_declared.json")).expect("artifact");
    let artifact = PargArtifact::from_json(&text).expect("artifact verifies");
    let envelope = CString::new(text).unwrap();

    for (target_name, target, recovery) in [
        (
            "xgrammar",
            parsanol::parg::export::ExportTarget::Xgrammar,
            0,
        ),
        (
            "xgrammar",
            parsanol::parg::export::ExportTarget::Xgrammar,
            1,
        ),
        (
            "llguidance",
            parsanol::parg::export::ExportTarget::Llguidance,
            0,
        ),
        (
            "llguidance",
            parsanol::parg::export::ExportTarget::Llguidance,
            1,
        ),
    ] {
        let reference = artifact
            .export(target, recovery != 0)
            .unwrap_or_else(|e| panic!("{target_name} export must lower: {e}"));
        let target_c = CString::new(target_name).unwrap();
        let out = take(unsafe {
            parsanol::ffi::c::parsanol_parg_export(envelope.as_ptr(), target_c.as_ptr(), recovery)
        });
        assert_eq!(
            out, reference,
            "{target_name} recovery={recovery} bytes diverge"
        );
    }

    let bad = CString::new("gbnf").unwrap();
    let out = unsafe { parsanol::ffi::c::parsanol_parg_export(envelope.as_ptr(), bad.as_ptr(), 0) };
    assert!(out.is_null(), "an unknown target must fail");
    let error = take_last_error();
    assert!(
        error.contains("unknown export target"),
        "error names the target: {error}"
    );
}

/// The artifact-handle recovery door returns BYTE-IDENTICAL envelopes to the
/// envelope door (`parsanol_parg_parse_recovering`) on every kind of
/// outcome — an accepted input, a rejection that resyncs (the partial/error
/// wire), and a rejection with nothing to resume from — plus the default
/// entry through a NULL `entry`. The handle only moves the checksum
/// verification and the envelope decode out of the per-call path.
#[test]
fn artifact_recovery_door_is_byte_identical_to_the_envelope_door() {
    use parsanol::ffi::c::{
        parsanol_c_last_error, parsanol_parg_artifact_free, parsanol_parg_artifact_load,
        parsanol_parg_artifact_parse_recovering, parsanol_parg_pack, parsanol_parg_pack_free,
        parsanol_parg_parse_recovering,
    };
    let Some(dir) = corpus_dir() else {
        eprintln!("skipping: corpus not present outside the workspace");
        return;
    };
    let text =
        std::fs::read_to_string(dir.join("recovery_resync_declared.json")).expect("artifact");
    let envelope = CString::new(text.as_str()).expect("NUL-free JSON");
    let entry = CString::new("main").unwrap();

    let mut len = 0usize;
    let packed = unsafe { parsanol_parg_pack(envelope.as_ptr(), &mut len) };
    assert!(!packed.is_null(), "pack: {}", take_last_error());
    let bytes = unsafe { std::slice::from_raw_parts(packed, len) }.to_vec();
    unsafe { parsanol_parg_pack_free(packed, len) };
    let artifact = unsafe { parsanol_parg_artifact_load(bytes.as_ptr(), bytes.len()) };
    assert!(!artifact.is_null(), "load: {}", take_last_error());

    // An accepted document, a corrupted one with a declared resync, a
    // rejection with nothing committed, and an empty input: every wire the
    // recovery door can answer with.
    for input in [
        "a=1;b=2;c=3;",
        "a=1;b=2;@@junk@@;c=3;d=4;",
        "=1;",
        "###garbage###",
        "",
    ] {
        let input = CString::new(input).unwrap();
        let by_handle = take(unsafe {
            parsanol_parg_artifact_parse_recovering(artifact, entry.as_ptr(), input.as_ptr())
        });
        let by_envelope = take(unsafe {
            parsanol_parg_parse_recovering(envelope.as_ptr(), entry.as_ptr(), input.as_ptr())
        });
        assert_eq!(
            by_handle, by_envelope,
            "the handle's recovery envelope diverges from the envelope door's"
        );
        let wire: serde_json::Value =
            serde_json::from_str(&by_handle).expect("the recovery wire is JSON");
        assert!(
            wire.get("ok").is_some() && (wire["ok"] == true || wire.get("error").is_some()),
            "every recovery envelope carries its verdict: {wire}"
        );

        // A NULL entry selects the default entry, exactly like the
        // envelope door's.
        let by_default = take(unsafe {
            parsanol_parg_artifact_parse_recovering(artifact, std::ptr::null(), input.as_ptr())
        });
        assert_eq!(by_default, by_handle, "NULL entry selects the default");
    }

    // The resync case really is the partial/error wire, not a silent
    // success: the spans of the declared policy ride it.
    let corrupted = CString::new("a=1;b=2;@@junk@@;c=3;d=4;").unwrap();
    let wire = take(unsafe {
        parsanol_parg_artifact_parse_recovering(artifact, entry.as_ptr(), corrupted.as_ptr())
    });
    let wire: serde_json::Value = serde_json::from_str(&wire).expect("JSON");
    assert_eq!(wire["ok"], false);
    assert_eq!(wire["resyncs"][0]["skipped"], "@@junk@@;");

    unsafe { parsanol_parg_artifact_free(artifact) };

    // A NULL handle is a named rejection, never a crash.
    assert!(unsafe {
        parsanol_parg_artifact_parse_recovering(
            std::ptr::null(),
            entry.as_ptr(),
            corrupted.as_ptr(),
        )
    }
    .is_null());
    assert!(
        take_last_error().contains("non-NULL"),
        "the NULL contract names itself: {}",
        unsafe { CStr::from_ptr(parsanol_c_last_error()) }.to_string_lossy()
    );
}

fn take_last_error() -> String {
    let ptr = parsanol::ffi::c::parsanol_c_last_error();
    assert!(!ptr.is_null());
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// The prepared handle returns exactly what the one-shot grammar-wire
/// calls return -- the shaped tree on success, the failure wire on
/// rejection -- because both run the same parse; the handle only moves
/// the grammar's decode and analysis out of the per-call path.
#[test]
fn prepared_grammar_matches_the_one_shot_calls() {
    use parsanol::ffi::c::{
        parsanol_parg_error, parsanol_parg_error_prepared, parsanol_parg_grammar_free,
        parsanol_parg_grammar_prepare, parsanol_parg_parse, parsanol_parg_parse_prepared,
    };
    let grammar = CString::new(
        r#"{"root":0,"atoms":[{"Alternative":{"atoms":[1,2]}},{"Str":{"pattern":"ab"}},{"Str":{"pattern":"cd"}}]}"#,
    )
    .unwrap();
    let prepared = unsafe { parsanol_parg_grammar_prepare(grammar.as_ptr()) };
    assert!(!prepared.is_null(), "a portable grammar prepares");

    for input in ["ab", "cd", "ax", ""] {
        let text = CString::new(input).unwrap();
        let one_shot = unsafe { parsanol_parg_parse(grammar.as_ptr(), text.as_ptr()) };
        let by_handle = unsafe { parsanol_parg_parse_prepared(prepared, text.as_ptr()) };
        assert_eq!(
            one_shot.is_null(),
            by_handle.is_null(),
            "acceptance of {input:?}"
        );
        let wire_by_handle = unsafe { parsanol_parg_error_prepared(prepared, text.as_ptr()) };
        if one_shot.is_null() {
            let wire_one_shot = unsafe { parsanol_parg_error(grammar.as_ptr(), text.as_ptr()) };
            assert_eq!(
                take(wire_one_shot),
                take(wire_by_handle),
                "failure wire of {input:?}"
            );
        } else {
            assert!(wire_by_handle.is_null(), "no failure wire for {input:?}");
            assert_eq!(take(one_shot), take(by_handle), "shape of {input:?}");
        }
    }

    // Many inputs through one handle is the point: the shape is stable
    // after the earlier calls.
    let again = CString::new("ab").unwrap();
    let shaped = take(unsafe { parsanol_parg_parse_prepared(prepared, again.as_ptr()) });
    assert!(shaped.contains("ab"), "{shaped}");
    unsafe { parsanol_parg_grammar_free(prepared) };
}

/// An artifact envelope carries several entries and a checksum; it is
/// not a grammar, and prepare says so instead of guessing an entry.
#[test]
fn an_artifact_envelope_is_not_a_prepared_grammar() {
    use parsanol::ffi::c::{parsanol_c_last_error, parsanol_parg_grammar_prepare};
    let envelope = CString::new(r#"{"entries":{}}"#).unwrap();
    let prepared = unsafe { parsanol_parg_grammar_prepare(envelope.as_ptr()) };
    assert!(prepared.is_null());
    let error = unsafe { CStr::from_ptr(parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned();
    assert!(error.contains("artifact envelope"), "{error}");
}
