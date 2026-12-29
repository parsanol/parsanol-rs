//! Normative text export (#902): a sealed PARG artifact renders as
//! deterministic, human-readable ABNF/EBNF. The laws this file pins:
//! the golden fixtures byte-for-byte, byte-identical re-renders, the
//! `##` doc comments carried through, the artifact-checksum header,
//! the exact lookahead class subtraction, rejections that name their
//! construct, imported rules rendering from their entry grammars, the
//! packed and JSON loads rendering identically, and the whole
//! conformance corpus walking — every grammar exports cleanly or
//! rejects naming the construct, never silently — and the runtime doors
//! (the C ABI and the Ruby extension tier) rendering the Rust API's own
//! bytes.

use parsanol::parg::export_text::{export_text_envelope, TextFormat};
use parsanol::parg::frontend::envelope::compile_source;
use parsanol::PargArtifact;
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

/// The conformance corpus, shipped with the workspace.
fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("corpus")
        .join("conformance")
}

fn corpus_artifact(name: &str) -> PargArtifact {
    let path = corpus_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("corpus artifact {} missing: {err}", path.display()));
    PargArtifact::from_json(&text)
        .unwrap_or_else(|err| panic!("corpus artifact {name} rejected: {err}"))
}

/// The golden fixture grammar: docs, classes, a fold, bounded and open
/// repetitions, an optional, a choice, and a skip declaration.
const GOLDEN: &str = r##"## The golden export fixture: docs, classes, fold, bounded and
## open repetitions, an optional, a choice, and a skip declaration.
grammar GoldenExport version "2.3.1" edition "v2" {
  ## ws = whitespace between tokens.
  ws = 1*( %x20 / %x09 )
  ## word = lowercase letters and digits, at least two.
  word = 2*( %x61-7A / %x30-39 )
  ## item = a word or a quoted span.
  item = word / %x22 *%x20-21 %x22
  ## mode = the case-insensitive keyword, one of off/on.
  mode = %i"on" / %i"off"
  ## row = items joined by commas, optionally followed by a bang.
  row = item *( "," item ) [ "!" ] mode

  skip = ws

  entry row: row
}
"##;

/// The checksum line is producer-pinned (it covers the compiler
/// version), so the golden fixtures compare the text with it blanked;
/// the header law pins the line's presence separately. The rendered
/// text ends with exactly one newline; the join keeps it.
fn strip_checksum(text: &str) -> String {
    let mut stripped = text
        .lines()
        .map(|line| {
            if line.starts_with("; artifact checksum:") || line.starts_with("/* artifact checksum:")
            {
                "CHECKSUM"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    stripped.push('\n');
    stripped
}

#[test]
fn golden_abnf_fixture_is_pinned() {
    let envelope = compile_source(GOLDEN).expect("the golden grammar compiles");
    let text = export_text_envelope(&envelope, TextFormat::Abnf).unwrap();
    assert_eq!(strip_checksum(&text), GOLDEN_ABNF);
}

#[test]
fn golden_ebnf_fixture_is_pinned() {
    let envelope = compile_source(GOLDEN).expect("the golden grammar compiles");
    let text = export_text_envelope(&envelope, TextFormat::Ebnf).unwrap();
    assert_eq!(strip_checksum(&text), GOLDEN_EBNF);
}

/// The same render, with the checksum line in place: the header pins
/// the identity of the artifact the text was rendered from.
#[test]
fn the_header_pins_the_artifact_checksum_and_identity() {
    let envelope = compile_source(GOLDEN).expect("the golden grammar compiles");
    let checksum = envelope
        .get("checksum")
        .and_then(Value::as_str)
        .expect("compile_source stamps a checksum")
        .to_string();
    let text = export_text_envelope(&envelope, TextFormat::Abnf).unwrap();
    assert!(
        text.contains(&format!("; artifact checksum: {checksum}\n")),
        "the header carries the artifact checksum"
    );
    assert!(text.contains("; grammar: GoldenExport\n"));
    assert!(text.contains("; version: 2.3.1\n"));
    assert!(text.contains("; default entry: row\n"));
    assert!(text.contains("; entry row\n"));
    // The EBNF dialect carries the same facts in its own comments.
    let text = export_text_envelope(&envelope, TextFormat::Ebnf).unwrap();
    assert!(text.contains(&format!("/* artifact checksum: {checksum} */")));
}

#[test]
fn doc_comments_carry_into_the_text() {
    let artifact = corpus_artifact("atomic_skip");
    for format in [TextFormat::Abnf, TextFormat::Ebnf] {
        let text = artifact.export_text(format).unwrap();
        // The multi-line doc renders one comment line per source line,
        // in the dialect's comment syntax.
        let (open, close) = match format {
            TextFormat::Abnf => ("; ", ""),
            TextFormat::Ebnf => ("/* ", " */"),
        };
        assert!(
            text.contains(&format!(
                "{open}Non-atomic: trivia injects before every terminal, so the rule's{close}\n"
            )),
            "{format:?}: the doc's first line rides the rule: {text}"
        );
        assert!(
            text.contains(&format!(
                "{open}own sequence may split across trivia, and the entry receives{close}\n"
            )),
            "{format:?}: the doc's continuation lines ride the rule: {text}"
        );
        assert!(
            text.contains("skip = trivia\n") || text.contains("skip ::= trivia\n"),
            "{format:?}: the skip declaration is part of the language contract"
        );
        assert!(
            text.contains(&format!(
                "{open}atomic rule: matches contiguously, no trivia injection.{close}\n"
            )),
            "{format:?}: the atomic annotation rides its rule"
        );
    }
}

/// The exactness law for the one predicate shape a context-free text
/// carries: `!"{" !"}" %x20-10ffff` is the exact class subtraction.
#[test]
fn the_lookahead_subtraction_is_exact() {
    let source = r#"grammar Subtract version "1.0.0" edition "v2" {
  ## body = a brace-free prose run.
  body = *( !"{" !"}" %x20-10ffff )
  entry main: body
}
"#;
    let envelope = compile_source(source).expect("compiles");
    let abnf = export_text_envelope(&envelope, TextFormat::Abnf).unwrap();
    assert!(
        abnf.contains("*( %x20-7a / %x7c / %x7e-10ffff )"),
        "the subtraction lowers exactly: {abnf}"
    );
    let ebnf = export_text_envelope(&envelope, TextFormat::Ebnf).unwrap();
    assert!(
        ebnf.contains("[#x20-#x7a#x7c#x7e-#x10ffff]*"),
        "the subtraction lowers exactly: {ebnf}"
    );
}

/// The quoted-string idiom (`!"\"" / "\\" ANY`) subtracts through the
/// builtin `ANY` and an alternation of single characters.
#[test]
fn the_quoted_string_idiom_subtracts_through_a_builtin() {
    let artifact = corpus_artifact("unicode_quoted");
    let abnf = artifact.export_text(TextFormat::Abnf).unwrap();
    assert!(
        abnf.contains("*( %x0-21 / %x23-5b / %x5d-10ffff )"),
        "quote and backslash subtract from ANY exactly: {abnf}"
    );
}

/// Every unspellable construct rejects NAMING itself, with the
/// dialect prefix — never a silent drop, never a panic.
#[test]
fn unsupported_constructs_reject_naming_themselves() {
    let cases: [(&str, &str); 4] = [
        // A positive lookahead has no spelling in either dialect.
        (
            r#"grammar P version "1.0.0" edition "v2" {
  x = &"ab" "cd"
  entry main: x
}
"#,
            "a positive lookahead (&x)",
        ),
        // A lookahead at the end of a sequence guards nothing.
        (
            r#"grammar P version "1.0.0" edition "v2" {
  x = 1*%x61-7a !"="
  entry main: x
}
"#,
            "guards nothing consumable",
        ),
        // A Unicode category has no class spelling.
        (
            r#"grammar P version "1.0.0" edition "v2" {
  x = 1*%p{L}
  entry main: x
}
"#,
            "unicode category %p{L}",
        ),
        // A lexer token layer's `tokens` block is not a rule structure
        // the normative text carries (#1154).
        (
            r#"grammar P version "1.0.0" edition 2 {
  tokens {
    WORD = "ab"
  }
  x = WORD EOF
  entry main: x
}
"#,
            "lexer token layer",
        ),
    ];
    for (source, expected) in cases {
        let envelope = compile_source(source).expect("the case compiles");
        for format in [TextFormat::Abnf, TextFormat::Ebnf] {
            let error = export_text_envelope(&envelope, format)
                .expect_err("the construct must reject")
                .message;
            assert!(
                error.starts_with(dialect_prefix(format)),
                "{format:?}: the rejection carries the dialect prefix: {error}"
            );
            assert!(
                error.contains(expected),
                "{format:?}: the rejection names the construct: {error}"
            );
        }
    }
}

/// Rules imported through `use` render from the envelope entries that
/// carry them, under the qualified spelling the references use.
#[test]
fn imported_rules_render_from_their_entry_grammars() {
    let artifact = corpus_artifact("imports");
    let abnf = artifact.export_text(TextFormat::Abnf).unwrap();
    assert!(
        abnf.contains("main = helper-code \"!\"\n"),
        "the qualified reference spells with the ABNF name alphabet: {abnf}"
    );
    assert!(
        abnf.contains("helper-code = 2%x61-7a\n"),
        "the imported rule renders from its entry grammar: {abnf}"
    );
    let ebnf = artifact.export_text(TextFormat::Ebnf).unwrap();
    assert!(
        ebnf.contains("main ::= helper.code \"!\"\n"),
        "EBNF names render verbatim: {ebnf}"
    );
    assert!(
        ebnf.contains("helper.code ::= [#x61-#x7a] [#x61-#x7a]\n"),
        "the imported rule renders from its entry grammar: {ebnf}"
    );
}

/// Determinism: the same artifact bytes render byte-identical text,
/// and the packed load (format v2) renders what the JSON load renders.
#[test]
fn exports_are_byte_identical_and_packed_equals_json() {
    let path = corpus_dir().join("entries.json");
    let text = std::fs::read_to_string(&path).expect("corpus artifact present");
    let artifact = PargArtifact::from_json(&text).expect("verifies");
    let packed =
        PargArtifact::from_bytes(&PargArtifact::pack(&text).expect("packs")).expect("verifies");
    for format in [TextFormat::Abnf, TextFormat::Ebnf] {
        let json_text = artifact.export_text(format).unwrap();
        assert_eq!(
            json_text,
            artifact.export_text(format).unwrap(),
            "{format:?}: a second render of the same artifact diverges"
        );
        assert_eq!(
            packed.export_text(format).unwrap(),
            json_text,
            "{format:?}: the packed load renders different text"
        );
    }
}

/// The whole conformance corpus: every grammar exports cleanly or
/// rejects naming the construct, in both dialects. The rejection set
/// is pinned — a new corpus grammar that rejects, or a construct that
/// silently stopped rejecting, fails here.
#[test]
fn every_conformance_grammar_exports_cleanly_or_names_the_construct() {
    let mut names: Vec<String> = std::fs::read_dir(corpus_dir())
        .expect("the conformance corpus ships with the workspace")
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.to_str()? == "json" {
                path.file_stem()?.to_str().map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    assert!(
        names.len() >= 48,
        "the conformance corpus shrank: {} files",
        names.len()
    );
    // The grammars whose constructs no normative text can carry (and
    // whose rejections name them): the non-subtraction lookaheads and
    // behind-guard, the Unicode categories, the table-driven
    // alternatives, the non-ASCII folds, and the runtime state machine
    // (#644: state atoms/declarations have no context-free ABNF/EBNF
    // equivalent).
    const EXPECTED_REJECTIONS: [&str; 16] = [
        "adoc_monospace",
        "casefold_nonascii",
        "guard_capture",
        "lookahead",
        "lookahead_positive",
        "lookbehind",
        "preprocess_ops",
        "preprocess_table",
        "state_dsl_644",
        "table_overlap",
        "trivia_capture",
        "unicode_categories",
        "unicode_classes",
        "unicode_fold",
        "unicode_lookbehind",
        "unicode_word_boundary",
    ];
    let expected: std::collections::BTreeSet<&str> = EXPECTED_REJECTIONS.into_iter().collect();
    let mut clean = 0usize;
    let mut rejected: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for name in &names {
        let artifact = corpus_artifact(name);
        let mut ok = 0usize;
        for format in [TextFormat::Abnf, TextFormat::Ebnf] {
            match artifact.export_text(format) {
                Ok(text) => {
                    assert_eq!(
                        text,
                        artifact.export_text(format).unwrap(),
                        "{name} {format:?}: a second render diverges"
                    );
                    ok += 1;
                }
                Err(error) => {
                    rejected.insert(name.clone());
                    assert!(
                        error.message.starts_with(dialect_prefix(format)),
                        "{name} {format:?}: the rejection must carry the dialect prefix: {}",
                        error.message
                    );
                }
            }
        }
        if ok == 2 {
            clean += 1;
        } else {
            assert_eq!(
                ok, 0,
                "{name}: one dialect exports while the other rejects — the outcome \
                 must be pinned per construct, not per dialect accident"
            );
        }
    }
    let rejection_refs: std::collections::BTreeSet<&str> =
        rejected.iter().map(String::as_str).collect();
    assert_eq!(
        rejection_refs, expected,
        "the rejection set moved — pin the new outcome deliberately"
    );
    assert!(
        clean >= 37,
        "the clean-export set shrank: {clean} of {} render in both dialects",
        names.len()
    );
}

// ---------------------------------------------------------------------------
// The runtime doors (parsanol-rs#902's cross-engine leg): the C ABI and the
// Ruby extension tier render the Rust API's own bytes -- the pins above --
// and refuse in one voice. The wasm tier's `exportText` export is pinned in
// `ffi::wasm`'s own tests (the JS stubs panic off-wasm).
// ---------------------------------------------------------------------------

/// The golden fixture's envelope as JSON text: what every door takes.
fn golden_envelope_json() -> String {
    let envelope = compile_source(GOLDEN).expect("the golden grammar compiles");
    serde_json::to_string(&envelope).unwrap()
}

/// Read an owned C ABI string and release it exactly once.
fn take(ptr: *mut std::os::raw::c_char) -> String {
    assert!(!ptr.is_null(), "the call returned NULL: {}", last_error());
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { parsanol::ffi::c::parsanol_parg_free(ptr) };
    text
}

fn last_error() -> String {
    unsafe { CStr::from_ptr(parsanol::ffi::c::parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned()
}

/// A grammar whose positive lookahead no normative text can spell.
const LOOKAHEAD: &str = r#"grammar P version "1.0.0" edition "v2" {
  x = &"ab" "cd"
  entry main: x
}
"#;

fn lookahead_envelope_json() -> String {
    let envelope = compile_source(LOOKAHEAD).expect("the lookahead grammar compiles");
    serde_json::to_string(&envelope).unwrap()
}

/// The C ABI: `parsanol_parg_export_text` carries the pinned text in both
/// dialects -- byte-identical to the Rust tier, checksum line included --
/// and every refusal is NULL with the reason in the last error.
#[test]
fn the_c_abi_renders_the_pinned_text() {
    use parsanol::ffi::c::parsanol_parg_export_text;

    let envelope = CString::new(golden_envelope_json()).unwrap();
    let abnf = CString::new("abnf").unwrap();
    let ebnf = CString::new("ebnf").unwrap();
    let rust = compile_source(GOLDEN).unwrap();

    let text = take(unsafe { parsanol_parg_export_text(envelope.as_ptr(), abnf.as_ptr()) });
    assert_eq!(strip_checksum(&text), GOLDEN_ABNF);
    assert_eq!(
        text,
        export_text_envelope(&rust, TextFormat::Abnf).unwrap(),
        "the C ABI renders the Rust tier's bytes"
    );

    let text = take(unsafe { parsanol_parg_export_text(envelope.as_ptr(), ebnf.as_ptr()) });
    assert_eq!(strip_checksum(&text), GOLDEN_EBNF);
    assert_eq!(
        text,
        export_text_envelope(&rust, TextFormat::Ebnf).unwrap(),
        "the C ABI renders the Rust tier's bytes"
    );

    // An unknown dialect names itself and the supported ones.
    let unknown = CString::new("gbnf").unwrap();
    assert!(unsafe { parsanol_parg_export_text(envelope.as_ptr(), unknown.as_ptr()) }.is_null());
    assert_eq!(
        last_error(),
        "unknown text format \"gbnf\" (supported: abnf, ebnf)"
    );

    // An envelope that is not JSON never reaches the renderer.
    let malformed = CString::new("{").unwrap();
    assert!(unsafe { parsanol_parg_export_text(malformed.as_ptr(), abnf.as_ptr()) }.is_null());
    assert!(
        last_error().starts_with("envelope is not valid JSON: "),
        "a malformed envelope names itself"
    );

    // A construct no dialect spells: the engine's own refusal, the
    // dialect-prefixed text the Rust tier returns.
    let lookahead = CString::new(lookahead_envelope_json()).unwrap();
    for (name, format) in [("abnf", TextFormat::Abnf), ("ebnf", TextFormat::Ebnf)] {
        let name = CString::new(name).unwrap();
        assert!(unsafe { parsanol_parg_export_text(lookahead.as_ptr(), name.as_ptr()) }.is_null());
        assert_eq!(
            last_error(),
            export_text_envelope(&compile_source(LOOKAHEAD).unwrap(), format)
                .unwrap_err()
                .message,
            "the tiers must refuse in one voice"
        );
    }

    // The NULL contracts.
    let null: *const std::os::raw::c_char = std::ptr::null();
    assert!(unsafe { parsanol_parg_export_text(null, abnf.as_ptr()) }.is_null());
    assert!(unsafe { parsanol_parg_export_text(envelope.as_ptr(), null) }.is_null());
    assert!(
        !last_error().is_empty(),
        "every NULL rejection names itself"
    );
}

// ---------------------------------------------------------------------------
// The Ruby extension tier: the door `ffi::ruby::init` registers as
// Parsanol::Native._parg_export_text. A Ruby envelope reaches it as the JSON
// text `JSON.generate` writes, so the tier is pinned through the JSON-text
// core the door wraps, and through the door itself (its success path runs
// without a Ruby VM; the raise needs one, so the gem's spec drives that).
// ---------------------------------------------------------------------------

#[cfg(feature = "ruby")]
mod ruby_tier {
    use super::*;
    use parsanol::ffi::ruby::{export_text as door_export_text, parg_export_text};

    /// The golden bytes through the door, in both dialects, and through the
    /// registered function itself.
    #[test]
    fn the_door_renders_the_pinned_text() {
        let envelope = golden_envelope_json();
        for (name, pinned) in [("abnf", GOLDEN_ABNF), ("ebnf", GOLDEN_EBNF)] {
            let text = door_export_text(&envelope, name)
                .unwrap_or_else(|error| panic!("{name}: the door renders: {error}"));
            assert_eq!(
                strip_checksum(&text),
                pinned,
                "{name}: the door carries the pins"
            );
            let registered = parg_export_text(envelope.clone(), name.to_string())
                .unwrap_or_else(|error| panic!("{name}: the registered door renders: {error}"));
            assert_eq!(
                registered, text,
                "{name}: the registered door is the core it wraps"
            );
        }
    }

    /// The refusals raise the exact text the C ABI leaves in its last
    /// error: the tiers must refuse in one voice.
    #[test]
    fn the_door_refuses_in_the_c_abis_words() {
        use parsanol::ffi::c::parsanol_parg_export_text;

        let envelope = CString::new(golden_envelope_json()).unwrap();
        let abnf = CString::new("abnf").unwrap();

        // A dialect nobody renders.
        let unknown = door_export_text(envelope.to_str().unwrap(), "gbnf").unwrap_err();
        assert_eq!(
            unknown,
            "unknown text format \"gbnf\" (supported: abnf, ebnf)"
        );
        let gbnf = CString::new("gbnf").unwrap();
        assert!(unsafe { parsanol_parg_export_text(envelope.as_ptr(), gbnf.as_ptr()) }.is_null());
        assert_eq!(last_error(), unknown, "the tiers must refuse in one voice");

        // A construct no dialect spells.
        let lookahead = lookahead_envelope_json();
        let refused = door_export_text(&lookahead, "abnf").unwrap_err();
        assert!(
            refused.starts_with("abnf text export:") && refused.contains("a positive lookahead"),
            "the refusal names the construct: {refused}"
        );
        let lookahead = CString::new(lookahead).unwrap();
        assert!(unsafe { parsanol_parg_export_text(lookahead.as_ptr(), abnf.as_ptr()) }.is_null());
        assert_eq!(last_error(), refused, "the tiers must refuse in one voice");

        // An envelope that is not JSON never reaches the renderer.
        let malformed = door_export_text("{", "abnf").unwrap_err();
        assert!(malformed.starts_with("envelope is not valid JSON: "));
    }
}

/// The golden ABNF fixture (checksum line blanked): pinned byte-exact.
const GOLDEN_ABNF: &str = r#"; normative ABNF export of a sealed PARG artifact.
; grammar: GoldenExport
; version: 2.3.1
CHECKSUM
; captures and bindings are schema data of the artifact, not part of this text.
; default entry: row
; entry row

; the skip declaration: trivia injected between tokens.
skip = ws
; word = lowercase letters and digits, at least two.
word = 2*( %x61-7a / %x30-39 )
; item = a word or a quoted span.
item = word / %x22 *%x20-21 %x22
; mode = the case-insensitive keyword, one of off/on.
mode = %i"on" / %i"off"
; row = items joined by commas, optionally followed by a bang.
row = item *( "," item ) [ "!" ] mode
; ws = whitespace between tokens.
ws = 1*( %x20 / %x9 )
"#;

/// The golden EBNF fixture (checksum line blanked): pinned byte-exact.
const GOLDEN_EBNF: &str = r#"/* normative EBNF export of a sealed PARG artifact. */
/* grammar: GoldenExport */
/* version: 2.3.1 */
CHECKSUM
/* captures and bindings are schema data of the artifact, not part of this text. */
/* default entry: row */
/* entry row */

/* the skip declaration: trivia injected between tokens. */
skip ::= ws
/* word = lowercase letters and digits, at least two. */
word ::= ( [#x61-#x7a] | [#x30-#x39] ) ( [#x61-#x7a] | [#x30-#x39] ) ( [#x61-#x7a] | [#x30-#x39] )*
/* item = a word or a quoted span. */
item ::= word | [#x22] [#x20-#x21]* [#x22]
/* mode = the case-insensitive keyword, one of off/on. */
mode ::= ( "O" / "o" ) ( "N" / "n" ) | ( "O" / "o" ) ( "F" / "f" ) ( "F" / "f" )
/* row = items joined by commas, optionally followed by a bang. */
row ::= item ( "," item )* "!"? mode
/* ws = whitespace between tokens. */
ws ::= ( [#x20] | [#x9] )+
"#;

/// The error prefixes are the module's contract; the dialect spellings
/// live here so the assertions carry no private-API calls.
fn dialect_prefix(format: TextFormat) -> &'static str {
    match format {
        TextFormat::Abnf => "abnf text export:",
        TextFormat::Ebnf => "ebnf text export:",
    }
}
