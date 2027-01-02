//! JSON Schema and regex lowering to PARG (rs#1227) — the MaskBench
//! front door.
//!
//! The inference ecosystem hands constrained decoders JSON Schema (or a
//! bare regex); parsanol's masks come from a PARG artifact. This module
//! is the compiler that closes the gap: a JSON Schema (the Draft
//! 2020-12 constructs the JSONSchemaBench / MaskBench corpus uses,
//! plus the draft-04/06/07 spellings it carries) lowers to PARG source
//! text, and the engine's own PARG compiler turns that source into a
//! checksummed artifact — usable by `mask_open` / [`crate::constrain::SessionOracle`]
//! and by `parse` in every runtime.
//!
//! ```
//! let schema = r#"{
//!     "type": "object",
//!     "properties": {"name": {"type": "string"}, "n": {"type": "integer", "minimum": 0}},
//!     "required": ["name"],
//!     "additionalProperties": false
//! }"#;
//! let artifact = parsanol::jsonschema::lower(schema).expect("lowers");
//! assert!(artifact.parse_shape("main", r#"{"name":"x","n":3}"#).is_ok());
//! assert!(artifact.parse_shape("main", r#"{"n":3}"#).is_err());
//! ```
//!
//! # Exactness
//!
//! Lowering never over-accepts: a value the grammar accepts is a value
//! the schema's validator (Python `jsonschema`'s Draft 2020-12
//! validator with its format checker — the corpus's oracle) accepts.
//! The supported subset covers:
//!
//! - `type`, `enum`, `const`, `allOf`, `anyOf`, `oneOf` (exactly-one
//!   only when the branches are provably disjoint), `not` (scalar
//!   domains), `if`/`then`/`else` (when `if` is scalar);
//! - `$ref` / `$defs` / `definitions` (JSON-pointer and anchor
//!   targets, including recursive references);
//! - objects: `properties`, `patternProperties`,
//!   `additionalProperties`, `required`, `propertyNames`,
//!   `minProperties`, `maxProperties`, `dependentRequired` / the draft
//!   `dependencies` array form;
//! - arrays: `items`, `prefixItems`, `additionalItems`, `minItems`,
//!   `maxItems`;
//! - strings: `minLength`, `maxLength`, `pattern` (compiled through a
//!   deterministic automaton with Python `re` search semantics), and
//!   the `format` assertions the 2020-12 format checker enforces
//!   (`date`, `date-time`, `time`, `email`, `idn-email`, `hostname`,
//!   `ipv4`, `ipv6`, `uuid`, `json-pointer`, `uri`, `uri-reference`);
//! - numbers: `minimum`, `maximum`, `exclusiveMinimum`,
//!   `exclusiveMaximum` (numeric and draft-04 boolean forms),
//!   `type: integer` (`1.0` and `1e2` are integers, per 2020-12),
//!   `multipleOf` 1/1.0.
//!
//! Every construct outside the subset — `uniqueItems`, `contains`,
//! `dependentSchemas`, `unevaluatedProperties`, `multipleOf != 1`,
//! look-around regexes, overlapping `oneOf` branches, external `$ref`s,
//! the checker formats not lowered here (`regex`, `iri`, `duration`,
//! `uri-template`, …) — fails loudly, naming the construct and the
//! schema path. A `format` name the validator's checker does not know
//! is an annotation: the validator accepts any string, and so does the
//! lowered grammar.

mod automaton;
mod expr;
mod format;
mod lower;
mod node;
mod number;
mod regex;

use std::fmt;

use crate::parg::PargArtifact;

/// A lowering failure. Every variant names what went wrong: an
/// unsupported construct is never silently accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LowerError {
    /// The schema document is malformed for the keyword named.
    InvalidSchema {
        /// The schema pointer (`#/...`) of the offending node.
        path: String,
        /// What is wrong.
        message: String,
    },
    /// A JSON Schema construct outside the exact lowering subset.
    Unsupported {
        /// The construct's name (keyword, format, regex feature, ...).
        construct: String,
        /// The schema pointer of the offending node.
        path: String,
    },
    /// The supported construct exceeded an explicit lowering budget.
    Limit {
        /// The construct whose automaton/grammar is too large.
        construct: String,
        /// The schema pointer of the offending node.
        path: String,
        /// The budget that was exceeded.
        detail: String,
    },
    /// The produced PARG source failed to compile (an engine bug).
    Compile(String),
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LowerError::InvalidSchema { path, message } => {
                write!(f, "invalid schema at {path}: {message}")
            }
            LowerError::Unsupported { construct, path } => {
                write!(f, "unsupported construct at {path}: {construct}")
            }
            LowerError::Limit {
                construct,
                path,
                detail,
            } => write!(f, "lowering limit at {path} ({construct}): {detail}"),
            LowerError::Compile(message) => write!(f, "PARG compile failed: {message}"),
        }
    }
}

impl std::error::Error for LowerError {}

/// The compiled-atom budget: the engine's parser cache indexes atoms in
/// 16 bits, so a grammar past 65,535 atoms aliases cache keys (silently
/// wrong parses). The compact multi-range class syntax keeps lowered
/// grammars orders of magnitude below this; the budget fails loudly
/// instead of shipping an artifact the engine cannot parse correctly.
const MAX_GRAMMAR_ATOMS: usize = 60_000;

fn check_atom_budget(envelope: &serde_json::Value) -> Result<(), LowerError> {
    let atoms = envelope
        .pointer("/entries/main/grammar/atoms")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    if atoms > MAX_GRAMMAR_ATOMS {
        return Err(LowerError::Limit {
            construct: "grammar size".to_string(),
            path: "#".to_string(),
            detail: format!(
                "compiled grammar has {atoms} atoms; the atom budget is {MAX_GRAMMAR_ATOMS}"
            ),
        });
    }
    Ok(())
}

fn compile_source_to_artifact(source: &str) -> Result<PargArtifact, LowerError> {
    let envelope =
        crate::parg::frontend::envelope::compile_source(source).map_err(LowerError::Compile)?;
    check_atom_budget(&envelope)?;
    let text =
        serde_json::to_string(&envelope).map_err(|error| LowerError::Compile(error.to_string()))?;
    PargArtifact::from_json(&text).map_err(|error| LowerError::Compile(error.to_string()))
}

fn compile_source_to_json(source: &str) -> Result<String, LowerError> {
    let envelope =
        crate::parg::frontend::envelope::compile_source(source).map_err(LowerError::Compile)?;
    check_atom_budget(&envelope)?;
    serde_json::to_string(&envelope).map_err(|error| LowerError::Compile(error.to_string()))
}

/// Lower a JSON Schema (JSON text) to PARG source text.
pub fn lower_source(schema_json: &str) -> Result<String, LowerError> {
    let value: serde_json::Value =
        serde_json::from_str(schema_json).map_err(|error| LowerError::InvalidSchema {
            path: "#".to_string(),
            message: format!("schema is not valid JSON: {error}"),
        })?;
    lower_source_value(&value)
}

/// Lower a JSON Schema value to PARG source text (the source opens
/// with a `##` provenance comment carrying the schema's sha256).
pub fn lower_source_value(schema: &serde_json::Value) -> Result<String, LowerError> {
    let lowered = lower::lower_schema_value(schema)?;
    Ok(format!(
        "## lowered from JSON Schema sha256:{}\n{}",
        lowered.schema_sha256, lowered.source
    ))
}

/// Lower a JSON Schema (JSON text) to a loaded PARG artifact.
pub fn lower(schema_json: &str) -> Result<PargArtifact, LowerError> {
    let source = lower_source(schema_json)?;
    compile_source_to_artifact(&source)
}

/// Lower a JSON Schema value to a loaded PARG artifact.
pub fn lower_value(schema: &serde_json::Value) -> Result<PargArtifact, LowerError> {
    let source = lower_source_value(schema)?;
    compile_source_to_artifact(&source)
}

/// Lower a JSON Schema (JSON text) to artifact JSON text — the wire
/// form the C ABI and wasm exports hand to the bindings. The artifact
/// carries its checksum; load it with `PargArtifact::from_json`.
pub fn lower_to_json(schema_json: &str) -> Result<String, LowerError> {
    let value: serde_json::Value =
        serde_json::from_str(schema_json).map_err(|error| LowerError::InvalidSchema {
            path: "#".to_string(),
            message: format!("schema is not valid JSON: {error}"),
        })?;
    let lowered = lower::lower_schema_value(&value)?;
    let source = format!(
        "## lowered from JSON Schema sha256:{}\n{}",
        lowered.schema_sha256, lowered.source
    );
    compile_source_to_json(&source)
}

fn regex_error(error: regex::RegexError) -> LowerError {
    match error {
        regex::RegexError::Syntax(message) => LowerError::InvalidSchema {
            path: String::new(),
            message: format!("regex does not parse: {message}"),
        },
        regex::RegexError::Unsupported(construct) => LowerError::Unsupported {
            construct: format!("regex: {construct}"),
            path: String::new(),
        },
        regex::RegexError::TooLarge(cap) => LowerError::Limit {
            construct: "regex".to_string(),
            path: String::new(),
            detail: format!("automaton exceeds the {cap}-state cap"),
        },
    }
}

/// Lower a regex to PARG source text: the standalone grammar (entry
/// `main`) whose language is the strings the pattern matches in their
/// entirety (full-match semantics; `$` is end of text).
pub fn regex_to_parg(pattern: &str) -> Result<String, LowerError> {
    regex::regex_source(pattern).map_err(regex_error)
}

/// Lower a regex to a loaded PARG artifact (full-match semantics).
pub fn lower_regex(pattern: &str) -> Result<PargArtifact, LowerError> {
    let source = regex_to_parg(pattern)?;
    compile_source_to_artifact(&source)
}

/// Lower a regex to artifact JSON text (full-match semantics).
pub fn lower_regex_to_json(pattern: &str) -> Result<String, LowerError> {
    let source = regex_to_parg(pattern)?;
    compile_source_to_json(&source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(schema: &str) -> PargArtifact {
        lower(schema).unwrap_or_else(|err| panic!("schema lowers: {err}\n{schema}"))
    }

    fn accepts(artifact: &PargArtifact, text: &str) -> bool {
        artifact.parse_shape("main", text).is_ok()
    }

    #[test]
    fn scalar_types_and_literals() {
        let a = artifact(r#"{"type": "string"}"#);
        assert!(accepts(&a, r#""hi""#));
        assert!(accepts(&a, r#""""#));
        assert!(!accepts(&a, "1"));
        assert!(!accepts(&a, "null"));
        let a = artifact(r#"{"type": ["string", "null"]}"#);
        assert!(accepts(&a, "null"));
        assert!(accepts(&a, r#""x""#));
        assert!(!accepts(&a, "true"));
        let a = artifact(r#"{"const": "hello"}"#);
        assert!(accepts(&a, r#""hello""#));
        assert!(accepts(&a, r#""\u0068ello""#));
        assert!(!accepts(&a, r#""hell""#));
        let a = artifact(r#"{"enum": [1, "two", null, true]}"#);
        assert!(accepts(&a, "1"));
        assert!(accepts(&a, "1.0"));
        assert!(accepts(&a, "10e-1"));
        assert!(accepts(&a, r#""two""#));
        assert!(accepts(&a, "null"));
        assert!(accepts(&a, "true"));
        assert!(!accepts(&a, "2"));
        assert!(!accepts(&a, "false"));
    }

    #[test]
    fn object_properties_required_additional() {
        let a = artifact(
            r#"{
                "type": "object",
                "properties": {"name": {"type": "string"}, "age": {"type": "integer"}},
                "required": ["name"],
                "additionalProperties": false
            }"#,
        );
        assert!(accepts(&a, r#"{"name": "x"}"#));
        assert!(accepts(&a, r#"{"age": 3, "name": "x"}"#));
        assert!(accepts(&a, r#"{ "name" : "x" , "age" : 3 }"#));
        assert!(!accepts(&a, r#"{"age": 3}"#));
        assert!(!accepts(&a, r#"{"name": "x", "extra": 1}"#));
        assert!(!accepts(&a, r#"{"name": 1}"#));
        assert!(!accepts(&a, r#""name""#));
        let b = artifact(
            r#"{
                "type": "object",
                "properties": {"a": {"type": "integer"}},
                "additionalProperties": {"type": "boolean"}
            }"#,
        );
        assert!(accepts(&b, r#"{"a": 1, "other": true}"#));
        assert!(accepts(&b, r#"{}"#));
        assert!(!accepts(&b, r#"{"other": 1}"#));
    }

    #[test]
    fn array_items_and_bounds() {
        let a = artifact(
            r#"{"type": "array", "items": {"type": "integer"}, "minItems": 1, "maxItems": 3}"#,
        );
        assert!(accepts(&a, "[1]"));
        assert!(accepts(&a, "[1, 2, 3]"));
        assert!(accepts(&a, "[ 1 , 2 ]"));
        assert!(!accepts(&a, "[]"));
        assert!(!accepts(&a, "[1,2,3,4]"));
        assert!(!accepts(&a, "[1, \"x\"]"));
        let b = artifact(
            r#"{"type": "array", "prefixItems": [{"type": "string"}, {"type": "integer"}], "items": false}"#,
        );
        assert!(accepts(&b, "[]"));
        assert!(accepts(&b, r#"["a"]"#));
        assert!(accepts(&b, r#"["a", 1]"#));
        assert!(!accepts(&b, r#"["a", 1, 2]"#));
        assert!(!accepts(&b, r#"[1]"#));
    }

    #[test]
    fn string_lengths_patterns_and_formats() {
        let a = artifact(r#"{"type": "string", "minLength": 2, "maxLength": 4}"#);
        assert!(accepts(&a, r#""ab""#));
        assert!(accepts(&a, r#""abcd""#));
        assert!(accepts(&a, r#""\u00e9x""#));
        assert!(!accepts(&a, r#""a""#));
        assert!(!accepts(&a, r#""abcde""#));
        let a = artifact(r#"{"type": "string", "pattern": "^[a-z]+$"}"#);
        assert!(accepts(&a, r#""abc""#));
        assert!(!accepts(&a, r#""aBc""#));
        let a = artifact(r#"{"type": "string", "pattern": "foo"}"#);
        assert!(accepts(&a, r#""xfooy""#));
        assert!(accepts(&a, r#""foo""#));
        assert!(!accepts(&a, r#""fo""#));
        let a = artifact(r#"{"type": "string", "format": "date-time"}"#);
        assert!(accepts(&a, r#""2024-02-29T12:00:00Z""#));
        assert!(accepts(&a, r#""2024-02-29t12:00:00z""#));
        assert!(!accepts(&a, r#""2023-02-29T12:00:00Z""#));
        assert!(!accepts(&a, r#""2024-02-29 12:00:00""#));
        let a = artifact(r#"{"type": "string", "format": "int32"}"#);
        assert!(accepts(&a, r#""anything""#));
        let a = artifact(r#"{"type": "string", "format": "uri"}"#);
        assert!(accepts(&a, r#""https://example.com/a?b=c#d""#));
        assert!(!accepts(&a, r#""not a uri""#));
        assert!(accepts(&a, r#""urn:isbn:0451450523""#));
        let a = artifact(r#"{"type": "string", "format": "ipv6"}"#);
        assert!(accepts(&a, r#""2001:0db8:85a3:0000:0000:8a2e:0370:7334""#));
        assert!(accepts(&a, r#""::1""#));
        assert!(accepts(&a, r#""::ffff:192.0.2.128""#));
        assert!(!accepts(&a, r#""2001:0db8:85a3:0000:0000:8a2e:0370""#));
        assert!(!accepts(
            &a,
            r#""2001:0db8:85a3:0000:0000:8a2e:0370:7334:1""#
        ));
    }

    #[test]
    fn numeric_bounds_and_integrality() {
        let a = artifact(r#"{"type": "number", "minimum": 0, "maximum": 100}"#);
        assert!(accepts(&a, "0"));
        assert!(accepts(&a, "99.5"));
        assert!(accepts(&a, "1e2"));
        assert!(!accepts(&a, "-1"));
        assert!(!accepts(&a, "100.001"));
        let a = artifact(r#"{"type": "integer", "exclusiveMinimum": 0, "exclusiveMaximum": 10}"#);
        assert!(accepts(&a, "1"));
        assert!(accepts(&a, "5.0"));
        assert!(!accepts(&a, "0"));
        assert!(!accepts(&a, "10"));
        assert!(!accepts(&a, "5.5"));
        let a = artifact(r#"{"type": "integer", "multipleOf": 1}"#);
        assert!(accepts(&a, "7"));
        assert!(!accepts(&a, "7.5"));
    }

    #[test]
    fn combinators_and_defs() {
        let a = artifact(
            r##"{
                "$defs": {"pos": {"type": "integer", "minimum": 1}},
                "anyOf": [{"type": "string"}, {"$ref": "#/$defs/pos"}, {"type": "null"}]
            }"##,
        );
        assert!(accepts(&a, r#""x""#));
        assert!(accepts(&a, "5"));
        assert!(accepts(&a, "null"));
        assert!(!accepts(&a, "0"));
        let a = artifact(
            r#"{
                "allOf": [
                    {"type": "object", "properties": {"a": {"type": "integer"}}},
                    {"required": ["a"], "properties": {"a": {"minimum": 5}}}
                ]
            }"#,
        );
        assert!(accepts(&a, r#"{"a": 5}"#));
        assert!(!accepts(&a, r#"{"a": 4}"#));
        assert!(!accepts(&a, r#"{}"#));
        assert!(!accepts(&a, "5"));
        let a = artifact(r#"{"anyOf": [{"const": 1}, {"const": "x"}]}"#);
        assert!(accepts(&a, "1"));
        assert!(accepts(&a, r#""x""#));
        let err = lower(r#"{"oneOf": [{"type": "object"}, {"type": "object"}]}"#)
            .expect_err("overlapping oneOf must fail");
        assert!(err.to_string().contains("oneOf"), "{err}");
        let err =
            lower(r#"{"oneOf": [{"const": 1}, {"const": 2}]}"#).expect("disjoint oneOf lowers");
        assert!(err.parse_shape("main", "1").is_ok());
        assert!(err.parse_shape("main", "2").is_ok());
        assert!(err.parse_shape("main", "3").is_err());
    }

    #[test]
    fn recursive_refs() {
        let a = artifact(
            r##"{
                "$defs": {"node": {
                    "type": "object",
                    "properties": {"v": {"type": "integer"}, "kids": {"type": "array", "items": {"$ref": "#/$defs/node"}}},
                    "required": ["v"],
                    "additionalProperties": false
                }},
                "$ref": "#/$defs/node"
            }"##,
        );
        assert!(accepts(&a, r#"{"v": 1}"#));
        assert!(accepts(
            &a,
            r#"{"v": 1, "kids": [{"v": 2}, {"v": 3, "kids": []}]}"#
        ));
        assert!(!accepts(&a, r#"{"v": 1, "kids": [{"v": "x"}]}"#));
        assert!(!accepts(&a, r#"{"v": 1, "kids": [{}]}"#));
    }

    #[test]
    fn required_lookahead_checks_top_level_keys_only() {
        let a = artifact(
            r#"{
                "type": "object",
                "properties": {"a": {"type": "integer"}, "b": {"type": "string"}},
                "required": ["a", "b"],
                "additionalProperties": false
            }"#,
        );
        assert!(accepts(&a, r#"{"a": 1, "b": "x"}"#));
        assert!(accepts(&a, r#"{"b": "x", "a": 1}"#));
        assert!(accepts(&a, r#"{"a": 1, "b": "x"}"#));
        assert!(!accepts(&a, r#"{"a": 1}"#));
        assert!(!accepts(&a, r#"{"b": "x"}"#));
        assert!(!accepts(&a, r#"{"a": 1, "b": "x", "c": 2}"#));
        assert!(!accepts(&a, r#"{"a": 1, "b": 2}"#));
        // The required key nested inside another member's value does not
        // satisfy the top-level requirement.
        let nested = artifact(
            r#"{
                "type": "object",
                "properties": {"a": {"type": "integer"}, "x": {}},
                "required": ["a"]
            }"#,
        );
        assert!(accepts(&nested, r#"{"x": 0, "a": 1}"#));
        assert!(!accepts(&nested, r#"{"x": {"a": 1}}"#));
        assert!(!accepts(&nested, r#"{"x": [{"a": 1}]}"#));
        assert!(accepts(&nested, r#"{"a": 1, "x": {"a": 2}}"#));
    }

    #[test]
    fn recursive_ref_intersection_fails_loudly() {
        // Regression: the object language on the left used to be
        // dropped silently when a nested intersection hit the
        // recursive-$ref limit, leaving only the array kind (valid
        // objects rejected, JsonSchemaStore---jsonld).
        let err = lower(
            r##"{
                "$schema": "http://json-schema.org/draft-04/schema#",
                "definitions": {"node": {
                    "type": "object",
                    "properties": {"next": {"$ref": "#/definitions/node"}},
                    "allOf": [{"properties": {"next": {
                        "type": "object",
                        "properties": {"v": {"type": "string"}}
                    }}}]
                }},
                "$ref": "#/definitions/node"
            }"##,
        )
        .expect_err("must fail loudly instead of dropping the object kind");
        let message = err.to_string();
        assert!(
            message.contains("allOf over a recursive $ref"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn wide_single_state_object_parses_without_depth_blowup() {
        // Regression: a 160-property object (Github_ultra---o9981)
        // recursed once per key and exceeded the parser's call-depth
        // limit; the single-state body is now a repetition.
        let mut properties = String::from("{");
        let mut instance = String::from("{");
        for i in 0..160 {
            if i > 0 {
                properties.push(',');
                instance.push(',');
            }
            properties.push_str(&format!(r#""key_{i}":{{"type":"integer"}}"#));
            instance.push_str(&format!(r#""key_{i}":{i}"#));
        }
        properties.push('}');
        instance.push('}');
        let schema = format!(r#"{{"type":"object","properties":{properties}}}"#);
        let a = artifact(&schema);
        assert!(accepts(&a, &instance));
        let bad = instance.replacen(r#""key_0":0"#, r#""key_0":"x""#, 1);
        assert!(!accepts(&a, &bad));
    }

    #[test]
    fn unsupported_constructs_fail_loudly_by_name() {
        for (schema, needle) in [
            (r#"{"type": "array", "uniqueItems": true}"#, "uniqueItems"),
            (
                r#"{"type": "array", "contains": {"type": "string"}}"#,
                "contains",
            ),
            (r#"{"type": "number", "multipleOf": 5}"#, "multipleOf"),
            (r#"{"type": "string", "pattern": "^(?!x)"}"#, "look-around"),
            (
                r#"{"type": "string", "pattern": "(a)\\1"}"#,
                "back-reference",
            ),
            (r#"{"$ref": "other.json#/a"}"#, "$ref external"),
            (r#"{"type": "string", "format": "iri"}"#, "format"),
            (
                r#"{"not": {"type": "object", "properties": {"a": {}}}}"#,
                "not",
            ),
        ] {
            let err = lower(schema).expect_err("must fail");
            let message = err.to_string();
            assert!(
                message.contains(needle),
                "{schema}: {message} missing {needle}"
            );
        }
    }

    #[test]
    fn mask_open_end_to_end() {
        use crate::constrain::{SessionOracle, Token};
        let schema = r#"{
            "type": "object",
            "properties": {"kind": {"enum": ["cat", "dog"]}, "age": {"type": "integer", "minimum": 0}},
            "required": ["kind"],
            "additionalProperties": false
        }"#;
        let artifact = lower(schema).expect("lowers");
        let vocab: Vec<Token> = [
            "{", "}", "\"kind\"", ":", ",", "\"cat\"", "\"dog\"", "\"age\"", "0", "1", "9", " ",
            "\"x\"",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, text)| Token {
            id: i as u64,
            text: text.to_string(),
        })
        .collect();
        let artifact_json = serde_json::to_string(artifact.envelope_value()).unwrap();
        let mut oracle = SessionOracle::open_with_vocab(&artifact_json, None, vocab.clone())
            .expect("mask session opens");
        let mut wire = vec![0u8; oracle.wire_len()];
        let written = oracle.mask_for_wire_into("", &mut wire);
        assert_eq!(written, wire.len());
        let mut allowed: Vec<&str> = Vec::new();
        for (index, byte) in wire.iter().enumerate() {
            for bit in 0..8 {
                if byte & (1u8 << bit) != 0 {
                    let id = (index * 8 + bit) as u64;
                    if let Some(token) = vocab.iter().find(|t| t.id == id) {
                        allowed.push(token.text.as_str());
                    }
                }
            }
        }
        assert!(allowed.contains(&"{"), "opening brace allowed: {allowed:?}");
        assert!(
            !allowed.contains(&"\"cat\""),
            "no bare string at the start: {allowed:?}"
        );
        assert!(
            !allowed.contains(&"}"),
            "the closing brace is not a valid first token: {allowed:?}"
        );
        // Step through a valid generation: {"kind":"cat"}
        let mut generated = String::new();
        let mut step_wire = vec![0u8; oracle.wire_len()];
        for token in ["{", "\"kind\"", ":", "\"cat\"", "}"] {
            let _ = oracle.mask_advance_into(token, &mut step_wire);
            generated.push_str(token);
        }
        assert!(artifact.parse_shape("main", &generated).is_ok());
    }

    #[test]
    fn mask_allows_subtoken_literals_and_does_not_leak_lookahead() {
        use crate::constrain::{SessionOracle, Token};
        let byte_vocab = |count: usize| -> Vec<Token> {
            (0..count)
                .map(|b| Token {
                    id: b as u64,
                    text: char::from_u32(b as u32).unwrap_or('\u{fffd}').to_string(),
                })
                .collect()
        };
        let allowed_at = |schema: &str, prefix: &str| -> Vec<char> {
            let artifact = lower(schema).expect("lowers");
            let artifact_json = serde_json::to_string(artifact.envelope_value()).unwrap();
            let vocab = byte_vocab(256);
            let mut oracle =
                SessionOracle::open_with_vocab(&artifact_json, None, vocab).expect("opens");
            let mut wire = vec![0u8; oracle.wire_len()];
            let written = oracle.mask_for_wire_into(prefix, &mut wire);
            assert_eq!(written, wire.len());
            (32u32..127)
                .filter(|b| wire[(*b / 8) as usize] & (1u8 << (*b % 8)) != 0)
                .map(|b| char::from_u32(b).unwrap())
                .collect()
        };
        // Multi-character literals are emitted as per-character atoms so a
        // tokenizer can split them: `true`/`false` at a value start.
        let bool_allowed = allowed_at(r#"{"type": "boolean"}"#, "");
        assert!(bool_allowed.contains(&'t'), "{bool_allowed:?}");
        assert!(bool_allowed.contains(&'f'), "{bool_allowed:?}");
        // A required-key lookahead scans only the base entry menu: it must
        // not leak arbitrary JSON value starts at `kind`'s value position.
        let schema = r#"{
            "type": "object",
            "properties": {"kind": {"enum": ["cat", "dog"]}, "active": {"type": "boolean"}},
            "required": ["kind"],
            "additionalProperties": false
        }"#;
        let kind_value = allowed_at(schema, r#"{"kind": "#);
        assert!(kind_value.contains(&'"'), "{kind_value:?}");
        assert!(
            !kind_value.iter().any(|c| c.is_ascii_digit()),
            "required lookahead leaked value starts: {kind_value:?}"
        );
        let kind_quote = allowed_at(schema, r#"{"kind": ""#);
        assert!(kind_quote.contains(&'c'), "{kind_quote:?}");
        assert!(kind_quote.contains(&'d'), "{kind_quote:?}");
        let active_value = allowed_at(schema, r#"{"kind": "cat", "active": "#);
        assert!(active_value.contains(&'t'), "{active_value:?}");
        assert!(active_value.contains(&'f'), "{active_value:?}");
    }

    #[test]
    fn regex_to_parg_standalone() {
        let a = lower_regex(r"(ab|cd)+").expect("regex lowers");
        assert!(a.parse_shape("main", "ab").is_ok());
        assert!(a.parse_shape("main", "abcdab").is_ok());
        assert!(a.parse_shape("main", "ac").is_err());
        assert!(a.parse_shape("main", "").is_err());
        let err = regex_to_parg("(?=x)").expect_err("lookahead rejected");
        assert!(err.to_string().contains("look-around"), "{err}");
    }
    #[test]
    fn draft04_integer_is_lexical() {
        // python-jsonschema's draft-04 `integer` is Python `int`: a
        // fraction or exponent token is rejected; draft-06+ accepts any
        // integral value.
        let draft4 = artifact(
            r#"{"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}"#,
        );
        assert!(accepts(&draft4, "1"));
        assert!(accepts(&draft4, "-0"));
        assert!(!accepts(&draft4, "1.0"));
        assert!(!accepts(&draft4, "1e2"));
        let draft4_bounded = artifact(
            r#"{"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer", "minimum": 1, "maximum": 31}"#,
        );
        assert!(accepts(&draft4_bounded, "15"));
        assert!(!accepts(&draft4_bounded, "15.0"));
        assert!(!accepts(&draft4_bounded, "0"));
        assert!(!accepts(&draft4_bounded, "32"));
        let modern = artifact(r#"{"type": "integer"}"#);
        assert!(accepts(&modern, "1.0"));
        assert!(accepts(&modern, "1e2"));
        assert!(!accepts(&modern, "1.5"));
    }

    #[test]
    fn long_bounded_groups_lower_directly() {
        // Census regression: the unanchored `{162}` search pattern used
        // to emit a 164-state reset chain whose reference cycle
        // overflowed the PARG compiler's recursive rule-tree walk.
        let a = artifact(r#"{"type": "string", "pattern": "[a-zA-Z0-9_-]{162}"}"#);
        let run = "a".repeat(162);
        assert!(accepts(&a, &format!("\"{run}\"")));
        assert!(accepts(&a, &format!("\"x{run}x\"")));
        assert!(!accepts(&a, &format!("\"{}\"", "a".repeat(161))));
        let split = format!("\"{}{}!{}\"", "a".repeat(80), "", "a".repeat(81));
        assert!(!accepts(&a, &split));
        // Any JSON spelling decodes to the same characters.
        let escaped = format!("\"\\u0061{}\"", "b".repeat(161));
        assert!(accepts(&a, &escaped));

        let mac = artifact(
            r#"{"type": "string", "pattern": "([0-9a-fA-F][0-9a-fA-F](:|-)){4}([0-9a-fA-F][0-9a-fA-F])"}"#,
        );
        assert!(accepts(&mac, r#""aa:bb:cc:dd:ee""#));
        assert!(accepts(&mac, r#""AA-BB-CC-DD-EF""#));
        assert!(accepts(&mac, r#""x aa:bb:cc:dd:ee y""#));
        assert!(!accepts(&mac, r#""aa:bb:cc:dd:e""#));
        assert!(!accepts(&mac, r#""gg:bb:cc:dd:ee""#));
    }

    #[test]
    fn direct_pattern_anchor_semantics() {
        let anchored = artifact(r#"{"type": "string", "pattern": "^[a-zA-Z0-9_.-]+$"}"#);
        assert!(accepts(&anchored, r#""abc""#));
        assert!(accepts(&anchored, r#""a.b-c""#));
        // Python `$` also matches before a final newline.
        assert!(accepts(&anchored, r#""abc\n""#));
        assert!(!accepts(&anchored, r#""""#));
        assert!(!accepts(&anchored, r#""a b""#));
        assert!(!accepts(&anchored, r#""a\nb""#));

        let date = artifact(r#"{"type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}$"}"#);
        assert!(accepts(&date, r#""2026-01-01""#));
        assert!(accepts(&date, r#""2026-01-01\n""#));
        assert!(!accepts(&date, r#""2026-1-01""#));
        assert!(!accepts(&date, r#""2026-01-01x""#));

        let nullable = artifact(r#"{"type": "string", "pattern": "a?"}"#);
        assert!(accepts(&nullable, r#""""#));
        assert!(accepts(&nullable, r#""xyz""#));
        assert!(accepts(&nullable, r#""b""#));

        let empty = artifact(r#"{"type": "string", "pattern": "^$"}"#);
        assert!(accepts(&empty, r#""""#));
        assert!(accepts(&empty, r#""\n""#));
        assert!(!accepts(&empty, r#""a""#));

        // Patterns outside the direct subset fall back to the DFA path.
        let suffix = artifact(r#"{"type": "string", "pattern": "\\.pdf$"}"#);
        assert!(accepts(&suffix, r#""x.pdf""#));
        assert!(!accepts(&suffix, r#""x.pdfx""#));
        assert!(!accepts(&suffix, r#""x.pdf ""#));
        assert!(!accepts(&suffix, r#""""#));
    }
    #[test]
    fn oversize_schema_fails_loudly() {
        let big = format!(
            r#"{{"type": "string", "description": "{}"}}"#,
            "x".repeat(130 * 1024)
        );
        let err = lower(&big).expect_err("oversize schema is rejected");
        assert!(
            matches!(err, LowerError::Limit { .. }) && err.to_string().contains("schema size"),
            "{err}"
        );
    }
}
