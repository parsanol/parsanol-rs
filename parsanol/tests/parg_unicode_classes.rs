//! parsanol-ruby#642: Unicode-native character classes, the word-boundary
//! predicate, behind-guard categories and class sets, and explicit
//! case-fold controls — compiled by the Rust PARG frontend and executed
//! identically by the tree walker and the bytecode VM.

use parsanol::parg::frontend::{compile, parser};
use parsanol::portable::arena::AstArena;
use parsanol::portable::bytecode::{compile_bytecode, parse_with_vm};
use parsanol::portable::grammar::Grammar;
use parsanol::portable::parser::PortableParser;

fn compile_entry(source: &str, entry: &str) -> Grammar {
    let (parsed, mode) = parser::parse_grammar_with_mode(source).expect("source parses");
    let tables = compile::Tables::default();
    compile::compile_entry_mode(
        &parsed.document,
        entry,
        &tables,
        &parsed.atomic_rules,
        mode.as_deref(),
    )
    .unwrap_or_else(|err| panic!("compile failed for entry {entry}: {err}"))
}

fn walker_accepts(grammar: &Grammar, input: &str) -> bool {
    let mut arena = AstArena::for_input(input.len());
    let mut parser = PortableParser::new(grammar, input, &mut arena);
    parser.parse().is_ok()
}

fn vm_accepts(grammar: &Grammar, input: &str) -> bool {
    let program = compile_bytecode(grammar.clone()).expect("VM compiles the grammar");
    let mut arena = AstArena::for_input(input.len());
    match parse_with_vm(&program, input, &mut arena) {
        Ok(result) => result.end_pos == input.len(),
        Err(_) => false,
    }
}

fn expect_outcome(source: &str, entry: &str, accepts: &[&str], rejects: &[&str]) {
    let grammar = compile_entry(source, entry);
    for input in accepts {
        assert!(
            walker_accepts(&grammar, input),
            "walker unexpectedly rejected {input:?} ({entry})"
        );
        assert!(
            vm_accepts(&grammar, input),
            "vm unexpectedly rejected {input:?} ({entry})"
        );
    }
    for input in rejects {
        assert!(
            !walker_accepts(&grammar, input),
            "walker unexpectedly accepted {input:?} ({entry})"
        );
        assert!(
            !vm_accepts(&grammar, input),
            "vm unexpectedly accepted {input:?} ({entry})"
        );
    }
}

const CLASSES: &str = r#"grammar Shorthand version "1.0.0" edition "v2" {
  word = 1*\w as word
  digit = 1*\d as digit
  space = 1*\s as space
  nonword = 1*\W as nonword
  letter = 1*%c{letter} as letter
  upper = 1*%c{upper} as upper
  xdigit = 1*%c{xdigit} as xdigit
  folded = 1*%i%x61-63 as folded
  exact = 1*%s%x61-63 as exact
  folded_cat = %i%p{Lu} as folded_cat
  entry word: word
  entry digit: digit
  entry space: space
  entry nonword: nonword
  entry letter: letter
  entry upper: upper
  entry xdigit: xdigit
  entry folded: folded
  entry exact: exact
  entry folded_cat: folded_cat
}"#;

#[test]
fn shorthand_classes_match_documented_unicode_sets() {
    expect_outcome(
        CLASSES,
        "word",
        &["café", "e\u{301}", "日本語", "ДОН", "abc_123", "a٠b"],
        &["😀", "—", " "],
    );
    expect_outcome(CLASSES, "digit", &["٠١٢", "012"], &["a1", "²"]);
    expect_outcome(CLASSES, "space", &[" \t\u{a0}\u{2028}"], &["x", "\u{200b}"]);
    expect_outcome(CLASSES, "nonword", &["😀—"], &["a"]);
}

#[test]
fn named_classes_and_fold_controls() {
    expect_outcome(CLASSES, "letter", &["é日"], &["1"]);
    expect_outcome(CLASSES, "upper", &["ÉД"], &["é"]);
    expect_outcome(CLASSES, "xdigit", &["deadBEEF09"], &["g"]);
    expect_outcome(CLASSES, "folded", &["aBc"], &["d"]);
    expect_outcome(CLASSES, "exact", &["abc"], &["A"]);
    expect_outcome(CLASSES, "folded_cat", &["a", "A"], &["1"]);
}

const FOLD_EDGES: &str = r#"grammar FoldEdge version "1.0.0" edition "v2" {
  s = %i%x73
  k = %i%x6B
  i = %i%x69
  big_i = %i%x49
  entry s: s
  entry k: k
  entry i: i
  entry big_i: big_i
}"#;

#[test]
fn case_folding_is_unicode_simple_fold_not_python_re_extras() {
    // Long s and Kelvin sign fold to s / k in Unicode simple folding.
    expect_outcome(FOLD_EDGES, "s", &["s", "S", "ſ"], &[]);
    expect_outcome(FOLD_EDGES, "k", &["k", "K", "K"], &[]);
    // Python re's IGNORECASE extras (İ/ı) do not fold here.
    expect_outcome(FOLD_EDGES, "i", &["i", "I"], &["İ", "ı"]);
    expect_outcome(FOLD_EDGES, "big_i", &["i", "I"], &["ı", "İ"]);
}

const BOUNDARY: &str = r#"grammar Boundary version "1.0.0" edition "v2" {
  kw = \b %i"if" \b
  cjk = \b %i"日本" \b
  combining = \b %x65 %x301 \b
  combining_inner = \b %x65 \B %x301 \b
  astral_word = \b %x1F600 \b
  astral_join = %x61 \b %x1F600
  start_word = \b %x61
  start_nonboundary = \B %x61
  entry kw: kw
  entry cjk: cjk
  entry combining: combining
  entry combining_inner: combining_inner
  entry astral_word: astral_word
  entry astral_join: astral_join
  entry start_word: start_word
  entry start_nonboundary: start_nonboundary
}"#;

#[test]
fn word_boundary_is_identical_in_walker_and_vm() {
    expect_outcome(
        BOUNDARY,
        "kw",
        &["if", "IF"],
        &["iffy", " if", "if ", "", "i"],
    );
    expect_outcome(BOUNDARY, "cjk", &["日本"], &["日本語"]);
    expect_outcome(BOUNDARY, "combining", &["e\u{301}"], &[]);
    expect_outcome(BOUNDARY, "combining_inner", &["e\u{301}"], &[]);
    expect_outcome(BOUNDARY, "astral_word", &[], &["😀"]);
    expect_outcome(BOUNDARY, "astral_join", &["a😀"], &[]);
    expect_outcome(BOUNDARY, "start_word", &["a"], &[]);
    expect_outcome(BOUNDARY, "start_nonboundary", &[], &["a"]);
}

const BOUNDARY_SKIP: &str = r#"grammar BoundarySkip version "1.0.0" edition "v2" {
  ws = %x20
  skip = ws
  kw = \b %i"if" \b
  entry main: kw
}"#;

#[test]
fn injected_skip_trivia_does_not_move_the_boundary() {
    expect_outcome(BOUNDARY_SKIP, "main", &["if", " if "], &["iffy"]);
}

#[test]
fn word_boundary_predicate_definition() {
    use parsanol::portable::char_class::{is_parg_word_char, parg_word_boundary};

    assert!(is_parg_word_char('é'));
    assert!(is_parg_word_char('\u{301}')); // combining mark stays in the word run
    assert!(is_parg_word_char('日'));
    assert!(is_parg_word_char('_'));
    assert!(is_parg_word_char('\u{200d}')); // ZWJ: Join_Control
    assert!(!is_parg_word_char('😀'));
    assert!(!is_parg_word_char('—'));
    assert!(!is_parg_word_char(' '));

    assert!(parg_word_boundary("if", 0));
    assert!(!parg_word_boundary("if", 1));
    assert!(parg_word_boundary("if", 2));

    let e_acute = "e\u{301}";
    assert!(parg_word_boundary(e_acute, 0));
    assert!(!parg_word_boundary(e_acute, 1)); // between e and the combining mark
    assert!(parg_word_boundary(e_acute, e_acute.len()));

    let a_emoji = "a😀";
    assert!(parg_word_boundary(a_emoji, 1)); // a | emoji
    assert!(!parg_word_boundary(a_emoji, a_emoji.len())); // end after a non-word
    assert!(!parg_word_boundary("😀", 0));

    assert!(parg_word_boundary("日本語", 0));
    assert!(!parg_word_boundary("日本語", 3)); // inside the word
    assert!(parg_word_boundary("日本語", "日本語".len()));
}

const LOOKBEHIND: &str = r#"grammar LookbehindU version "1.0.0" edition "v2" {
  letter = (%x61 / %x31) &< %p{L} %x21
  many = (%x61 / %x31) &< %p{N} %x21
  union = (%x61 / %x31 / %x20) &< (%p{L} / %x30-39) %x21
  neg = (%x61 / %x20) !< %p{L} %x21
  folded = %x61 &< %i%x41-5A %x21
  unfolded = %x61 &< %x41-5A %x21
  seq = %x61 %x62 &< %x61.62 %x21
  seq_bad = %x61 %x63 &< %x61.62 %x21
  entry letter: letter
  entry many: many
  entry union: union
  entry neg: neg
  entry folded: folded
  entry unfolded: unfolded
  entry seq: seq
  entry seq_bad: seq_bad
}"#;

#[test]
fn behind_guards_accept_categories_and_class_sets() {
    expect_outcome(LOOKBEHIND, "letter", &["a!"], &["1!"]);
    expect_outcome(LOOKBEHIND, "many", &["1!"], &["a!"]);
    expect_outcome(LOOKBEHIND, "union", &["a!", "1!"], &[" !"]);
    expect_outcome(LOOKBEHIND, "neg", &[" !"], &["a!"]);
    expect_outcome(LOOKBEHIND, "folded", &["a!"], &[]);
    expect_outcome(LOOKBEHIND, "unfolded", &[], &["a!"]);
    expect_outcome(LOOKBEHIND, "seq", &["ab!"], &[]);
    expect_outcome(LOOKBEHIND, "seq_bad", &[], &["ac!"]);
}

#[test]
fn wire_encoding_is_additive_and_exact() {
    let source = r#"grammar Wire version "1.0.0" edition "v2" {
  main = \w %c{letter} %i%x61-63 \b &< %p{L}
  entry main: main
}"#;
    let grammar = compile_entry(source, "main");
    let json = serde_json::to_value(&grammar).expect("grammar serializes");
    let atoms = json["atoms"].as_array().expect("atoms array");

    let find = |pred: &dyn Fn(&serde_json::Value) -> bool| -> bool { atoms.iter().any(pred) };
    assert!(find(&|a| {
        a == &serde_json::json!({"Re": {"pattern": "[\\p{Alphabetic}\\p{M}\\p{Nd}\\p{Pc}\\p{Join_Control}]"}})
    }));
    assert!(find(
        &|a| a == &serde_json::json!({"Re": {"pattern": "[\\p{L}]"}})
    ));
    assert!(find(&|a| {
        a == &serde_json::json!({"Re": {"pattern": "(?i:[\\x61-\\x63])"}})
    }));
    assert!(find(&|a| {
        a == &serde_json::json!({"WordBoundary": {"positive": true}})
    }));
    assert!(find(&|a| {
        a == &serde_json::json!({
            "Lookbehind": {
                "look": {"Regex": {"source": "[\\p{L}]"}},
                "positive": true
            }
        })
    }));
}
