//! #1001 + #1002: StateSwitch arm target ids and the state copy/eq atoms,
//! including the Ruby-compiled cross-runtime artifact fixture.

use parsanol::portable::{AstArena, Atom, Grammar, PortableParser};

fn seq(g: &mut Grammar, atoms: Vec<usize>) -> usize {
    g.add_atom(Atom::Sequence { atoms })
}

fn set(g: &mut Grammar, slot: &str, value: &str) -> usize {
    g.add_atom(Atom::StateSet {
        slot: slot.to_string(),
        value: Some(value.to_string()),
        expr: None,
    })
}

// A capture-bearing rule (`Named`) whose name differs from the rule name
// is never reachable through the Named name index. The switch arm must
// still resolve through the wire's arm_targets id (#1001).
#[test]
fn rust_switch_arm_target_resolves_a_capture_bearing_rule() {
    let mut g = Grammar::new();
    let str_a = g.add_atom(Atom::Str {
        pattern: "a".to_string(),
    });
    let capture = g.add_atom(Atom::Capture {
        name: "tok_a".to_string(),
        atom: str_a,
    });
    let set_mode = set(&mut g, "mode", "x");
    let switch = g.add_atom(Atom::StateSwitch {
        slot: "mode".to_string(),
        arms: [("x".to_string(), "a".to_string())].into_iter().collect(),
        default: None,
        arm_targets: [("a".to_string(), capture)].into_iter().collect(),
        default_target: None,
    });
    let root = seq(&mut g, vec![set_mode, switch]);
    g.root = root;

    // JSON round trip keeps the target ids.
    let json = g.to_json().expect("serialize");
    let loaded = Grammar::from_json(&json).expect("load");
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&loaded, "a", &mut arena);
    assert!(p.parse().is_ok());

    // A mismatching input fails at the target atom (not InvalidGrammar).
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&loaded, "z", &mut arena);
    assert!(p.parse().is_err());
}

// #1002: copy saves and restores a slot; eq is a zero-width predicate.
#[test]
fn rust_copy_and_eq_save_restore_grammar() {
    let mut g = Grammar::new();
    let set_d = set(&mut g, "delim", "d");
    let save = g.add_atom(Atom::StateCopy {
        src: "delim".to_string(),
        dst: "saved".to_string(),
    });
    let set_y = set(&mut g, "delim", "y");
    let restore = g.add_atom(Atom::StateCopy {
        src: "saved".to_string(),
        dst: "delim".to_string(),
    });
    let eq = g.add_atom(Atom::StateEq {
        slot: "delim".to_string(),
        value: "d".to_string(),
    });
    let close = g.add_atom(Atom::StateMatch {
        slot: "delim".to_string(),
    });
    let root = seq(&mut g, vec![set_d, save, set_y, restore, eq, close]);
    g.root = root;

    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, "d", &mut arena);
    assert!(p.parse().is_ok());

    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g, "y", &mut arena);
    assert!(p.parse().is_err(), "restored delim is 'd', not 'y'");

    // Wrong-kind eq fails (a stack slot is not text).
    let mut g2 = Grammar::new();
    let push = g2.add_atom(Atom::StatePush {
        slot: "q".to_string(),
        value: Some("x".to_string()),
        expr: None,
    });
    let eq_stack = g2.add_atom(Atom::StateEq {
        slot: "q".to_string(),
        value: "x".to_string(),
    });
    let root = seq(&mut g2, vec![push, eq_stack]);
    g2.root = root;
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g2, "", &mut arena);
    assert!(p.parse().is_err());

    // Copy of an unset source fails without mutating the destination.
    let mut g3 = Grammar::new();
    let keep = set(&mut g3, "dst", "keep");
    let copy = g3.add_atom(Atom::StateCopy {
        src: "missing".to_string(),
        dst: "dst".to_string(),
    });
    let root = seq(&mut g3, vec![keep, copy]);
    g3.root = root;
    let mut arena = AstArena::new();
    let mut p = PortableParser::new(&g3, "", &mut arena);
    assert!(p.parse().is_err());
}

// Cross-runtime artifact gate: compiled by the Ruby PARG compiler from a
// grammar combining a capture-bearing switch arm (#1001), copy and eq
// (#1002). The Rust artifact loader verifies its checksum, decodes the
// new wire fields and parses the input.
const RUBY_STATE_COPY_EQ_SWITCH: &str = include_str!("fixtures/pg/state_copy_eq_switch.json");

#[test]
fn ruby_compiled_copy_eq_switch_artifact_parses_in_rust() {
    let artifact = parsanol::PargArtifact::from_json(RUBY_STATE_COPY_EQ_SWITCH)
        .expect("Ruby-compiled artifact verifies and decodes");
    assert_eq!(artifact.grammar_name(), Some("StateCopyEq"));
    let shape = artifact
        .parse_shape("main", "a")
        .expect("capture-bearing switch arm + copy/eq parse from the Ruby wire");
    assert!(shape.is_object());
    assert!(artifact.parse_shape("main", "b").is_err());
}
