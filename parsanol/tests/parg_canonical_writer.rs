//! #906 legs 2 and 3: the canonical gate's engine half (RFC 8785 + sha256)
//! and the reverse writer's engine half (emission templates), pinned to
//! the cross-runtime INI fixture lutaml/lutaml#1577 shipped — the Ruby
//! lens spec's `INI_CANONICAL_JSON` / `INI_CANONICAL_SHA256` /
//! `INI_CANONICAL_PUT` are the reference, and every tier of this crate
//! (Rust API, C ABI, the Ruby extension's doors) reproduces them here.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};

use parsanol::parg::canonical::{canonical_json, canonical_sha256, CanonicalError};
use parsanol::parg::frontend::envelope::compile_source;
use parsanol::parg::writer::{render_templates, render_templates_json, WriterError};
use parsanol::PargArtifact;
use serde_json::{json, Value};

/// The lutaml/lutaml fixture grammar, verbatim: sections and settings
/// bind into separate collections (the binding layer groups one level
/// deep, so section membership is not carried by the attribute map).
const INI_GRAMMAR: &str = r#"## INI with bindings: the grammar lens's first consumer (rung 6,
## lutaml/lutaml#1437). Sections and settings bind into separate
## collections: the binding layer groups one level deep (a nested
## sections[].settings[] path is refused), so section membership is
## not carried by the attribute map. Keys keep internal spaces but
## never a trailing one.
grammar IniBound version "1.0.0" edition 2 {
  crlf = %x0D %x0A
  lf = %x0A
  ws = *( %x20 / %x09 )
  nl = crlf / lf
  blank = ( ws nl ) as blank
  comment = ( ws comment_mark *( %x20-10FFFF ) [ nl ] ) as comment
  comment_mark = %x3B / %x23
  section = ( ws %x5B ws ( 1*name_char ) as name ws %x5D ws [ nl ] ) as section
  setting = ( ws key ws [ setting_tail ] [ nl ] ) as setting
  setting_tail = ( ( %x3D / %x3A ) ws *( %x20-10FFFF ) as value )
  key = ( 1*key_char *( %x20 1*key_char ) ) as key
  name_char = %x20-22 / %x24-39 / %x3C / %x3E-5A / %x5C / %x5E-10FFFF
  key_char = %x21-22 / %x24-39 / %x3C / %x3E-5A / %x5C / %x5E-10FFFF
  ini = *( blank / comment / section / setting )

  bindings ini {
    name  -> sections[].name (string)
    key   -> settings[].key (string)
    value -> settings[].value (string)
  }

  entry main: ini

  test main {
    example "[core]\nname = x\n[extra]\ndebug = true\n" {
      sections: [ { name: "core" }, { name: "extra" } ]
      settings: [ { key: "name", value: "x" }, { key: "debug", value: "true" } ]
    }
    accept "key = value"
    reject "=novalue"
    reject "[unclosed"
  }
}
"#;

const INI_INPUT: &str = "[core]\nname = x\n[extra]\ndebug = true\n";
const INI_CANONICAL_JSON: &str = r#"{"sections":[{"name":"core"},{"name":"extra"}],"settings":[{"key":"name","value":"x"},{"key":"debug","value":"true"}]}"#;
const INI_CANONICAL_PUT: &str = "[core]\n[extra]\nname = x\ndebug = true\n";
const INI_CANONICAL_SHA256: &str =
    "1ae756ad64921bd8b26a7dbaa237bae4c8a6329b02bb6f86334830f90006b307";

/// The lens's emission templates, as the Ruby spec binds them.
const INI_TEMPLATES_JSON: &str = r#"{"sections":"[{name}]\n","settings":"{key} = {value}\n"}"#;

fn ini_values() -> Value {
    json!({
        "sections": [{ "name": "core" }, { "name": "extra" }],
        "settings": [
            { "key": "name", "value": "x" },
            { "key": "debug", "value": "true" }
        ]
    })
}

fn ini_artifact() -> PargArtifact {
    let envelope = compile_source(INI_GRAMMAR).expect("the fixture grammar compiles");
    PargArtifact::from_json(&serde_json::to_string(&envelope).unwrap())
        .expect("the compiled artifact loads")
}

fn ini_templates() -> BTreeMap<String, String> {
    [
        ("sections".to_string(), "[{name}]\n".to_string()),
        ("settings".to_string(), "{key} = {value}\n".to_string()),
    ]
    .into_iter()
    .collect()
}

/// Read an owned C ABI string and release it exactly once.
fn take(ptr: *mut std::os::raw::c_char) -> String {
    use parsanol::ffi::c::{parsanol_c_last_error, parsanol_parg_free};
    assert!(
        !ptr.is_null(),
        "the call returned NULL: {}",
        unsafe { CStr::from_ptr(parsanol_c_last_error()) }.to_string_lossy()
    );
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { parsanol_parg_free(ptr) };
    text
}

fn last_error() -> String {
    unsafe { CStr::from_ptr(parsanol::ffi::c::parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned()
}

// ---------------------------------------------------------------------------
// The parity fixture: parse, bind, canonicalize.
// ---------------------------------------------------------------------------

/// The Rust tier: a parse of the fixture input binds to the fixture map,
/// whose RFC 8785 canonical form and sha256 are the Ruby spec's pins.
#[test]
fn the_ini_parse_carries_the_pinned_canonical_identity() {
    let artifact = ini_artifact();
    let bound = artifact
        .parse_and_bind("main", INI_INPUT)
        .expect("the fixture input parses and binds");
    assert_eq!(bound, ini_values());

    let canonical = canonical_json(&bound).expect("the map canonicalizes");
    assert_eq!(canonical, INI_CANONICAL_JSON);
    assert_eq!(
        canonical_sha256(&bound).expect("the map hashes"),
        INI_CANONICAL_SHA256
    );

    // The map's own key order is irrelevant: the canonical form sorts.
    let reordered = json!({
        "settings": bound["settings"],
        "sections": bound["sections"]
    });
    assert_eq!(canonical_json(&reordered).unwrap(), INI_CANONICAL_JSON);
    assert_eq!(canonical_sha256(&reordered).unwrap(), INI_CANONICAL_SHA256);

    // The grammar's own embedded suite stays green through this tier.
    assert!(
        artifact.run_tests().is_empty(),
        "the fixture grammar's own tests must replay green"
    );
}

/// The C ABI tier: the same parse, canonical form and digest through
/// `parsanol_parg_parse_and_bind`, `parsanol_parg_canonical_json` and
/// `parsanol_parg_canonical_sha256` — one artifact, no Rust-side port.
#[test]
fn the_c_abi_carries_the_pinned_canonical_identity() {
    use parsanol::ffi::c::{
        parsanol_parg_canonical_json, parsanol_parg_canonical_sha256, parsanol_parg_parse_and_bind,
    };

    let envelope = compile_source(INI_GRAMMAR).expect("the fixture grammar compiles");
    let envelope_text = serde_json::to_string(&envelope).unwrap();
    let envelope = CString::new(envelope_text.as_str()).unwrap();
    let entry = CString::new("main").unwrap();
    let input = CString::new(INI_INPUT).unwrap();

    let bound = take(unsafe {
        parsanol_parg_parse_and_bind(envelope.as_ptr(), entry.as_ptr(), input.as_ptr())
    });
    let bound_value: Value = serde_json::from_str(&bound).expect("the C wire is JSON");
    assert_eq!(bound_value, ini_values(), "the C parse-and-bind diverges");

    let values = CString::new(bound.as_str()).unwrap();
    assert_eq!(
        take(unsafe { parsanol_parg_canonical_json(values.as_ptr()) }),
        INI_CANONICAL_JSON,
        "the C canonical form diverges from the Ruby pin"
    );
    assert_eq!(
        take(unsafe { parsanol_parg_canonical_sha256(values.as_ptr()) }),
        INI_CANONICAL_SHA256,
        "the C canonical gate diverges from the Ruby pin"
    );

    // A canonical map is a fixed point of the gate, through the ABI too.
    let canonical = CString::new(INI_CANONICAL_JSON).unwrap();
    assert_eq!(
        take(unsafe { parsanol_parg_canonical_json(canonical.as_ptr()) }),
        INI_CANONICAL_JSON
    );

    // A rejected input and a malformed map are NULL with the reason set.
    let bad = CString::new("[unclosed").unwrap();
    assert!(unsafe {
        parsanol_parg_parse_and_bind(envelope.as_ptr(), entry.as_ptr(), bad.as_ptr())
    }
    .is_null());
    assert!(last_error().contains("Parse failed"), "the parse refusal");

    let malformed = CString::new("{\"a\": NaN}").unwrap();
    assert!(
        unsafe { parsanol_parg_canonical_json(malformed.as_ptr()) }.is_null(),
        "a non-finite float never canonicalizes"
    );
    assert!(
        last_error().contains("not valid JSON"),
        "the refusal names the bad JSON"
    );
}

// ---------------------------------------------------------------------------
// RFC 8785 edges.
// ---------------------------------------------------------------------------

#[test]
fn canonical_json_follows_rfc_8785() {
    // No whitespace, arrays in order, the two literals, integers exact.
    assert_eq!(
        canonical_json(&json!([1, -2, 18446744073709551615u64, true, false, null])).unwrap(),
        r#"[1,-2,18446744073709551615,true,false,null]"#
    );
    assert_eq!(
        canonical_json(&json!(-9223372036854775808i64)).unwrap(),
        "-9223372036854775808"
    );

    // §3.2.2.2: the short escapes, \u00xx for the other controls, raw
    // UTF-8 for everything else (no \/ escaping, no \uXXXX for text).
    assert_eq!(
        canonical_json(&json!("\u{8}\u{c}\n\r\t\"\\")).unwrap(),
        r#""\b\f\n\r\t\"\\""#
    );
    assert_eq!(
        canonical_json(&json!("\u{0}\u{1f}")).unwrap(),
        r#""\u0000\u001f""#
    );
    assert_eq!(canonical_json(&json!("/é😀")).unwrap(), r#""/é😀""#);
}

#[test]
fn keys_sort_by_utf16_code_unit_not_utf8_bytes() {
    // U+10000 leads with the 0xD800 surrogate, so it sorts BEFORE U+E000
    // under UTF-16 code units and after it under UTF-8 bytes: the RFC's
    // order is the former, and a UTF-8 sort would flip this pair.
    let value = json!({ "\u{E000}": "b", "\u{10000}": "a" });
    assert_eq!(
        canonical_json(&value).unwrap(),
        "{\"\u{10000}\":\"a\",\"\u{E000}\":\"b\"}"
    );

    // BMP text sorts the same both ways: digits before letters, and the
    // case-sensitive order (Z before a).
    let value = json!({ "a": 1, "Z": 2, "1": 3 });
    assert_eq!(canonical_json(&value).unwrap(), r#"{"1":3,"Z":2,"a":1}"#);
}

/// The 333333333.33333329 literal keeps the RFC's own digits: it is the
/// vector that proves the shortest round-trip spelling.
#[test]
#[allow(clippy::excessive_precision)]
fn floats_take_the_ecmascript_spelling() {
    for (value, want) in [
        (json!(100.0), "100"),
        (json!(-0.0), "0"),
        (json!(0.000001), "0.000001"),
        (json!(1e-6), "0.000001"),
        (json!(1e-7), "1e-7"),
        (json!(1e20), "100000000000000000000"),
        (json!(1e21), "1e+21"),
        (json!(333333333.33333329), "333333333.3333333"),
        (json!(-1.5e300), "-1.5e+300"),
    ] {
        assert_eq!(canonical_json(&value).unwrap(), want, "{value}");
    }
}

#[test]
fn non_finite_floats_are_refused() {
    // JSON text cannot carry them (the decode refuses), and the gate
    // refuses them too rather than emitting a non-canonical spelling.
    assert!(serde_json::from_str::<Value>("NaN").is_err());
    assert!(serde_json::from_str::<Value>("{\"a\": Infinity}").is_err());
    assert!(serde_json::Number::from_f64(f64::NAN).is_none());
    assert_eq!(
        CanonicalError::NonFiniteNumber.to_string(),
        "a non-finite float has no canonical JSON spelling"
    );
}

// ---------------------------------------------------------------------------
// The reverse writer, and GetPut.
// ---------------------------------------------------------------------------

#[test]
fn the_writer_renders_the_canonical_put() {
    assert_eq!(
        render_templates(&ini_values(), &ini_templates()).unwrap(),
        INI_CANONICAL_PUT
    );
    assert_eq!(
        render_templates_json(INI_CANONICAL_JSON, INI_TEMPLATES_JSON).unwrap(),
        INI_CANONICAL_PUT
    );
}

/// GetPut: render the bound map, parse the text again, and the SAME model
/// comes back — the writer's output is the grammar's input.
#[test]
fn the_writer_output_round_trips_to_the_same_canonical_identity() {
    let artifact = ini_artifact();
    let bound = artifact.parse_and_bind("main", INI_INPUT).unwrap();
    let rendered = render_templates(&bound, &ini_templates()).unwrap();
    assert_eq!(rendered, INI_CANONICAL_PUT);

    let rebound = artifact
        .parse_and_bind("main", &rendered)
        .expect("the writer's text parses");
    assert_eq!(
        canonical_sha256(&rebound).unwrap(),
        INI_CANONICAL_SHA256,
        "GetPut: the re-parsed model's identity must equal the original's"
    );
}

#[test]
fn the_writer_refuses_what_it_would_drop() {
    // An attribute with no template: refused, and the reason names it —
    // even when its value is null (the template check comes first).
    let mut values = ini_values().as_object().expect("an object").clone();
    values.insert("orphan".to_string(), Value::Null);
    assert_eq!(
        render_templates(&Value::Object(values), &ini_templates()),
        Err(WriterError::MissingTemplate {
            attribute: "orphan".to_string()
        })
    );

    // A template naming a field the captures do not carry.
    let templates: BTreeMap<String, String> =
        [("sections".to_string(), "[{no_such_field}]\n".to_string())]
            .into_iter()
            .collect();
    assert_eq!(
        render_templates(&ini_values(), &templates),
        Err(WriterError::AbsentField {
            attribute: "sections".to_string(),
            field: "no_such_field".to_string()
        })
    );

    // A value map that is not an object, and JSON text that decodes as
    // neither a value map nor a template map.
    assert_eq!(
        render_templates(&json!([]), &ini_templates()),
        Err(WriterError::NotAnObject)
    );
    assert!(matches!(
        render_templates_json("[", "{}"),
        Err(WriterError::InvalidJson(_))
    ));
    assert!(matches!(
        render_templates_json("{}", r#"{"sections": 7}"#),
        Err(WriterError::InvalidJson(_))
    ));
    assert_eq!(
        WriterError::AbsentField {
            attribute: "a".to_string(),
            field: "b".to_string()
        }
        .to_string(),
        "the emission template for 'a' references the absent field 'b'"
    );
}

/// The writer's value shapes: null emits nothing, an array renders per
/// item (an object item over its own fields, a scalar item as `value`),
/// an object renders once, a scalar renders once.
#[test]
fn the_writer_renders_every_value_shape() {
    let templates: BTreeMap<String, String> = [
        ("none".to_string(), "N<{value}>".to_string()),
        ("items".to_string(), "I<{name}>".to_string()),
        ("scalars".to_string(), "S<{value}>".to_string()),
        ("one".to_string(), "O<{name}>".to_string()),
        ("text".to_string(), "T<{value}>".to_string()),
        ("count".to_string(), "C<{value}>".to_string()),
        ("flag".to_string(), "F<{value}>".to_string()),
        ("empty".to_string(), "E<{value}>".to_string()),
    ]
    .into_iter()
    .collect();
    let values = json!({
        "none": null,
        "items": [{ "name": "a" }, { "name": null }],
        "scalars": ["x", 7],
        "one": { "name": "n" },
        "text": "t",
        "count": 3,
        "flag": false,
        "empty": []
    });
    assert_eq!(
        render_templates(&values, &templates).unwrap(),
        "I<a>I<>S<x>S<7>O<n>T<t>C<3>F<false>"
    );
}

/// The C ABI writer: the fixture's value map through
/// `parsanol_parg_render_templates`, byte-identical to the Rust tier, and
/// the refusals are NULL with the reason in the last error.
#[test]
fn the_c_abi_writer_matches_the_rust_tier() {
    use parsanol::ffi::c::parsanol_parg_render_templates;

    let values = CString::new(INI_CANONICAL_JSON).unwrap();
    let templates = CString::new(INI_TEMPLATES_JSON).unwrap();
    assert_eq!(
        take(unsafe { parsanol_parg_render_templates(values.as_ptr(), templates.as_ptr()) }),
        INI_CANONICAL_PUT
    );

    // A value with no template: NULL, and the reason names the attribute.
    let empty = CString::new("{}").unwrap();
    assert!(unsafe { parsanol_parg_render_templates(values.as_ptr(), empty.as_ptr()) }.is_null());
    let reason = last_error();
    assert!(
        reason.contains("sections"),
        "the refusal names the attribute: {reason}"
    );

    // A template naming an absent field: NULL, naming both ends.
    let bad_template =
        CString::new(r#"{"sections":"[{absent}]\n","settings":"{key} = {value}\n"}"#).unwrap();
    assert!(
        unsafe { parsanol_parg_render_templates(values.as_ptr(), bad_template.as_ptr()) }.is_null()
    );
    let reason = last_error();
    assert!(
        reason.contains("absent") && reason.contains("sections"),
        "the refusal names the field and the attribute: {reason}"
    );
}

// ---------------------------------------------------------------------------
// The Ruby extension tier: the doors `ffi::ruby::init` registers as
// Parsanol::Native._parg_canonical_json / _parg_canonical_sha256 /
// _parg_render_templates / _parg_canonical_available. A Ruby value map
// reaches them as JSON text -- the bridge every other door of the
// extension uses -- so the tier is pinned through the JSON-text cores the
// doors wrap; a door itself adds only the Magnus argument and the raise.
// ---------------------------------------------------------------------------

#[cfg(feature = "ruby")]
mod ruby_tier {
    use super::*;
    use parsanol::ffi::ruby::{
        canonical_available, canonical_json as door_canonical_json,
        canonical_sha256 as door_canonical_sha256, render_templates as door_render_templates,
    };

    #[test]
    fn the_doors_are_compiled_in() {
        assert!(canonical_available());
    }

    /// The cross-runtime pin, through the doors: the fixture's parse and
    /// bind, handed over as the JSON text Ruby's `JSON.generate` writes,
    /// carries the Ruby lens spec's canonical form, digest and PUT.
    #[test]
    fn the_doors_carry_the_pinned_canonical_identity() {
        let bound = ini_artifact()
            .parse_and_bind("main", INI_INPUT)
            .expect("the fixture input parses and binds");
        let values = serde_json::to_string(&bound).unwrap();

        assert_eq!(door_canonical_json(&values).unwrap(), INI_CANONICAL_JSON);
        assert_eq!(
            door_canonical_sha256(&values).unwrap(),
            INI_CANONICAL_SHA256
        );
        assert_eq!(
            door_render_templates(&values, INI_TEMPLATES_JSON).unwrap(),
            INI_CANONICAL_PUT
        );

        // GetPut: the rendered text parses again to the same identity.
        let put = door_render_templates(&values, INI_TEMPLATES_JSON).unwrap();
        let rebound = ini_artifact()
            .parse_and_bind("main", &put)
            .expect("the writer's text parses");
        assert_eq!(
            door_canonical_sha256(&serde_json::to_string(&rebound).unwrap()).unwrap(),
            INI_CANONICAL_SHA256
        );
    }

    /// RFC 8785's two rules a runtime cannot reproduce on its own: keys
    /// sort by UTF-16 code unit, and `-0.0` canonicalizes to `0`.
    #[test]
    fn the_doors_follow_rfc_8785() {
        // U+10000 leads with a surrogate, so it sorts BEFORE U+E000 under
        // UTF-16 code units -- and after it under UTF-8 bytes, the order a
        // Ruby sort would produce.
        assert_eq!(
            door_canonical_json("{\"\u{E000}\":\"b\",\"\u{10000}\":\"a\"}").unwrap(),
            "{\"\u{10000}\":\"a\",\"\u{E000}\":\"b\"}"
        );
        assert_eq!(door_canonical_json("-0.0").unwrap(), "0");
    }

    /// Why the door exists: Ruby's `JSON.generate` spells a float its own
    /// way (`1e+20`, `0.0000001`, `-0.0`), RFC 8785 the ECMAScript way --
    /// the tree below differs on every value but the last.
    #[test]
    fn the_door_spells_floats_the_ecmascript_way() {
        assert_eq!(
            door_canonical_json(r#"{"big":1e+20}"#).unwrap(),
            r#"{"big":100000000000000000000}"#
        );
        assert_eq!(
            door_canonical_json(r#"{"small":0.0000001}"#).unwrap(),
            r#"{"small":1e-7}"#
        );
        assert_eq!(
            door_canonical_json(r#"{"zero":-0.0}"#).unwrap(),
            r#"{"zero":0}"#
        );

        // The boundary where RFC 8785 itself goes exponential: 1e+21 is
        // the one spelling the two agree on.
        assert_eq!(
            door_canonical_json(r#"{"edge":1e+21}"#).unwrap(),
            r#"{"edge":1e+21}"#
        );
    }

    /// The writer's two refusals, and a map that is not JSON: the door
    /// raises the exact text the C ABI leaves in its last error.
    #[test]
    fn the_door_refuses_in_the_c_abis_words() {
        use parsanol::ffi::c::parsanol_parg_render_templates;

        // An attribute with no template.
        let orphan = r#"{"sections":[{"name":"core"}],"settings":[],"orphan":null}"#;
        let missing = door_render_templates(orphan, INI_TEMPLATES_JSON).unwrap_err();
        assert_eq!(missing, "no emission template for the attribute 'orphan'");
        let c_orphan = CString::new(orphan).unwrap();
        let templates = CString::new(INI_TEMPLATES_JSON).unwrap();
        assert!(
            unsafe { parsanol_parg_render_templates(c_orphan.as_ptr(), templates.as_ptr()) }
                .is_null()
        );
        assert_eq!(last_error(), missing, "the tiers must refuse in one voice");

        // A template naming a field the captures do not carry.
        let absent_template = r#"{"sections":"[{absent}]\n","settings":"{key} = {value}\n"}"#;
        let absent = door_render_templates(INI_CANONICAL_JSON, absent_template).unwrap_err();
        assert_eq!(
            absent,
            "the emission template for 'sections' references the absent field 'absent'"
        );
        let values = CString::new(INI_CANONICAL_JSON).unwrap();
        let absent_template = CString::new(absent_template).unwrap();
        assert!(unsafe {
            parsanol_parg_render_templates(values.as_ptr(), absent_template.as_ptr())
        }
        .is_null());
        assert_eq!(last_error(), absent, "the tiers must refuse in one voice");

        // A value map that does not decode never reaches the engine: not
        // JSON, and a non-finite float JSON text cannot carry.
        assert_eq!(
            door_canonical_json("{").unwrap_err(),
            "value is not valid JSON: EOF while parsing an object at line 1 column 1"
        );
        assert_eq!(
            door_canonical_json(r#"{"a": NaN}"#).unwrap_err(),
            "value is not valid JSON: expected value at line 1 column 7"
        );
        assert!(door_canonical_sha256("nope")
            .unwrap_err()
            .starts_with("value is not valid JSON: "));
    }
}
