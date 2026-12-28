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
