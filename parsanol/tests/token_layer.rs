//! The lexer token layer (rs#1105): engine specs for the `Tokens`
//! wrapper and the `Token` reference — longest match across a mode's
//! token rules (ties by rule order), `skip`/hidden channels, `more`,
//! the mode stack, `type()`, the reserved `EOF`, the error token, and
//! the parity pin that a grammar without the layer is unchanged.
//!
//! The PARG text form of the construct is covered by
//! `parg_tokens_block.rs`; the wire tags by `wire_atom_contract.rs`.

use parsanol::portable::arena::AstArena;
use parsanol::portable::ast::{AstNode, ParseError};
use parsanol::portable::grammar::{
    Atom, Grammar, RepetitionTag, TokenCommand, TokenLayer, TokenRule,
};
use parsanol::portable::parser::PortableParser;
use parsanol::portable::parslet_transform::to_parslet_compatible;
use parsanol::portable::transform::{ast_to_value, Value};

/// A tiny programmatic grammar builder for the specs.
struct B {
    g: std::cell::RefCell<Grammar>,
}

impl B {
    fn new() -> Self {
        Self {
            g: std::cell::RefCell::new(Grammar::new()),
        }
    }
    fn add(&self, atom: Atom) -> usize {
        self.g.borrow_mut().add_atom(atom)
    }
    fn re(&self, pattern: &str) -> usize {
        self.add(Atom::Re {
            pattern: pattern.to_string(),
        })
    }
    fn lit(&self, pattern: &str) -> usize {
        self.add(Atom::Str {
            pattern: pattern.to_string(),
        })
    }
    fn seq(&self, atoms: Vec<usize>) -> usize {
        self.add(Atom::Sequence { atoms })
    }
    fn alt(&self, atoms: Vec<usize>) -> usize {
        self.add(Atom::Alternative { atoms })
    }
    fn rep(&self, atom: usize, min: usize) -> usize {
        self.add(Atom::Repetition {
            atom,
            min,
            max: None,
            tag: RepetitionTag::Repetition,
        })
    }
    fn token(&self, name: &str) -> usize {
        self.add(Atom::Token {
            name: name.to_string(),
        })
    }
    fn rule(&self, name: &str, atom: usize, commands: Vec<TokenCommand>) -> TokenRule {
        TokenRule {
            name: name.to_string(),
            atom,
            commands,
        }
    }
    fn layer(&self, modes: Vec<(&str, Vec<TokenRule>)>) -> Box<TokenLayer> {
        let mut map = std::collections::BTreeMap::new();
        for (mode, rules) in modes {
            map.insert(mode.to_string(), rules);
        }
        Box::new(TokenLayer {
            default_mode: "DEFAULT_MODE".to_string(),
            modes: map,
        })
    }
    fn root(&self, layer: Box<TokenLayer>, atom: usize) -> Grammar {
        let idx = self.add(Atom::Tokens { layer, atom });
        self.set_root(idx);
        self.grammar()
    }
    fn set_root(&self, root: usize) {
        self.g.borrow_mut().root = root;
    }
    fn grammar(&self) -> Grammar {
        self.g.borrow().clone()
    }
}

/// Parse with the walker (prefix mode): the token leaf texts in order
/// and the end position on success (`Err` otherwise). Edition-2 trees
/// head each array with the rule's name string; the leaves follow.
fn run(grammar: &Grammar, input: &str) -> Result<(Vec<String>, usize), ParseError> {
    let mut arena = AstArena::new();
    let result = PortableParser::new(grammar, input, &mut arena).parse_with_end_pos()?;
    let mut leaves = Vec::new();
    collect_leaves(&result.value, &arena, input, &mut leaves);
    Ok((leaves, result.end_pos))
}

fn accepts(grammar: &Grammar, input: &str) -> bool {
    let mut arena = AstArena::new();
    PortableParser::new(grammar, input, &mut arena)
        .parse()
        .is_ok()
}

fn leaves(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn collect_leaves(node: &AstNode, arena: &AstArena, input: &str, out: &mut Vec<String>) {
    match node {
        AstNode::InputRef { offset, length } => {
            let start = *offset as usize;
            out.push(input[start..start + *length as usize].to_string());
        }
        AstNode::Array { pool_index, length } => {
            for item in arena.get_array(*pool_index as usize, *length as usize) {
                collect_leaves(&item, arena, input, out);
            }
        }
        _ => {}
    }
}

/// The asm8080 `argument` residual: `NUMBER` (`[0-9A-F]+`) is a prefix
/// of what `NAME` matches on `FOO`; ANTLR's lexer gives `FOO` to NAME.
/// The parser side is `Token(wanted) EOF`.
fn number_vs_name(number_first: bool, wanted: &str) -> Grammar {
    let b = B::new();
    let number = b.rep(b.re("[0-9A-F]"), 1);
    let name = b.seq(vec![b.re("[A-Z]"), b.rep(b.re("[A-Z0-9]"), 0)]);
    let number_rule = b.rule("NUMBER", number, vec![]);
    let name_rule = b.rule("NAME", name, vec![]);
    let rules = if number_first {
        vec![number_rule, name_rule]
    } else {
        vec![name_rule, number_rule]
    };
    let root = b.seq(vec![b.token(wanted), b.token("EOF")]);
    let layer = b.layer(vec![("DEFAULT_MODE", rules)]);
    b.root(layer, root)
}

#[test]
fn longest_match_wins_across_the_modes_rules_whatever_their_order() {
    for number_first in [true, false] {
        let name = number_vs_name(number_first, "NAME");
        // FOO: NUMBER can take only `F`; BAZE: only its `B`+`A` start — NAME wins both.
        assert!(accepts(&name, "FOO"), "number_first={number_first}");
        assert!(accepts(&name, "BAZE"), "number_first={number_first}");
        let number = number_vs_name(number_first, "NUMBER");
        assert!(
            run(&number, "FOO").is_err(),
            "no NUMBER token exists on FOO"
        );
        assert!(
            run(&number, "BAZE").is_err(),
            "no NUMBER token exists on BAZE"
        );
    }
}

#[test]
fn ties_break_by_declaration_order() {
    // `F` alone: NUMBER and NAME both match one char — the first rule wins.
    assert!(run(&number_vs_name(true, "NUMBER"), "F").is_ok());
    assert!(run(&number_vs_name(true, "NAME"), "F").is_err());
    assert!(run(&number_vs_name(false, "NAME"), "F").is_ok());
    assert!(run(&number_vs_name(false, "NUMBER"), "F").is_err());
    // `DEAD` is all hex digits: a four-char tie, decided the same way.
    assert!(run(&number_vs_name(true, "NUMBER"), "DEAD").is_ok());
    assert!(run(&number_vs_name(false, "NAME"), "DEAD").is_ok());
}

#[test]
fn a_rules_top_level_alternatives_are_longest_match_candidates_too() {
    let b = B::new();
    // ab / abc as ONE rule's alternatives: ANTLR's DFA takes `abc`.
    let rule = b.rule("A", b.alt(vec![b.lit("ab"), b.lit("abc")]), vec![]);
    let root = b.seq(vec![b.token("A"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![rule])]), root);
    assert_eq!(run(&grammar, "abc").unwrap(), (leaves(&["abc", ""]), 3));
    assert_eq!(run(&grammar, "ab").unwrap(), (leaves(&["ab", ""]), 2));
}

#[test]
fn inside_an_alternative_the_engines_peg_semantics_apply() {
    // The documented boundary: a nested alternative inside a sequence is
    // PEG (first alternative commits); only the rule's TOP-level
    // alternatives enter the longest-match contest.
    let b = B::new();
    let nested = b.seq(vec![b.lit("a"), b.alt(vec![b.lit("b"), b.lit("bc")])]);
    let rule = b.rule("A", nested, vec![]);
    let root = b.seq(vec![b.token("A"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![rule])]), root);
    assert_eq!(run(&grammar, "ab").unwrap(), (leaves(&["ab", ""]), 2));
    assert!(
        run(&grammar, "abc").is_err(),
        "the token is `ab`; `c` is an error token"
    );
}

#[test]
fn skip_and_hidden_channel_tokens_are_invisible_to_the_parser() {
    let b = B::new();
    let ws = b.rule(
        "WS",
        b.rep(b.re("[ \\t\\r\\n]"), 1),
        vec![TokenCommand::Skip],
    );
    let comment = b.rule(
        "COMMENT",
        b.seq(vec![b.lit("/*"), b.rep(b.re("[^*]"), 0), b.lit("*/")]),
        vec![TokenCommand::Channel("HIDDEN".to_string())],
    );
    let name = b.rule("NAME", b.rep(b.re("[a-z]"), 1), vec![]);
    let root = b.rep(b.token("NAME"), 1);
    let grammar = b.root(
        b.layer(vec![("DEFAULT_MODE", vec![ws, comment, name])]),
        root,
    );
    // Leading, inner and trailing hidden spans are walked over; the
    // leaves carry only the token text; the end position is the input end.
    assert_eq!(
        run(&grammar, "  ab /* x */ cd\n").unwrap(),
        (leaves(&["ab", "cd"]), 16)
    );
    // A leading hidden span is walked over before the first token; the
    // root needs a NAME, so a comment-only input fails on the NAME.
    assert!(accepts(&grammar, "/* x */ ab"), "a leading hidden span");
    assert!(run(&grammar, "/* only a comment */").is_err());
}

#[test]
fn more_continues_the_current_token() {
    let b = B::new();
    let part = b.rule(
        "PART",
        b.alt(vec![b.lit("a"), b.lit("b")]),
        vec![TokenCommand::More],
    );
    let end = b.rule("END", b.lit("c"), vec![]);
    let root = b.seq(vec![b.token("END"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![part, end])]), root);
    // `ababc` is ONE token (type END) spanning the whole text.
    assert_eq!(run(&grammar, "ababc").unwrap(), (leaves(&["ababc", ""]), 5));
    // A `more` rule never emits a token of its own.
    let b2 = B::new();
    let part2 = b2.rule("PART", b2.lit("a"), vec![TokenCommand::More]);
    let end2 = b2.rule("END", b2.lit("c"), vec![]);
    let root2 = b2.seq(vec![b2.token("PART"), b2.token("EOF")]);
    let grammar2 = b2.root(b2.layer(vec![("DEFAULT_MODE", vec![part2, end2])]), root2);
    assert!(run(&grammar2, "aac").is_err());
}

#[test]
fn push_mode_and_pop_mode_nest_as_a_stack() {
    // DEFAULT: `<` pushes M1; M1: `(` pushes M2, `[a-z]+`, `>` pops;
    // M2: `[0-9]+`, `>` pops. A single-slot mode lowering cannot restore
    // M1 after M2's `>` (the verilog residual); the stack does.
    let b = B::new();
    let start = b.rule(
        "START",
        b.lit("<"),
        vec![TokenCommand::PushMode("M1".to_string())],
    );
    let push = b.rule(
        "PUSH",
        b.lit("("),
        vec![TokenCommand::PushMode("M2".to_string())],
    );
    let id = b.rule("ID", b.rep(b.re("[a-z]"), 1), vec![]);
    let pop_inner = b.rule("POP", b.lit(">"), vec![TokenCommand::PopMode]);
    let pop_outer = b.rule("POP", b.lit(">"), vec![TokenCommand::PopMode]);
    let digits = b.rule("DIGITS", b.rep(b.re("[0-9]"), 1), vec![]);
    let root = b.seq(vec![
        b.token("START"),
        b.token("PUSH"),
        b.token("DIGITS"),
        b.token("POP"),
        b.token("ID"),
        b.token("POP"),
        b.token("EOF"),
    ]);
    let grammar = b.root(
        b.layer(vec![
            ("DEFAULT_MODE", vec![start]),
            ("M1", vec![push, id, pop_outer]),
            ("M2", vec![digits, pop_inner]),
        ]),
        root,
    );
    assert_eq!(
        run(&grammar, "<(12>ab>").unwrap(),
        (leaves(&["<", "(", "12", ">", "ab", ">", ""]), 8)
    );
    // Digits are not a token of M1 after the inner pop.
    assert!(run(&grammar, "<(a1>ab>").is_err());
}

#[test]
fn pop_mode_on_an_empty_stack_keeps_the_mode() {
    let b = B::new();
    let x = b.rule("X", b.lit("x"), vec![TokenCommand::PopMode]);
    let y = b.rule("Y", b.lit("y"), vec![]);
    let root = b.seq(vec![b.token("X"), b.token("Y"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![x, y])]), root);
    assert_eq!(run(&grammar, "xy").unwrap(), (leaves(&["x", "y", ""]), 2));
}

#[test]
fn mode_switches_without_touching_the_stack() {
    let b = B::new();
    let open = b.rule(
        "OPEN",
        b.lit("["),
        vec![TokenCommand::Mode("STR".to_string())],
    );
    let text = b.rule("TEXT", b.rep(b.re("[a-z]"), 1), vec![]);
    let close = b.rule(
        "CLOSE",
        b.lit("]"),
        vec![TokenCommand::Mode("DEFAULT_MODE".to_string())],
    );
    let name = b.rule("NAME", b.rep(b.re("[a-z]"), 1), vec![]);
    let root = b.seq(vec![
        b.token("OPEN"),
        b.token("TEXT"),
        b.token("CLOSE"),
        b.token("NAME"),
        b.token("EOF"),
    ]);
    let grammar = b.root(
        b.layer(vec![
            ("DEFAULT_MODE", vec![open, name]),
            ("STR", vec![text, close]),
        ]),
        root,
    );
    assert_eq!(
        run(&grammar, "[ab]cd").unwrap(),
        (leaves(&["[", "ab", "]", "cd", ""]), 6)
    );
}

#[test]
fn type_renames_the_emitted_token() {
    let b = B::new();
    let num = b.rule(
        "NUM",
        b.rep(b.re("[0-9]"), 1),
        vec![TokenCommand::Type("NUMBER".to_string())],
    );
    let root = b.seq(vec![b.token("NUMBER"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![num])]), root);
    assert_eq!(run(&grammar, "42").unwrap(), (leaves(&["42", ""]), 2));
    let b2 = B::new();
    let num2 = b2.rule(
        "NUM",
        b2.rep(b2.re("[0-9]"), 1),
        vec![TokenCommand::Type("NUMBER".to_string())],
    );
    let root2 = b2.seq(vec![b2.token("NUM"), b2.token("EOF")]);
    let grammar2 = b2.root(b2.layer(vec![("DEFAULT_MODE", vec![num2])]), root2);
    assert!(
        run(&grammar2, "42").is_err(),
        "the rule name no longer names a token"
    );
}

#[test]
fn eof_is_the_reserved_zero_width_end_of_stream_token() {
    let b = B::new();
    let name = b.rule("NAME", b.rep(b.re("[a-c]"), 1), vec![]);
    let ws = b.rule("WS", b.rep(b.re("[ ]"), 1), vec![TokenCommand::Skip]);
    let root = b.seq(vec![b.token("NAME"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![name, ws])]), root);
    assert_eq!(run(&grammar, "abc ").unwrap(), (leaves(&["abc", ""]), 4));
    assert!(run(&grammar, "abcd").is_err(), "`d` is an error token");
    // The bare EOF on the empty input.
    let b2 = B::new();
    let root2 = b2.token("EOF");
    let grammar2 = b2.root(b2.layer(vec![("DEFAULT_MODE", vec![])]), root2);
    assert_eq!(run(&grammar2, "").unwrap(), (leaves(&[""]), 0));
    // No rule may carry the reserved name.
    let b3 = B::new();
    let eof_rule = b3.rule("EOF", b3.lit("!"), vec![]);
    let root3 = b3.seq(vec![b3.token("EOF")]);
    let grammar3 = b3.root(b3.layer(vec![("DEFAULT_MODE", vec![eof_rule])]), root3);
    let mut arena = AstArena::new();
    let err = PortableParser::new(&grammar3, "!", &mut arena)
        .parse()
        .unwrap_err();
    assert!(matches!(err, ParseError::InvalidGrammar { .. }), "{err:?}");
}

#[test]
fn a_position_no_rule_matches_is_a_one_code_point_error_token() {
    let b = B::new();
    let name = b.rule("NAME", b.rep(b.re("[a-z]"), 1), vec![]);
    let root = b.rep(b.token("NAME"), 1);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![name])]), root);
    let mut arena = AstArena::new();
    let mut parser = PortableParser::new(&grammar, "ab\u{2603}cd", &mut arena);
    assert!(parser.parse().is_err());
    // The failure points at the error token (one code point, 3 bytes).
    assert_eq!(parser.failure_wire().map(|(pos, _)| pos), Some(2));
    assert_eq!(run(&grammar, "ab").unwrap(), (leaves(&["ab"]), 2));
}

#[test]
fn a_token_atom_without_a_layer_is_an_invalid_grammar() {
    let b = B::new();
    let root = b.seq(vec![b.token("NAME")]);
    b.set_root(root);
    let mut arena = AstArena::new();
    let err = PortableParser::new(&b.grammar(), "x", &mut arena)
        .parse()
        .unwrap_err();
    assert!(matches!(err, ParseError::InvalidGrammar { .. }), "{err:?}");
}

#[test]
fn a_token_rule_body_may_not_reference_a_token() {
    let b = B::new();
    let inner = b.token("NAME");
    let bad = b.rule("BAD", inner, vec![]);
    let name = b.rule("NAME", b.rep(b.re("[a-z]"), 1), vec![]);
    let root = b.seq(vec![b.token("BAD"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![bad, name])]), root);
    let mut arena = AstArena::new();
    let err = PortableParser::new(&grammar, "x", &mut arena)
        .parse()
        .unwrap_err();
    assert!(matches!(err, ParseError::InvalidGrammar { .. }), "{err:?}");
}

#[test]
fn an_unknown_mode_is_an_invalid_grammar() {
    let b = B::new();
    let open = b.rule(
        "OPEN",
        b.lit("<"),
        vec![TokenCommand::PushMode("NOWHERE".to_string())],
    );
    let root = b.seq(vec![b.token("OPEN"), b.token("EOF")]);
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![open])]), root);
    let mut arena = AstArena::new();
    let err = PortableParser::new(&grammar, "<", &mut arena)
        .parse()
        .unwrap_err();
    assert!(matches!(err, ParseError::InvalidGrammar { .. }), "{err:?}");
}

#[test]
fn the_compaction_keeps_the_token_rule_bodies() {
    // from_json runs optimize(): the layer's rule bodies are reachable
    // only through the wrapper and must survive the compaction.
    let grammar = number_vs_name(true, "NAME");
    let json = grammar.to_json().unwrap();
    let back = Grammar::from_json(&json).unwrap();
    assert!(accepts(&back, "FOO"));
    assert!(accepts(&back, "BAZE"));
}

#[test]
fn the_bytecode_tier_declines_a_token_layer_grammar() {
    let grammar = number_vs_name(true, "NAME");
    let err = parsanol::portable::bytecode::compile_bytecode(grammar).unwrap_err();
    let text = format!("{err:?}");
    assert!(text.to_lowercase().contains("token"), "{text}");
}

// ---------------------------------------------------------------------------
// Parity pin: grammars without the layer are byte-identical
// ---------------------------------------------------------------------------

fn fixture_texts() -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("fixtures dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.extend(
        std::fs::read_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../corpus/conformance"),
        )
        .expect("corpus dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json")),
    );
    paths.sort();
    for path in paths {
        if let Ok(text) = std::fs::read_to_string(&path) {
            out.push((path, text));
        }
    }
    out
}

#[test]
fn no_existing_fixture_carries_the_token_layer_and_the_wire_round_trips() {
    let fixtures = fixture_texts();
    assert!(fixtures.len() >= 50, "{} fixtures", fixtures.len());
    for (path, text) in &fixtures {
        assert!(
            !text.contains("\"Tokens\"") && !text.contains("\"Token\""),
            "{} carries a token layer",
            path.display()
        );
        let value: serde_json::Value = serde_json::from_str(text).expect("fixture json");
        let Some(entries) = value.get("entries").and_then(|e| e.as_object()) else {
            continue;
        };
        for (name, entry) in entries {
            let Some(grammar_json) = entry.get("grammar") else {
                continue;
            };
            let grammar: Grammar = match serde_json::from_value(grammar_json.clone()) {
                Ok(g) => g,
                Err(e) => panic!("{} entry {name}: {e}", path.display()),
            };
            // The wire of a layer-free grammar carries neither tag, and
            // the grammar is its own round trip (no optimizer here: the
            // fixture is already optimized).
            let out = grammar.to_json().expect("to_json");
            assert!(!out.contains("Token"), "{} entry {name}", path.display());
            let back: Grammar = serde_json::from_str(&out).expect("from_json");
            assert_eq!(back, grammar, "{} entry {name}", path.display());
        }
    }
}

#[test]
fn a_layer_free_grammar_serializes_to_the_pinned_wire() {
    // The byte-identical pin: a grammar without the construct keeps its
    // exact wire — the layer rides only in the two new tags.
    let mut g = Grammar::new();
    let a = g.add_atom(Atom::Str {
        pattern: "a".to_string(),
    });
    let seq = g.add_atom(Atom::Sequence { atoms: vec![a, 3] });
    let b = g.add_atom(Atom::Str {
        pattern: "b".to_string(),
    });
    let rep = g.add_atom(Atom::Repetition {
        atom: b,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    assert_eq!((seq, rep), (1, 3));
    g.root = seq;
    assert_eq!(
        g.to_json().unwrap(),
        "{\"atoms\":[{\"Str\":{\"pattern\":\"a\"}},{\"Sequence\":{\"atoms\":[0,3]}},\
         {\"Str\":{\"pattern\":\"b\"}},{\"Repetition\":{\"atom\":2,\"min\":0,\"max\":null,\
         \"tag\":\"Repetition\"}}],\"root\":1}"
    );
}

// ---------------------------------------------------------------------------
// Captures in token rule bodies (rs#1171)
// ---------------------------------------------------------------------------

/// Parse `input` with `grammar` and return the parsanol-shape tree
/// (the same shaping pipeline `PargArtifact::parse_shape` runs).
fn shape(grammar: &Grammar, input: &str) -> Option<Value> {
    let mut arena = AstArena::for_input(input.len().max(1 << 16));
    let raw = PortableParser::new(grammar, input, &mut arena)
        .parse()
        .ok()?;
    let shaped = to_parslet_compatible(&raw, &mut arena, input);
    Some(ast_to_value(&shaped, &arena, input))
}

fn named(b: &B, name: &str, atom: usize) -> usize {
    b.add(Atom::Named {
        name: name.to_string(),
        atom,
    })
}

/// `root = ( "a" ) as A ( "b" ) as B` without a token layer: the
/// classic capture reference tree.
fn classic_ab() -> Grammar {
    let b = B::new();
    let a = named(&b, "A", b.lit("a"));
    let bb = named(&b, "B", b.lit("b"));
    let root = b.seq(vec![a, bb]);
    b.set_root(root);
    b.grammar()
}

#[test]
fn token_rule_captures_bind_like_classic_captures() {
    let want = shape(&classic_ab(), "ab").expect("classic grammar parses");
    assert_eq!(
        want,
        Value::hash(vec![("A", Value::string("a")), ("B", Value::string("b")),])
    );

    // The same grammar through the token layer: A and B wrap their token
    // rule bodies in `as A` / `as B`.
    let b = B::new();
    let a = named(&b, "A", b.lit("a"));
    let bb = named(&b, "B", b.lit("b"));
    let rule_a = b.rule("A", a, vec![]);
    let rule_b = b.rule("B", bb, vec![]);
    let root = b.seq(vec![b.token("A"), b.token("B")]);
    let token = b.root(b.layer(vec![("DEFAULT_MODE", vec![rule_a, rule_b])]), root);
    assert_eq!(shape(&token, "ab"), Some(want));
}

#[test]
fn a_capture_wrapping_a_token_rules_alternatives_keeps_longest_match() {
    // `( "a" / "ab" ) as A`: the outer capture must not turn the rule's
    // maximal-munch contest into a PEG ordered choice.
    let b = B::new();
    let alt = b.alt(vec![b.lit("a"), b.lit("ab")]);
    let body = named(&b, "A", alt);
    let rule = b.rule("A", body, vec![]);
    let root = b.token("A");
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![rule])]), root);
    assert_eq!(
        shape(&grammar, "ab"),
        Some(Value::hash(vec![("A", Value::string("ab"))]))
    );
    assert_eq!(
        shape(&grammar, "a"),
        Some(Value::hash(vec![("A", Value::string("a"))]))
    );
}

#[test]
fn captures_in_skipped_and_hidden_tokens_do_not_bind() {
    let b = B::new();
    let ws_body = named(&b, "WS", b.rep(b.re("[ ]"), 1));
    let ws = b.rule("WS", ws_body, vec![TokenCommand::Skip]);
    let hidden_body = named(&b, "COMMENT", b.seq(vec![b.lit("/*"), b.lit("*/")]));
    let hidden = b.rule(
        "COMMENT",
        hidden_body,
        vec![TokenCommand::Channel("HIDDEN".to_string())],
    );
    let a = named(&b, "A", b.lit("a"));
    let bb = named(&b, "B", b.lit("b"));
    let rule_a = b.rule("A", a, vec![]);
    let rule_b = b.rule("B", bb, vec![]);
    let root = b.seq(vec![b.token("A"), b.token("B")]);
    let grammar = b.root(
        b.layer(vec![("DEFAULT_MODE", vec![ws, hidden, rule_a, rule_b])]),
        root,
    );
    // Neither the skipped WS nor the hidden COMMENT reaches the parser,
    // so neither capture binds: exactly like skip trivia in the
    // guard-lowered grammar.
    assert_eq!(
        shape(&grammar, "a /**/ b"),
        Some(Value::hash(vec![
            ("A", Value::string("a")),
            ("B", Value::string("b")),
        ]))
    );
}

#[test]
fn nested_token_rule_captures_bind_like_classic_captures() {
    // OUTER = ( INNER "q" ) as WHOLE with INNER = ( "p" ) as PART.
    let b = B::new();
    let inner_body = named(&b, "PART", b.lit("p"));
    let inner_ref = b.add(Atom::Entity { atom: inner_body });
    let outer_seq = b.seq(vec![inner_ref, b.lit("q")]);
    let outer_body = named(&b, "WHOLE", outer_seq);
    let rule_inner = b.rule("INNER", inner_body, vec![]);
    let rule_outer = b.rule("OUTER", outer_body, vec![]);
    let root = b.token("OUTER");
    let grammar = b.root(
        b.layer(vec![("DEFAULT_MODE", vec![rule_inner, rule_outer])]),
        root,
    );

    // The classic reference: `root = ( ( "p" ) as PART "q" ) as WHOLE`.
    let c = B::new();
    let part = named(&c, "PART", c.lit("p"));
    let seq = c.seq(vec![part, c.lit("q")]);
    let whole = named(&c, "WHOLE", seq);
    c.set_root(whole);
    assert_eq!(shape(&grammar, "pq"), shape(&c.grammar(), "pq"));
}

#[test]
fn a_more_chain_binds_the_emitting_rules_capture() {
    // PART -> more (captured), END emits -> END's capture binds on the
    // whole token span.
    let b = B::new();
    let part_body = named(&b, "PART", b.lit("a"));
    let part = b.rule("PART", part_body, vec![TokenCommand::More]);
    let end_body = named(&b, "END", b.lit("c"));
    let end = b.rule("END", end_body, vec![]);
    let root = b.token("END");
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![part, end])]), root);
    assert_eq!(
        shape(&grammar, "aac"),
        Some(Value::hash(vec![("END", Value::string("c"))]))
    );
}

#[test]
fn a_capture_free_token_rule_keeps_the_bare_token_text() {
    // The capture-free layer is unchanged: no value is retained and the
    // Token atom yields the token's text span.
    let b = B::new();
    let rule = b.rule("NAME", b.rep(b.re("[a-z]"), 1), vec![]);
    let root = b.token("NAME");
    let grammar = b.root(b.layer(vec![("DEFAULT_MODE", vec![rule])]), root);
    assert_eq!(shape(&grammar, "abc"), Some(Value::string("abc")));
}
