//! The binary shaped-tree wire (`PSW1`, rs#1172): the encode/decode
//! pair against itself, and the C ABI entries (`parsanol_parg_parse_binary`,
//! `parsanol_parg_parse_prepared_binary`, `parsanol_parg_binary_free`)
//! against the JSON wire's tree on a real artifact.

use std::ffi::{CStr, CString};

use parsanol::parg::binary_wire;
use serde_json::json;

fn take_json(ptr: *mut std::os::raw::c_char) -> Value {
    assert!(!ptr.is_null());
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { parsanol::ffi::c::parsanol_parg_free(ptr) };
    serde_json::from_str(&text).expect("the JSON wire is JSON")
}

fn take_binary(ptr: *mut u8, len: usize) -> Vec<u8> {
    assert!(!ptr.is_null());
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { parsanol::ffi::c::parsanol_parg_binary_free(ptr, len) };
    bytes
}

fn sample_value() -> serde_json::Value {
    json!({
        "value": "\"key\"",
        "line": 1,
        "column": 2,
        "offset": 1,
        "length": 5,
        "nested": {
            "string": "a multibyte slice: héllo 🙂",
            "number": [0, -7, 42, 255, 256, 1_000_000_000_000_i64, -1_000_000_000_000_i64],
            "flag": [true, false, null],
            "empty": [[], {}],
        },
        "object": [
            {"member": {"a": 1}},
            {"member": {"b": 2}},
            {"member": {"a": 1}},
        ],
    })
}

#[test]
fn binary_wire_round_trips_every_value_kind_in_key_order() {
    let value = sample_value();
    let wire = binary_wire::encode(&value);
    assert_eq!(&wire[..4], binary_wire::MAGIC);
    let decoded = binary_wire::decode(&wire).expect("the wire decodes");
    assert_eq!(decoded, value);
    // Key order is part of the wire contract: the JSON serializer renders
    // a Map in its insertion order, so identical text proves the order too.
    assert_eq!(
        serde_json::to_string(&decoded).unwrap(),
        serde_json::to_string(&value).unwrap()
    );
    // The binary wire is smaller than the JSON text for the same tree.
    assert!(wire.len() < serde_json::to_string(&value).unwrap().len());
}

#[test]
fn binary_wire_carries_extreme_numbers() {
    let value = json!({
        "i64_min": i64::MIN,
        "i64_max": i64::MAX,
        "u64_large": u64::MAX,
        "float": 1.5,
        "neg_float": -0.25,
    });
    let wire = binary_wire::encode(&value);
    let decoded = binary_wire::decode(&wire).unwrap();
    assert_eq!(decoded, value);
}

#[test]
fn binary_wire_shares_strings_and_keys_by_wire() {
    // One distinct key with one distinct string reused: the tables hold
    // each once even though the tree repeats them.
    let value = json!({"k": "same", "again": "same", "other": "same"});
    let wire = binary_wire::encode(&value);
    let decoded = binary_wire::decode(&wire).unwrap();
    assert_eq!(decoded, value);
    let text = String::from_utf8_lossy(&wire);
    assert_eq!(text.matches("same").count(), 1, "the string table dedupes");
}

#[test]
fn binary_wire_refuses_malformed_input() {
    assert!(binary_wire::decode(b"").is_err());
    assert!(binary_wire::decode(b"XXXX").is_err());
    let wire = binary_wire::encode(&sample_value());
    for cut in [4, 5, wire.len() - 1] {
        assert!(
            binary_wire::decode(&wire[..cut]).is_err(),
            "a wire truncated at {cut} must refuse"
        );
    }
    let mut trailing = wire.clone();
    trailing.push(0);
    assert!(binary_wire::decode(&trailing).is_err());
    let mut bad_tag = b"PSW1".to_vec();
    bad_tag.extend_from_slice(&[0, 0, 0, 0x7f]); // three empty tables, unknown tag
    assert!(binary_wire::decode(&bad_tag).is_err());
    // An out-of-range string index in the root value.
    let mut bad_index = b"PSW1".to_vec();
    bad_index.push(0); // key table: empty
    bad_index.push(1); // string table: one entry
    bad_index.push(1);
    bad_index.push(b'x');
    bad_index.push(0); // shapes: none
    bad_index.push(0x06); // TAG_STRING
    bad_index.push(7); // index 7 of 1
    assert!(binary_wire::decode(&bad_index).is_err());
}

const FIXTURE: &str = include_str!("constrain_fixtures/json.json");

fn grammar_wire() -> CString {
    let artifact = parsanol::PargArtifact::from_json(FIXTURE).expect("the fixture verifies");
    let entry = artifact.default_entry().expect("default entry");
    let grammar = artifact.grammar(entry).expect("entry grammar");
    CString::new(serde_json::to_string(&serde_json::to_value(grammar).unwrap()).unwrap())
        .expect("NUL-free grammar")
}

#[test]
fn c_abi_binary_wire_matches_the_json_wire_on_the_artifact() {
    use parsanol::ffi::c::{
        parsanol_parg_binary_free, parsanol_parg_grammar_free, parsanol_parg_grammar_prepare,
        parsanol_parg_parse, parsanol_parg_parse_binary, parsanol_parg_parse_prepared,
        parsanol_parg_parse_prepared_binary,
    };

    let grammar = grammar_wire();
    let prepared = unsafe { parsanol_parg_grammar_prepare(grammar.as_ptr()) };
    assert!(!prepared.is_null(), "prepare: {}", unsafe {
        CStr::from_ptr(parsanol::ffi::c::parsanol_c_last_error()).to_string_lossy()
    });

    let documents = [
        "[]",
        "{}",
        "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}",
        "[1, 2.5, -3, true, false, null, \"s\", {\"a\": [{}], \"b\": []}]",
    ];
    let mut ratios = Vec::new();
    for text in documents {
        let input = CString::new(text).unwrap();
        let prepared_json =
            take_json(unsafe { parsanol_parg_parse_prepared(prepared, input.as_ptr()) });
        let mut len = 0usize;
        let prepared_binary = take_binary(
            unsafe { parsanol_parg_parse_prepared_binary(prepared, input.as_ptr(), &mut len) },
            len,
        );
        assert_eq!(
            binary_wire::decode(&prepared_binary).expect("prepared binary decodes"),
            prepared_json,
            "prepared binary tree equals the JSON wire's for {text}"
        );
        assert_eq!(
            serde_json::to_string(&binary_wire::decode(&prepared_binary).unwrap()).unwrap(),
            serde_json::to_string(&prepared_json).unwrap(),
            "key order too, for {text}"
        );

        // The one-shot door carries the same bytes as the prepared one.
        let one_shot_json =
            take_json(unsafe { parsanol_parg_parse(grammar.as_ptr(), input.as_ptr()) });
        assert_eq!(one_shot_json, prepared_json);
        let mut one_len = 0usize;
        let one_shot_binary = take_binary(
            unsafe { parsanol_parg_parse_binary(grammar.as_ptr(), input.as_ptr(), &mut one_len) },
            one_len,
        );
        assert_eq!(one_shot_binary, prepared_binary);
        ratios.push((
            prepared_binary.len(),
            serde_json::to_string(&prepared_json).unwrap().len(),
        ));
    }
    // The binary wire is smaller than the JSON text on the real document
    // (the tiny `[]`/`{}` documents pay the table header, so compare the
    // totals rather than each document).
    let total_binary: usize = ratios.iter().map(|(binary, _)| binary).sum();
    let total_json: usize = ratios.iter().map(|(_, json)| json).sum();
    assert!(
        total_binary < total_json,
        "binary {total_binary} vs json {total_json}"
    );
    let (largest_binary, largest_json) = ratios.last().expect("ratios recorded");
    assert!(
        largest_binary < largest_json,
        "binary {largest_binary} vs json {largest_json}"
    );

    // A rejected input answers NULL from both doors, with no error set
    // (the failure wire owns that answer).
    let bad = CString::new("{").unwrap();
    let mut len = 0usize;
    let refused_binary =
        unsafe { parsanol_parg_parse_prepared_binary(prepared, bad.as_ptr(), &mut len) };
    assert!(refused_binary.is_null());
    unsafe { parsanol_parg_binary_free(refused_binary, len) };
    assert_eq!(len, 0);
    assert!(unsafe { parsanol_parg_parse_prepared(prepared, bad.as_ptr()) }.is_null());
    let error = unsafe { CStr::from_ptr(parsanol::ffi::c::parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned();
    assert!(error.is_empty(), "a rejection is not an error: {error}");

    // An engine error (an invalid grammar) still reports through
    // last_error on the binary door.
    let invalid = CString::new("{not json").unwrap();
    let mut len = 0usize;
    let broken = unsafe { parsanol_parg_parse_binary(invalid.as_ptr(), bad.as_ptr(), &mut len) };
    assert!(broken.is_null());
    assert_eq!(len, 0);
    assert!(unsafe {
        !CStr::from_ptr(parsanol::ffi::c::parsanol_c_last_error())
            .to_string_lossy()
            .is_empty()
    });

    unsafe { parsanol_parg_grammar_free(prepared) };
}

#[test]
fn c_abi_binary_wire_matches_on_a_packed_artifact_entry() {
    use parsanol::ffi::c::{
        parsanol_parg_artifact_free, parsanol_parg_artifact_load, parsanol_parg_artifact_prepare,
        parsanol_parg_binary_free, parsanol_parg_grammar_free, parsanol_parg_pack,
        parsanol_parg_pack_free, parsanol_parg_parse_prepared, parsanol_parg_parse_prepared_binary,
    };

    let text = CString::new(FIXTURE).unwrap();
    let mut packed_len = 0usize;
    let packed = unsafe { parsanol_parg_pack(text.as_ptr(), &mut packed_len) };
    assert!(!packed.is_null());
    let bytes = unsafe { std::slice::from_raw_parts(packed, packed_len) }.to_vec();
    unsafe { parsanol_parg_pack_free(packed, packed_len) };

    let artifact = unsafe { parsanol_parg_artifact_load(bytes.as_ptr(), bytes.len()) };
    assert!(!artifact.is_null());
    let entry = CString::new("main").unwrap();
    let prepared = unsafe { parsanol_parg_artifact_prepare(artifact, entry.as_ptr()) };
    assert!(!prepared.is_null());
    unsafe { parsanol_parg_artifact_free(artifact) };

    let input = CString::new("{\"a\": [1, 2, 3], \"b\": {\"c\": null}}").unwrap();
    let json = take_json(unsafe { parsanol_parg_parse_prepared(prepared, input.as_ptr()) });
    let mut len = 0usize;
    let binary = take_binary(
        unsafe { parsanol_parg_parse_prepared_binary(prepared, input.as_ptr(), &mut len) },
        len,
    );
    assert_eq!(binary_wire::decode(&binary).unwrap(), json);
    unsafe { parsanol_parg_grammar_free(prepared) };
}
