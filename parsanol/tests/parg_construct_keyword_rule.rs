//! Regression (parsanol-rs#1128): a rule whose name collides with a
//! construct keyword (`render` / `derive` / `import`) must parse as a
//! rule, and skipping a construct must not underflow on a stray `}`.

use parsanol::parg::frontend::parser;

#[test]
fn rule_named_import_parses_as_a_rule() {
    // The LML grammar declares `import = [ whitespace ] "import" "{" ... "}"`.
    let source = r#"grammar KeywordRule version "1.0.0" edition 2 {
  import = "import" "{" ( 1*nonspace ) as imports "}"
  nonspace = %x61-7A
  entry main: import
}
"#;
    let document = parser::parse(source).expect("a rule named import parses");
    assert!(document.rules.iter().any(|(name, _)| name == "import"));
    assert!(document.rules.iter().any(|(name, _)| name == "nonspace"));
    assert_eq!(
        document.entries,
        vec![("main".to_string(), "import".to_string())]
    );
}

#[test]
fn construct_blocks_are_still_skipped() {
    let source = r#"grammar SkipConstruct version "1.0.0" edition 2 {
  main = "a"
  render { "x" }
  import {
    foo "bar"
  }
  entry main: main
}
"#;
    let document = parser::parse(source).expect("construct blocks are skipped");
    assert!(document.rules.iter().any(|(name, _)| name == "main"));
    assert!(!document.rules.iter().any(|(name, _)| name == "import"));
}

#[test]
fn stray_close_brace_in_a_construct_is_an_error_not_a_panic() {
    let source = r#"grammar StrayBrace version "1.0.0" edition 2 {
  main = "a"
  render }
  entry main: main
}
"#;
    let error = parser::parse(source).expect_err("stray '}' is refused");
    assert!(!error.message.is_empty());
}
