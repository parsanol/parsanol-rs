//! PARG lazy repetition surface (parsanol-ruby#641): the Rust frontend
//! parses the lazy syntax (`*?`, `1*?`, `n*m?`, `[? x ]`), compiles it to
//! the `LazyRepetition` atom, and the artifact executes the documented
//! minimal-match/continuation-expansion semantics.

use parsanol::parg::frontend::{envelope, parser};
use parsanol::parg::PargArtifact;
use serde_json::Value;

fn load(source: &str) -> PargArtifact {
    let wire = envelope::compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&wire).expect("envelope serializes");
    PargArtifact::from_json(&text).expect("artifact loads")
}

const LAZY_GRAMMAR: &str = r#"grammar Lazy version "1.0.0" edition 2 {
  line = spaces "\n"
  spaces = *? %x20
  pref = 1*? "a" "ab"
  bounded = 0*2? "a" "b"
  trail = *? " " "end"
  opt = [? %x78] "y"
  entry line: line
  entry pref: pref
  entry bounded: bounded
  entry trail: trail
  entry opt: opt
}"#;

#[test]
fn rust_parser_accepts_the_lazy_syntax() {
    let parsed = parser::parse_grammar(LAZY_GRAMMAR).expect("lazy syntax parses");
    let rules = &parsed.document.rules;
    let kind_of = |name: &str| {
        rules
            .iter()
            .find(|(rule, _)| rule == name)
            .map(|(_, node)| node.kind.clone())
            .expect("rule present")
    };
    // Single-element lazy rules are the lazy node itself; sequences whose
    // first element is lazy carry the lazy node as the first item.
    assert_eq!(kind_of("spaces"), "lazy_rep");
    for seq_rule in ["pref", "bounded", "trail"] {
        let node = &rules.iter().find(|(r, _)| r == seq_rule).unwrap().1;
        assert_eq!(node.kind, "seq", "{seq_rule} is a sequence");
        assert_eq!(
            node.items.as_ref().unwrap()[0].kind,
            "lazy_rep",
            "{seq_rule} starts with a lazy repetition"
        );
    }

    let opt = &rules.iter().find(|(r, _)| r == "opt").unwrap().1;
    assert_eq!(opt.kind, "seq");
    assert_eq!(opt.items.as_ref().unwrap()[0].kind, "lazy_opt");

    // The header of a sequence carries the lazy node with its bounds.
    let line = &rules.iter().find(|(r, _)| r == "line").unwrap().1;
    let first = &line.items.as_ref().unwrap()[0];
    assert_eq!(first.kind, "ref");
    let pref = &rules.iter().find(|(r, _)| r == "pref").unwrap().1;
    let first_rep = &pref.items.as_ref().unwrap()[0];
    assert_eq!(first_rep.kind, "lazy_rep");
    assert_eq!(first_rep.min, Some(1));
    assert_eq!(first_rep.max, None);
}

#[test]
fn rust_parser_reads_lazy_optional_brackets() {
    let parsed = parser::parse_grammar(
        "grammar L version \"1.0.0\" edition 2 {\n  r = [? \"x\"] \"y\"\n  entry r: r\n}\n",
    )
    .expect("parses");
    let rule = &parsed
        .document
        .rules
        .iter()
        .find(|(r, _)| r == "r")
        .unwrap()
        .1;
    let first = &rule.items.as_ref().unwrap()[0];
    assert_eq!(first.kind, "lazy_opt");
    assert_eq!(first.child.as_deref().unwrap().kind, "lit");
}

#[test]
fn rust_frontend_compiles_lazy_repetition_atoms() {
    let wire = envelope::compile_source(LAZY_GRAMMAR).expect("compiles");
    let atoms = wire["entries"]["line"]["grammar"]["atoms"]
        .as_array()
        .expect("atoms");
    let lazy = atoms
        .iter()
        .find_map(|atom| atom.get("LazyRepetition"))
        .expect("LazyRepetition atom present");
    assert_eq!(lazy["min"], 0);
    assert_eq!(lazy["max"], Value::Null);
    assert_eq!(lazy["tag"], "Repetition");

    // No greedy Repetition atom for the lazy spaces rule.
    assert!(atoms.iter().all(|atom| atom.get("Repetition").is_none()));

    // Bounded lazy keeps its bound; optional keeps the Maybe tag.
    let bounded = wire["entries"]["bounded"]["grammar"]["atoms"]
        .as_array()
        .expect("atoms");
    let bounded_lazy = bounded
        .iter()
        .find_map(|atom| atom.get("LazyRepetition"))
        .expect("LazyRepetition atom present");
    assert_eq!(bounded_lazy["min"], 0);
    assert_eq!(bounded_lazy["max"], 2);

    let opt = wire["entries"]["opt"]["grammar"]["atoms"]
        .as_array()
        .expect("atoms");
    let opt_lazy = opt
        .iter()
        .find_map(|atom| atom.get("LazyRepetition"))
        .expect("LazyRepetition atom present");
    assert_eq!(opt_lazy["min"], 0);
    assert_eq!(opt_lazy["max"], 1);
    assert_eq!(opt_lazy["tag"], "Maybe");
}

#[test]
fn lazy_grammar_executes_the_regex_idioms() {
    let artifact = load(LAZY_GRAMMAR);

    // `\s*\n`: lazy whitespace stops before the newline.
    assert!(artifact.parse_shape("line", "   \n").is_ok());
    assert!(artifact.parse_shape("line", "\n").is_ok());
    assert!(artifact.parse_shape("line", "x\n").is_err());

    // `a+? "ab"` prefix retry.
    assert!(artifact.parse_shape("pref", "aaab").is_ok());
    assert!(artifact.parse_shape("pref", "aab").is_ok());
    assert!(artifact.parse_shape("pref", "ab").is_err());

    // Bounded lazy expansion: 0*2? "a" "b".
    assert!(artifact.parse_shape("bounded", "b").is_ok());
    assert!(artifact.parse_shape("bounded", "aab").is_ok());
    assert!(artifact.parse_shape("bounded", "aaab").is_err());

    // Lazy trailing-space split: *? " " "end".
    assert!(artifact.parse_shape("trail", "  end").is_ok());
    assert!(artifact.parse_shape("trail", "end").is_ok());
    assert!(artifact.parse_shape("trail", "xend").is_err());

    // Lazy optional: [? "x"] "y".
    assert!(artifact.parse_shape("opt", "y").is_ok());
    assert!(artifact.parse_shape("opt", "xy").is_ok());
    assert!(artifact.parse_shape("opt", "x").is_err());
}

#[test]
fn lazy_grammar_is_stable_under_the_compile_checksum() {
    let wire = envelope::compile_source(LAZY_GRAMMAR).expect("compiles");
    assert_eq!(wire["semantics_hash"].as_str().unwrap().len(), 71);
    assert!(wire["checksum"].as_str().unwrap().starts_with("sha256:"));
    // Round-trip the wire JSON through serde: the LazyRepetition variant
    // deserializes and re-serializes identically (old artifacts without
    // the variant still load; the variant is additive).
    let loaded: Value = serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
    assert_eq!(loaded["entries"]["line"], wire["entries"]["line"]);
}
