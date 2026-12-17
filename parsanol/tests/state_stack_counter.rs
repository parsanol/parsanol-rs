//! #994: PARG state stack/queue and counter atoms — the two motivating
//! shapes: the Crystal heredoc queue (push on every opener, FIFO resolve
//! after the newline) and the Tcl brace counter (inc/dec across strings,
//! equality test at the end).

use parsanol::portable::grammar::RepetitionTag;
use parsanol::portable::{AstArena, Atom, Grammar, PortableParser};

fn heredoc_grammar() -> Grammar {
    let mut g = Grammar::new();
    let name = g.add_atom(Atom::Re {
        pattern: "[A-Z]".to_string(),
    });
    let push_name = g.add_atom(Atom::StatePush {
        slot: "q".to_string(),
        value: None,
        expr: Some(name),
    });
    let arrow = g.add_atom(Atom::Str {
        pattern: "<<-".to_string(),
    });
    let opener = g.add_atom(Atom::Sequence {
        atoms: vec![arrow, push_name],
    });
    let prefix = g.add_atom(Atom::Str {
        pattern: "x = ".to_string(),
    });
    let space = g.add_atom(Atom::Str {
        pattern: " ".to_string(),
    });
    let newline = g.add_atom(Atom::Str {
        pattern: "\n".to_string(),
    });
    let header = g.add_atom(Atom::Sequence {
        atoms: vec![prefix, opener, space, opener, newline],
    });
    let text = g.add_atom(Atom::Re {
        pattern: "[a-z ]+".to_string(),
    });
    // One heredoc body: text line, close delimiter matched FIFO by
    // StateShift, newline. Both A and B bodies share the same rule
    // shape, so the grammar is built once and reused.
    let shift = g.add_atom(Atom::StateShift {
        slot: "q".to_string(),
    });
    let body = g.add_atom(Atom::Sequence {
        atoms: vec![text, newline, shift, newline],
    });
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![header, body, body],
    });
    g.root = root;
    g
}

#[test]
fn crystal_heredoc_queue_resolves_fifo() {
    let g = heredoc_grammar();
    let input = "x = <<-A <<-B\nbody a\nA\nbody b\nB\n";
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, input, &mut arena);
    assert!(p.parse().is_ok(), "FIFO resolution accepts both heredocs");

    // A swapped closer order is rejected: the first body must close on
    // the OLDEST pushed name (A), not the newest (B).
    let wrong = "x = <<-A <<-B\nbody a\nB\nbody b\nA\n";
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, wrong, &mut arena);
    assert!(p.parse().is_err(), "LIFO order must not satisfy the queue");

    // The grammar JSON round-trips (serializer <-> deserializer incl.
    // the inline expression inside StatePush and compaction).
    let json = g.to_json().expect("serialize");
    let loaded = Grammar::from_json(&json).expect("load");
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&loaded, input, &mut arena);
    assert!(p.parse().is_ok());
}

fn tcl_brace_grammar() -> Grammar {
    let mut g = Grammar::new();
    let set = g.add_atom(Atom::Str {
        pattern: "set ".to_string(),
    });
    let ident = g.add_atom(Atom::Re {
        pattern: "[a-z]+".to_string(),
    });
    let space = g.add_atom(Atom::Str {
        pattern: " \"".to_string(),
    });
    let quote_end = g.add_atom(Atom::Str {
        pattern: "\"\n".to_string(),
    });
    let open = g.add_atom(Atom::Str {
        pattern: "{".to_string(),
    });
    let inc = g.add_atom(Atom::StateInc {
        slot: "brace".to_string(),
    });
    let open_branch = g.add_atom(Atom::Sequence {
        atoms: vec![open, inc],
    });
    let close = g.add_atom(Atom::Str {
        pattern: "}".to_string(),
    });
    let dec = g.add_atom(Atom::StateDec {
        slot: "brace".to_string(),
    });
    let close_branch = g.add_atom(Atom::Sequence {
        atoms: vec![close, dec],
    });
    let word = g.add_atom(Atom::Re {
        pattern: "[a-z]+".to_string(),
    });
    let char = g.add_atom(Atom::Alternative {
        atoms: vec![open_branch, close_branch, word],
    });
    let body = g.add_atom(Atom::Repetition {
        atom: char,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let line = g.add_atom(Atom::Sequence {
        atoms: vec![set, ident, space, body, quote_end],
    });
    let lines = g.add_atom(Atom::Repetition {
        atom: line,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let zero = g.add_atom(Atom::StateCount {
        slot: "brace".to_string(),
        value: 0,
    });
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![lines, zero],
    });
    g.root = root;
    g
}

#[test]
fn tcl_brace_counter_balances_across_strings() {
    let g = tcl_brace_grammar();
    let balanced = "set a \"abc{\"\nset b \"def}\"\n";
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, balanced, &mut arena);
    assert!(p.parse().is_ok(), "one open and one close balance at 0");

    let unbalanced = "set a \"abc{\"\nset b \"def\"\n";
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, unbalanced, &mut arena);
    assert!(p.parse().is_err(), "count=0 rejects an unmatched open");

    let negative = "set a \"abc}\"\n";
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, negative, &mut arena);
    assert!(p.parse().is_err(), "count=0 rejects negative drift");

    let json = g.to_json().expect("serialize");
    let loaded = Grammar::from_json(&json).expect("load");
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&loaded, balanced, &mut arena);
    assert!(p.parse().is_ok());
}

// Cross-runtime artifact gate: this fixture was compiled by the Ruby PARG
// compiler (Ruby serializer) from the Crystal heredoc grammar, with
// StatePush/StateShift atoms on the wire and the dynamic flag set. The
// Rust artifact loader must verify its checksum, decode the new atoms and
// parse the same input identically.
const RUBY_HEREDOC_ARTIFACT: &str = include_str!("fixtures/pg/state_heredoc.json");

#[test]
fn ruby_compiled_state_stack_artifact_parses_in_rust() {
    let artifact = parsanol::PargArtifact::from_json(RUBY_HEREDOC_ARTIFACT)
        .expect("Ruby-compiled artifact verifies and decodes");
    assert_eq!(artifact.grammar_name(), Some("Heredocs"));
    let input = "x = <<-A <<-B\nbody a\nA\nbody b\nB\n";
    let shape = artifact
        .parse_shape("doc", input)
        .expect("FIFO heredoc queue parses from the Ruby wire");
    assert!(shape.is_object());
    let wrong = "x = <<-A <<-B\nbody a\nB\nbody b\nA\n";
    assert!(artifact.parse_shape("doc", wrong).is_err());
}
