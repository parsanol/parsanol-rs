//! The PARG text surface of the lexer token layer (rs#1105): a
//! `tokens { … }` block declares token rules per mode; parser-side
//! references to a token rule (or `EOF`) compile to the `Token` atom;
//! the entry root is wrapped in the `Tokens` atom carrying the layer.

use parsanol::parg::frontend::{envelope, parser};
use parsanol::parg::PargArtifact;

fn load(source: &str) -> PargArtifact {
    let wire = envelope::compile_source(source).expect("grammar compiles");
    let text = serde_json::to_string(&wire).expect("envelope serializes");
    PargArtifact::from_json(&text).expect("artifact loads")
}

const GRAMMAR: &str = r#"grammar TokensBlock version "1.0.0" edition 2 {
  tokens {
    WS = 1*( %x20 / %x09 / %x0A ) -> skip
    COMMENT = ( "/" "/" *( %x20-7E ) ) -> channel(HIDDEN)
    NAME = ( %x41-5A *( %x41-5A / %x30-39 ) )
    NUM = ( %x30-39 ) -> type(NUMBER)
    HEX = ( %x30-39 ) -> more
    HEX_END = ( %x41-46 ) -> type(HEXADEC)
    mode STR {
      OPEN = %x22 -> pushMode(STR)
      TEXT = ( %x61-7A ) -> more
      CLOSE = %x22 -> popMode
    }
  }
  piece = NAME / NUMBER / HEXADEC
  prog = 1*piece EOF
  entry main: prog
}"#;

#[test]
fn the_tokens_block_parses_and_compiles() {
    let parsed = parser::parse_grammar_with_tokens(GRAMMAR).expect("tokens block parses");
    let decls = &parsed.4;
    assert_eq!(decls.default_mode, "DEFAULT_MODE");
    let names = decls.rule_names();
    assert!(names.contains(&"NAME".to_string()));
    assert!(names.contains(&"NUM".to_string()));
    assert!(decls.modes.iter().any(|m| m.name == "STR"));
    let str_mode = decls.modes.iter().find(|m| m.name == "STR").unwrap();
    assert_eq!(str_mode.rules.len(), 3);

    let artifact = load(GRAMMAR);
    let grammar = artifact.grammar("main").expect("grammar loads");
    let wire = grammar.to_json().unwrap();
    assert!(
        wire.contains("\"Tokens\""),
        "the layer wrapper rides the root"
    );
    assert!(
        wire.contains("\"Token\""),
        "token references compile to Token atoms"
    );
}

#[test]
fn token_longest_match_skip_hidden_type_and_more_run_end_to_end() {
    let artifact = load(GRAMMAR);
    // NAME wins over shorter candidates; skip and hidden spans vanish.
    assert!(artifact.parse_shape("main", "  AB12  //hi\n  CD\n").is_ok());
    // `NUM` is typed NUMBER: the parser's NUMBER reference matches.
    assert!(artifact.parse_shape("main", "42").is_ok());
    // `HEX` is `more`, `HEX_END` emits type HEXADEC spanning both matches.
    assert!(artifact.parse_shape("main", "9A").is_ok());
    // An unlexable byte is an error token.
    assert!(artifact.parse_shape("main", "$").is_err());
}

#[test]
fn a_token_rule_may_not_be_named_eof_or_collide_with_a_rule() {
    let eof_named = r#"grammar Bad version "1.0.0" edition 2 {
  tokens {
    EOF = "x"
  }
  prog = EOF
  entry main: prog
}"#;
    let err = envelope::compile_source(eof_named).unwrap_err();
    assert!(err.contains("EOF"), "{}", err);

    let collides = r#"grammar Bad version "1.0.0" edition 2 {
  tokens {
    prog = "x"
  }
  prog = "y"
  entry main: prog
}"#;
    let err = envelope::compile_source(collides).unwrap_err();
    assert!(
        err.contains("both a parser rule and a token rule"),
        "{}",
        err
    );
}

#[test]
fn an_undeclared_mode_target_is_a_compile_error() {
    let bad = r#"grammar Bad version "1.0.0" edition 2 {
  tokens {
    OPEN = "<" -> pushMode(NOWHERE)
  }
  prog = OPEN EOF
  entry main: prog
}"#;
    let err = envelope::compile_source(bad).unwrap_err();
    assert!(err.contains("undeclared mode"), "{}", err);
}

// ---------------------------------------------------------------------------
// Captures inside token rule bodies (rs#1171)
// ---------------------------------------------------------------------------

const CAPTURED_GRAMMAR: &str = r#"grammar TokensCapture version "1.0.0" edition 2 {
  tokens {
    A = ( %i"a" ) as A
    B = ( %i"b" ) as B
    WS = ( 1*( %x20 ) ) as WS -> skip
  }
  root = A B
  entry main: root
}"#;

/// Every `Named` capture name in a grammar wire (the static scan
/// Semalume's `capture_names` runs over the artifact's atom list).
fn named_names(grammar_json: &serde_json::Value) -> Vec<String> {
    fn walk(node: &serde_json::Value, out: &mut Vec<String>) {
        match node {
            serde_json::Value::Object(map) => {
                if let Some(named) = map.get("Named") {
                    if let Some(name) = named.get("name").and_then(|n| n.as_str()) {
                        out.push(name.to_string());
                    }
                }
                for value in map.values() {
                    walk(value, out);
                }
            }
            serde_json::Value::Array(items) => {
                for value in items {
                    walk(value, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(grammar_json, &mut out);
    out.sort();
    out.dedup();
    out
}

#[test]
fn token_rule_captures_compile_named_atoms_and_bind_in_the_tree() {
    let artifact = load(CAPTURED_GRAMMAR);
    let grammar = artifact.grammar("main").expect("grammar loads");
    let wire = grammar.to_json().unwrap();
    let names = named_names(&serde_json::from_str(&wire).unwrap());
    assert_eq!(
        names,
        vec!["A".to_string(), "B".to_string(), "WS".to_string()]
    );

    // The skipped WS capture never binds; A and B bind like classic
    // captures: the same shaped tree as the guard-lowered grammar.
    let classic = load(
        r#"grammar ClassicCapture version "1.0.0" edition 2 {
  skip = trivia
  trivia = 1*( WS )
  atomic A = ( %i"a" ) as A
  atomic B = ( %i"b" ) as B
  atomic WS = ( 1*( %x20 ) ) as WS
  root = A B
  entry main: root
}"#,
    );
    assert_eq!(
        artifact.parse_shape("main", "a b").unwrap(),
        classic.parse_shape("main", "a b").unwrap()
    );
}

/// The text of a leaf-shaped token capture in the parse_shape wire.
fn capture_text<'a>(shape: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    shape.get(name)?.get("value")?.as_str()
}

#[test]
fn a_capture_wrapping_a_token_rules_alternatives_keeps_longest_match() {
    let source = r#"grammar TokensCaptureAlt version "1.0.0" edition 2 {
  tokens {
    A = ( %i"a" / %i"ab" ) as A
  }
  root = A
  entry main: root
}"#;
    let artifact = load(source);
    let ab = artifact.parse_shape("main", "ab").unwrap();
    assert_eq!(capture_text(&ab, "A"), Some("ab"));
    let a = artifact.parse_shape("main", "a").unwrap();
    assert_eq!(capture_text(&a, "A"), Some("a"));
}

#[test]
fn a_capture_free_tokens_block_keeps_the_bare_token_tree() {
    let source = r#"grammar TokensPlain version "1.0.0" edition 2 {
  tokens {
    NAME = 1*( %x61-7A )
  }
  root = NAME
  entry main: root
}"#;
    let artifact = load(source);
    assert!(named_names(
        &serde_json::from_str(&artifact.grammar("main").unwrap().to_json().unwrap()).unwrap()
    )
    .is_empty());
    let shape = artifact.parse_shape("main", "abc").unwrap();
    assert_eq!(shape.get("value").and_then(|v| v.as_str()), Some("abc"));
}

#[test]
fn token_rule_captures_compile_to_the_reference_wire() {
    // The Ruby PARG compiler (parsanol 1.8.36.0) and the Rust frontend
    // must emit the same grammar for a captured tokens block: the
    // registry artifacts are Ruby-compiled while the bindings compile
    // through the Rust frontend.
    let artifact = load(CAPTURED_GRAMMAR);
    let grammar = artifact.grammar("main").expect("grammar loads");
    let wire: serde_json::Value =
        serde_json::from_str(&grammar.to_json().unwrap()).expect("grammar json");
    let reference: serde_json::Value = serde_json::from_str(
        r#"{"atoms":[{"Token":{"name":"A"}},{"Token":{"name":"B"}},{"Sequence":{"atoms":[0,1]}},{"Re":{"pattern":"(?i:a)"}},{"Named":{"name":"A","atom":3}},{"Re":{"pattern":"(?i:b)"}},{"Named":{"name":"B","atom":5}},{"Re":{"pattern":"[ ]"}},{"Repetition":{"atom":7,"min":1,"max":null,"tag":"Repetition"}},{"Named":{"name":"WS","atom":8}},{"Tokens":{"layer":{"default_mode":"DEFAULT_MODE","modes":{"DEFAULT_MODE":[{"name":"A","atom":4,"commands":[]},{"name":"B","atom":6,"commands":[]},{"name":"WS","atom":9,"commands":["Skip"]}]}},"atom":2}}],"root":10}"#,
    )
    .expect("reference json");
    assert_eq!(wire, reference);
}
