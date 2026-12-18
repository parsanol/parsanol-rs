//! #644: PARG state-machine DSL — typed state slots with defaults,
//! scoped state blocks (frames), map slots, conditional switches,
//! rollback on backtracking, incremental soundness, and the engine
//! backend/reference parity.

use parsanol::portable::backend::GrammarAnalysis;
use parsanol::portable::bytecode::Parser as BackendParser;
use parsanol::portable::grammar::{StateConditionArm, StateDefaultValue};
use parsanol::portable::incremental::Edit;
use parsanol::portable::{
    AstArena, AstNode, Atom, Backend, Grammar, IncrementalParser, ParseError, PortableParser,
};
use std::collections::BTreeMap;

fn parse(g: &Grammar, input: &str) -> Result<AstNode, ParseError> {
    let mut arena = AstArena::new();
    let mut parser = PortableParser::new(g, input, &mut arena);
    parser.parse()
}

fn parse_ok(g: &Grammar, input: &str) -> bool {
    parse(g, input).is_ok()
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn defaults() -> BTreeMap<String, StateDefaultValue> {
    let mut out = BTreeMap::new();
    out.insert(
        "mode".to_string(),
        StateDefaultValue::Text("go".to_string()),
    );
    out.insert("count".to_string(), StateDefaultValue::Counter(2));
    out.insert(
        "q".to_string(),
        StateDefaultValue::Stack(vec!["a".to_string(), "b".to_string()]),
    );
    out.insert(
        "env".to_string(),
        StateDefaultValue::Map(map(&[("k", "v")])),
    );
    out
}

fn arm(
    op: &str,
    text: Option<&str>,
    int: Option<i64>,
    slot: Option<&str>,
    rule: &str,
    target: usize,
) -> StateConditionArm {
    StateConditionArm {
        op: op.to_string(),
        text: text.map(str::to_string),
        int,
        slot: slot.map(str::to_string),
        rule: rule.to_string(),
        target: Some(target),
    }
}

fn set_literal(g: &mut Grammar, slot: &str, value: &str) -> usize {
    g.add_atom(Atom::StateSet {
        slot: slot.to_string(),
        value: Some(value.to_string()),
        expr: None,
    })
}

fn seq(g: &mut Grammar, atoms: Vec<usize>) -> usize {
    g.add_atom(Atom::Sequence { atoms })
}

fn str_atom(g: &mut Grammar, text: &str) -> usize {
    g.add_atom(Atom::Str {
        pattern: text.to_string(),
    })
}

#[test]
fn state_seed_installs_declared_defaults_per_parse() {
    let mut g = Grammar::new();
    let eq_mode = g.add_atom(Atom::StateEq {
        slot: "mode".to_string(),
        value: "go".to_string(),
    });
    let count = g.add_atom(Atom::StateCount {
        slot: "count".to_string(),
        value: 2,
    });
    let match_mode = g.add_atom(Atom::StateMatch {
        slot: "mode".to_string(),
    });
    let peek_q = g.add_atom(Atom::StatePeek {
        slot: "q".to_string(),
    });
    let pop_q = g.add_atom(Atom::StatePop {
        slot: "q".to_string(),
    });
    let map_eq = g.add_atom(Atom::StateMapEq {
        slot: "env".to_string(),
        key: "k".to_string(),
        value: "v".to_string(),
    });
    let map_match = g.add_atom(Atom::StateMapMatch {
        slot: "env".to_string(),
        key: "k".to_string(),
    });
    let body = seq(
        &mut g,
        vec![eq_mode, count, match_mode, peek_q, pop_q, map_eq, map_match],
    );
    let root = g.add_atom(Atom::StateSeed {
        defaults: defaults(),
        atom: body,
    });
    g.root = root;

    // mode "go", count 2, stack top "b" twice, map key "v".
    assert!(parse_ok(&g, "gobbv"));
    assert!(!parse_ok(&g, "goba"));
    // Defaults are per parse: a second parse starts from the same seed.
    assert!(parse_ok(&g, "gobbv"));

    // Without the seed, the string slot is unset and StateEq fails.
    let mut bare = g.clone();
    bare.root = body;
    assert!(!parse_ok(&bare, "gobbv"));
}

#[test]
fn map_slot_write_match_eq_and_kind_checks() {
    let mut g = Grammar::new();
    let set = g.add_atom(Atom::StateMapSet {
        slot: "m".to_string(),
        key: "k".to_string(),
        value: Some("x".to_string()),
        expr: None,
    });
    let eq = g.add_atom(Atom::StateMapEq {
        slot: "m".to_string(),
        key: "k".to_string(),
        value: "x".to_string(),
    });
    let match_atom = g.add_atom(Atom::StateMapMatch {
        slot: "m".to_string(),
        key: "k".to_string(),
    });
    let root = seq(&mut g, vec![set, eq, match_atom]);
    g.root = root;
    assert!(parse_ok(&g, "x"));

    // The expression form stores the consumed span.
    let mut ge = Grammar::new();
    let expr = str_atom(&mut ge, "abc");
    let set_expr = ge.add_atom(Atom::StateMapSet {
        slot: "m".to_string(),
        key: "k".to_string(),
        value: None,
        expr: Some(expr),
    });
    let match_expr = ge.add_atom(Atom::StateMapMatch {
        slot: "m".to_string(),
        key: "k".to_string(),
    });
    let root = seq(&mut ge, vec![set_expr, match_expr]);
    ge.root = root;
    assert!(parse_ok(&ge, "abcabc"));

    // A non-map slot fails the map ops.
    let mut gw = Grammar::new();
    let text_slot = set_literal(&mut gw, "s", "value");
    let bad_set = gw.add_atom(Atom::StateMapSet {
        slot: "s".to_string(),
        key: "k".to_string(),
        value: Some("y".to_string()),
        expr: None,
    });
    let root = seq(&mut gw, vec![text_slot, bad_set]);
    gw.root = root;
    assert!(!parse_ok(&gw, ""));

    // A missing map key fails match and eq.
    let mut gm = Grammar::new();
    let match_missing = gm.add_atom(Atom::StateMapMatch {
        slot: "m".to_string(),
        key: "absent".to_string(),
    });
    gm.root = match_missing;
    assert!(!parse_ok(&gm, ""));
}

#[test]
fn conditional_switch_orders_arms_and_dispatches_rules() {
    // Counter default 7: ge 5 arm wins over eq 7 (declaration order).
    let mut g = Grammar::new();
    let high = str_atom(&mut g, "H");
    let mid = str_atom(&mut g, "M");
    let low = str_atom(&mut g, "L");
    let sw = g.add_atom(Atom::StateSwitchCond {
        slot: "c".to_string(),
        key: None,
        arms: vec![
            arm("ge", None, Some(5), None, "high", high),
            arm("eq", None, Some(7), None, "mid", mid),
            arm("lt", None, Some(0), None, "low", low),
        ],
        default: None,
        default_target: None,
    });
    let mut d = BTreeMap::new();
    d.insert("c".to_string(), StateDefaultValue::Counter(7));
    let root = g.add_atom(Atom::StateSeed {
        defaults: d,
        atom: sw,
    });
    g.root = root;
    assert!(parse_ok(&g, "H"));
    assert!(!parse_ok(&g, "M"));

    // Default arm when nothing matches; no default fails.
    let mut gd = Grammar::new();
    let mid = str_atom(&mut gd, "M");
    let sw = gd.add_atom(Atom::StateSwitchCond {
        slot: "c".to_string(),
        key: None,
        arms: vec![arm("eq", None, Some(1), None, "mid", mid)],
        default: Some("mid".to_string()),
        default_target: Some(mid),
    });
    gd.root = sw;
    assert!(parse_ok(&gd, "M"));

    let mut gn = Grammar::new();
    let mid = str_atom(&mut gn, "M");
    let sw = gn.add_atom(Atom::StateSwitchCond {
        slot: "c".to_string(),
        key: None,
        arms: vec![arm("eq", None, Some(1), None, "mid", mid)],
        default: None,
        default_target: None,
    });
    gn.root = sw;
    assert!(!parse_ok(&gn, "M"));

    // Absent counter reads as zero (counter semantics).
    let mut gz = Grammar::new();
    let zero_target = str_atom(&mut gz, "Z");
    let sw = gz.add_atom(Atom::StateSwitchCond {
        slot: "c".to_string(),
        key: None,
        arms: vec![arm("eq", None, Some(0), None, "zero", zero_target)],
        default: None,
        default_target: None,
    });
    gz.root = sw;
    assert!(parse_ok(&gz, "Z"));

    // Text equality, inequality, and slot-to-slot comparison.
    let mut gt = Grammar::new();
    let go = str_atom(&mut gt, "G");
    let stop = str_atom(&mut gt, "S");
    let sw = gt.add_atom(Atom::StateSwitchCond {
        slot: "mode".to_string(),
        key: None,
        arms: vec![
            arm("eq", None, None, Some("other"), "go", go),
            arm("ne", Some("stop"), None, None, "stop", stop),
        ],
        default: None,
        default_target: None,
    });
    let mut d = BTreeMap::new();
    d.insert(
        "mode".to_string(),
        StateDefaultValue::Text("go".to_string()),
    );
    d.insert(
        "other".to_string(),
        StateDefaultValue::Text("go".to_string()),
    );
    let root = gt.add_atom(Atom::StateSeed {
        defaults: d,
        atom: sw,
    });
    gt.root = root;
    assert!(parse_ok(&gt, "G"));

    // Counter condition against another counter slot.
    let mut gc = Grammar::new();
    let below = str_atom(&mut gc, "L");
    let sw = gc.add_atom(Atom::StateSwitchCond {
        slot: "c".to_string(),
        key: None,
        arms: vec![arm("lt", None, None, Some("lim"), "below", below)],
        default: None,
        default_target: None,
    });
    let mut d = BTreeMap::new();
    d.insert("c".to_string(), StateDefaultValue::Counter(2));
    d.insert("lim".to_string(), StateDefaultValue::Counter(5));
    let root = gc.add_atom(Atom::StateSeed {
        defaults: d,
        atom: sw,
    });
    gc.root = root;
    assert!(parse_ok(&gc, "L"));

    // Map-keyed switch dispatches on the map entry.
    let mut gm = Grammar::new();
    let a_target = str_atom(&mut gm, "A");
    let b_target = str_atom(&mut gm, "B");
    let sw = gm.add_atom(Atom::StateSwitchCond {
        slot: "env".to_string(),
        key: Some("mode".to_string()),
        arms: vec![
            arm("eq", Some("a"), None, None, "a", a_target),
            arm("eq", Some("b"), None, None, "b", b_target),
        ],
        default: None,
        default_target: None,
    });
    let mut d = BTreeMap::new();
    d.insert(
        "env".to_string(),
        StateDefaultValue::Map(map(&[("mode", "b")])),
    );
    let root = gm.add_atom(Atom::StateSeed {
        defaults: d,
        atom: sw,
    });
    gm.root = root;
    assert!(parse_ok(&gm, "B"));
    assert!(!parse_ok(&gm, "A"));
}

#[test]
fn scoped_state_block_restores_on_exit() {
    // Outer "outer" survives an inner scope that writes "inside".
    let mut g = Grammar::new();
    let set_outer = set_literal(&mut g, "s", "outer");
    let set_inside = set_literal(&mut g, "s", "inside");
    let x = str_atom(&mut g, "x");
    let inner = seq(&mut g, vec![set_inside, x]);
    let scoped = g.add_atom(Atom::Scope { atom: inner });
    let eq_outer = g.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "outer".to_string(),
    });
    let y = str_atom(&mut g, "y");
    let root = seq(&mut g, vec![set_outer, scoped, eq_outer, y]);
    g.root = root;
    assert!(parse_ok(&g, "xy"));
    assert!(!parse_ok(&g, "xz"));

    // Nested scopes each restore their own frame.
    let mut gn = Grammar::new();
    let one = set_literal(&mut gn, "s", "one");
    let two = set_literal(&mut gn, "s", "two");
    let three = set_literal(&mut gn, "s", "three");
    let eq_three = gn.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "three".to_string(),
    });
    let a = str_atom(&mut gn, "a");
    let inner_inner = seq(&mut gn, vec![three, eq_three, a]);
    let scope_inner = gn.add_atom(Atom::Scope { atom: inner_inner });
    let eq_two = gn.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "two".to_string(),
    });
    let b = str_atom(&mut gn, "b");
    let outer_seq = seq(&mut gn, vec![two, scope_inner, eq_two, b]);
    let scope_outer = gn.add_atom(Atom::Scope { atom: outer_seq });
    let eq_one = gn.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "one".to_string(),
    });
    let c = str_atom(&mut gn, "c");
    let root = seq(&mut gn, vec![one, scope_outer, eq_one, c]);
    gn.root = root;
    assert!(parse_ok(&gn, "abc"));

    // A failing scope discards its writes; the next branch sees "outer".
    let mut gf = Grammar::new();
    let set_outer = set_literal(&mut gf, "s", "outer");
    let set_inner = set_literal(&mut gf, "s", "inner");
    let bad = str_atom(&mut gf, "x");
    let failing = seq(&mut gf, vec![set_inner, bad]);
    let scope = gf.add_atom(Atom::Scope { atom: failing });
    let y_fail = str_atom(&mut gf, "y");
    let eq_outer = gf.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "outer".to_string(),
    });
    let fallback = seq(&mut gf, vec![y_fail, eq_outer]);
    let alt = gf.add_atom(Atom::Alternative {
        atoms: vec![scope, fallback],
    });
    let root = seq(&mut gf, vec![set_outer, alt]);
    gf.root = root;
    assert!(parse_ok(&gf, "y"));
}

#[test]
fn backtracking_rolls_state_writes_back() {
    // A failed alternative's writes never reach the next branch.
    let mut g = Grammar::new();
    let set_bad = set_literal(&mut g, "s", "bad");
    let x = str_atom(&mut g, "x");
    let branch1 = seq(&mut g, vec![set_bad, x]);
    let y = str_atom(&mut g, "y");
    let eq_bad = g.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "bad".to_string(),
    });
    let branch2 = seq(&mut g, vec![y, eq_bad]);
    let root = g.add_atom(Atom::Alternative {
        atoms: vec![branch1, branch2],
    });
    g.root = root;
    assert!(!parse_ok(&g, "y"));

    // A successful alternative's writes persist.
    let mut ok = Grammar::new();
    let set_bad = set_literal(&mut ok, "s", "bad");
    let x = str_atom(&mut ok, "x");
    let branch1 = seq(&mut ok, vec![set_bad, x]);
    let y = str_atom(&mut ok, "y");
    let set_ok = set_literal(&mut ok, "s", "ok");
    let branch2 = seq(&mut ok, vec![y, set_ok]);
    let eq_ok = ok.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "ok".to_string(),
    });
    let alt = ok.add_atom(Atom::Alternative {
        atoms: vec![branch1, branch2],
    });
    let root = seq(&mut ok, vec![alt, eq_ok]);
    ok.root = root;
    assert!(parse_ok(&ok, "y"));

    // A failed sequence rolls back earlier element writes.
    let mut gs = Grammar::new();
    let inc1 = gs.add_atom(Atom::StateInc {
        slot: "c".to_string(),
    });
    let inc2 = gs.add_atom(Atom::StateInc {
        slot: "c".to_string(),
    });
    let x = str_atom(&mut gs, "x");
    let failing = seq(&mut gs, vec![inc1, inc2, x]);
    let count0 = gs.add_atom(Atom::StateCount {
        slot: "c".to_string(),
        value: 0,
    });
    let y = str_atom(&mut gs, "y");
    let fallback = seq(&mut gs, vec![count0, y]);
    let root = gs.add_atom(Atom::Alternative {
        atoms: vec![failing, fallback],
    });
    gs.root = root;
    assert!(parse_ok(&gs, "y"));

    // A failed repetition iteration rolls its writes back.
    let mut gr = Grammar::new();
    let inc = gr.add_atom(Atom::StateInc {
        slot: "c".to_string(),
    });
    let a = str_atom(&mut gr, "a");
    let body = seq(&mut gr, vec![inc, a]);
    let rep = gr.add_atom(Atom::Repetition {
        atom: body,
        min: 0,
        max: None,
        tag: parsanol::portable::grammar::RepetitionTag::Repetition,
    });
    let count0 = gr.add_atom(Atom::StateCount {
        slot: "c".to_string(),
        value: 0,
    });
    let b = str_atom(&mut gr, "b");
    let root = seq(&mut gr, vec![rep, count0, b]);
    gr.root = root;
    // The attempted iteration on "b" fails after inc; its write rolls back.
    assert!(parse_ok(&gr, "b"));
    // Two successful iterations leave c = 2, so count = 0 fails.
    assert!(!parse_ok(&gr, "aab"));

    // Lookahead writes never persist.
    let mut gl = Grammar::new();
    let y = str_atom(&mut gl, "y");
    let set_peek = set_literal(&mut gl, "s", "peek");
    let look_body = seq(&mut gl, vec![y, set_peek]);
    let look = gl.add_atom(Atom::Lookahead {
        atom: look_body,
        positive: true,
    });
    let y2 = str_atom(&mut gl, "y");
    let eq_peek = gl.add_atom(Atom::StateEq {
        slot: "s".to_string(),
        value: "peek".to_string(),
    });
    let root = seq(&mut gl, vec![look, y2, eq_peek]);
    gl.root = root;
    assert!(!parse_ok(&gl, "y"));
}

#[test]
fn incremental_state_grammar_matches_full_parse_after_edits() {
    // a* with StateInc per iteration, then count c = 2.
    let mut g = Grammar::new();
    let a = str_atom(&mut g, "a");
    let inc = g.add_atom(Atom::StateInc {
        slot: "c".to_string(),
    });
    let body = seq(&mut g, vec![a, inc]);
    let rep = g.add_atom(Atom::Repetition {
        atom: body,
        min: 0,
        max: None,
        tag: parsanol::portable::grammar::RepetitionTag::Repetition,
    });
    let count = g.add_atom(Atom::StateCount {
        slot: "c".to_string(),
        value: 2,
    });
    let root = seq(&mut g, vec![rep, count]);
    g.root = root;

    let mut inc_parser = IncrementalParser::new(&g);
    let mut arena = AstArena::new();
    assert!(inc_parser.parse("aa", &mut arena).is_ok());

    // Delete one "a": the state count drops to 1, so both the incremental
    // and the full parse must refuse.
    let mut arena = AstArena::new();
    assert!(inc_parser
        .parse_with_edit("a", &mut arena, Edit::delete(1, 1))
        .is_err());
    let mut full_arena = AstArena::new();
    assert!(PortableParser::new(&g, "a", &mut full_arena)
        .parse()
        .is_err());

    // Grow back to "aa": both succeed again.
    let mut arena = AstArena::new();
    let result = inc_parser
        .parse_with_edit("aa", &mut arena, Edit::insert(1, 1))
        .expect("incremental re-parse succeeds");
    let mut full_arena = AstArena::new();
    let full = PortableParser::new(&g, "aa", &mut full_arena)
        .parse()
        .expect("full parse succeeds");
    assert_eq!(format!("{:?}", result.ast), format!("{:?}", full));
}

#[test]
fn backend_selection_routes_state_grammars_to_the_walker_and_reference_agrees() {
    let mut g = Grammar::new();
    let set = set_literal(&mut g, "s", "x");
    let m = g.add_atom(Atom::StateMatch {
        slot: "s".to_string(),
    });
    let root = seq(&mut g, vec![set, m]);
    g.root = root;

    // The automatic backend picks the packrat walker (the VM declines
    // stateful atoms).
    assert_eq!(
        GrammarAnalysis::analyze(&g).recommended_backend(),
        Backend::Packrat
    );
    assert_eq!(Backend::default_for_grammar(&g), Backend::Packrat);
    let mut auto = BackendParser::auto(g.clone());
    assert!(auto.parse("x").is_ok());

    // The bytecode compiler loudly refuses stateful atoms.
    let mut vm = BackendParser::bytecode(g.clone());
    assert!(vm.parse("x").is_err());
    assert!(parsanol::portable::bytecode::compile_bytecode(g.clone()).is_err());

    // Reference mode (no memo/optimizations) agrees with the default walker.
    let mut arena = AstArena::new();
    let default_out = PortableParser::new(&g, "x", &mut arena).parse();
    let mut ref_arena = AstArena::new();
    let ref_out = PortableParser::new_reference(&g, "x", &mut ref_arena).parse();
    assert_eq!(default_out.is_ok(), ref_out.is_ok());
    assert!(ref_out.is_ok());

    // ... and both refuse a mismatching input identically.
    let mut arena = AstArena::new();
    assert!(PortableParser::new(&g, "y", &mut arena).parse().is_err());
    let mut ref_arena = AstArena::new();
    assert!(PortableParser::new_reference(&g, "y", &mut ref_arena)
        .parse()
        .is_err());
}

#[test]
fn ruby_compiled_state_dsl_artifact_parses_in_rust() {
    const ARTIFACT: &str = include_str!("../../corpus/conformance/state_dsl_644.json");
    let artifact = parsanol::PargArtifact::from_json(ARTIFACT)
        .expect("Ruby-compiled state DSL artifact verifies and decodes");
    let shape = artifact
        .parse_shape("main", "AMzzwS")
        .expect("defaults + maps + conditional switch + scope parse from the Ruby wire");
    assert!(shape.is_object());
    assert!(artifact.parse_shape("main", "BMzzwS").is_err());
    assert!(artifact.parse_shape("main", "AMzz1S").is_err());
}

#[test]
fn frontend_parses_state_declarations_and_rejects_malformed_state_programs() {
    use parsanol::parg::frontend::envelope;
    use parsanol::parg::frontend::parser::parse_grammar_with_state;

    let source = r#"
grammar D version "1" edition "v2" {
  entry t: t
  state mode: string = "go"
  state count: counter = 2
  state q: stack = ["a", "b"]
  state env: map = {"k": "v"}
  a = "A"
  t = switch mode { "go" -> a }
}
"#;
    let (parsed, _mode, _glue, states) = parse_grammar_with_state(source).expect("parses");
    assert_eq!(
        states.states.get("mode").map(String::as_str),
        Some("string")
    );
    assert_eq!(states.kinds.get("env").map(String::as_str), Some("map"));
    assert_eq!(
        states.defaults.get("count"),
        Some(&StateDefaultValue::Counter(2))
    );
    assert_eq!(
        states.defaults.get("env"),
        Some(&StateDefaultValue::Map(map(&[("k", "v")])))
    );
    assert_eq!(parsed.document.entries.len(), 1);

    // Duplicate declaration, unknown type, wrong default literal.
    for (bad, needle) in [
        (
            "grammar X version \"1\" {\n entry t: t\n state s: string\n state s: counter\n t = \"a\"\n}",
            "duplicate state declaration",
        ),
        (
            "grammar X version \"1\" {\n entry t: t\n state s: widget\n t = \"a\"\n}",
            "unknown state slot type",
        ),
        (
            "grammar X version \"1\" {\n entry t: t\n state c: counter = \"x\"\n t = \"a\"\n}",
            "counter value must be an integer",
        ),
    ] {
        let err = parse_grammar_with_state(bad).expect_err(needle);
        assert!(
            err.to_string().contains(needle),
            "expected {needle:?} in {err}"
        );
    }

    // Compile-time validation diagnostics.
    for (bad, needle) in [
        (
            "grammar X version \"1\" {\n entry t: t\n t = (set missing = \"x\")\n}",
            "undeclared state slot",
        ),
        (
            "grammar X version \"1\" {\n entry t: t\n state c: counter\n t = (push c = \"x\")\n}",
            "requires a stack slot",
        ),
        (
            "grammar X version \"1\" {\n entry t: t\n state s: string\n a = \"a\"\n t = switch s { \"x\" -> a \"x\" -> a }\n}",
            "unreachable switch arm",
        ),
        (
            "grammar X version \"1\" {\n entry t: t\n state s: string\n a = \"a\"\n t = switch s { < 3 -> a }\n}",
            "integer condition lt 3 on a string slot",
        ),
    ] {
        let err = envelope::compile_source(bad).expect_err(needle);
        assert!(
            err.contains(needle),
            "expected {needle:?} in {err:?}"
        );
    }

    // A valid state grammar compiles with the new envelope members.
    let envelope = envelope::compile_source(source).expect("compiles");
    assert_eq!(envelope["states"]["mode"], serde_json::json!("string"));
    assert_eq!(envelope["state_defaults"]["count"], serde_json::json!(2));
    assert_eq!(envelope["dynamic"], serde_json::json!(true));
    let atoms = envelope["entries"]["t"]["grammar"]["atoms"]
        .as_array()
        .expect("atoms");
    assert!(atoms.iter().any(|a| a.get("StateSeed").is_some()));
}
