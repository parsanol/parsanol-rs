//! Lazy repetition (parsanol-ruby#641): engine parity between the
//! packrat tree walker and the bytecode VM.
//!
//! Semantics: a LazyRepetition matches `min` iterations standalone. As a
//! Sequence element (directly or through an Entity/Named spine) it tries
//! k = min, min+1, ... in order and accepts the first k whose remainder
//! of the sequence succeeds.

use parsanol::portable::arena::AstArena;
use parsanol::portable::ast::AstNode;
use parsanol::portable::bytecode::{compile_bytecode, parse_with_vm};
use parsanol::portable::grammar::{Atom, Grammar, RepetitionTag};
use parsanol::portable::parser::PortableParser;

fn materialize(node: &AstNode, arena: &AstArena, input: &str) -> String {
    match node {
        AstNode::Nil => "nil".to_string(),
        AstNode::Bool(b) => format!("{b}"),
        AstNode::Int(i) => format!("{i}"),
        AstNode::Float(f) => format!("{f}"),
        AstNode::StringRef { pool_index } => {
            format!("{:?}", arena.get_string(*pool_index as usize))
        }
        AstNode::InputRef { offset, length } => {
            let start = *offset as usize;
            let end = start + *length as usize;
            format!("{:?}", &input[start..end])
        }
        AstNode::Array { pool_index, length } => {
            let items = arena.get_array(*pool_index as usize, *length as usize);
            let parts: Vec<String> = items
                .iter()
                .map(|item| materialize(item, arena, input))
                .collect();
            format!("[{}]", parts.join(","))
        }
        AstNode::Hash { pool_index, length } => {
            let items = arena.get_hash_items(*pool_index as usize, *length as usize);
            let parts: Vec<String> = items
                .iter()
                .map(|(key, value)| format!("{:?}:{}", key, materialize(value, arena, input)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        _ => "?".to_string(),
    }
}

/// Run both engines on `input` in prefix mode (parse_with_end_pos /
/// parse_with_vm); return (tree, end_pos) on success or None on failure.
/// Panics if the engines disagree on success/failure, end position, or
/// the materialized tree.
fn both(grammar: &Grammar, input: &str) -> Option<(String, usize)> {
    let mut walker_arena = AstArena::new();
    let walker = PortableParser::new(grammar, input, &mut walker_arena).parse_with_end_pos();
    let program = compile_bytecode(grammar.clone()).expect("VM compiles grammar");
    let mut vm_arena = AstArena::new();
    let vm = parse_with_vm(&program, input, &mut vm_arena);

    match (&walker, &vm) {
        (Ok(w), Ok(v)) => {
            let w_tree = materialize(&w.value, &walker_arena, input);
            let v_tree = materialize(&v.value, &vm_arena, input);
            assert_eq!(
                w_tree, v_tree,
                "tree differs for input {input:?}: walker={w_tree} vm={v_tree}"
            );
            assert_eq!(w.end_pos, v.end_pos, "end_pos differs for input {input:?}");
            Some((w_tree, w.end_pos))
        }
        (Err(_), Err(_)) => None,
        (w, v) => panic!("success/failure mismatch for input {input:?}: walker={w:?} vm={v:?}"),
    }
}

/// The walker's full-consumption parse (`parse()`): the same semantics
/// the native tiers apply by requiring end_pos == input.len().
fn walker_full(grammar: &Grammar, input: &str) -> bool {
    let mut arena = AstArena::new();
    PortableParser::new(grammar, input, &mut arena)
        .parse()
        .is_ok()
}

/// Build `Sequence[LazyRepetition(body, min, max, tag), rest...]`.
fn lazy_seq(body: Atom, min: usize, max: Option<usize>, rest: Vec<Atom>) -> Grammar {
    let mut g = Grammar::new();
    let body_id = g.add_atom(body);
    let lazy = g.add_atom(Atom::LazyRepetition {
        atom: body_id,
        min,
        max,
        tag: RepetitionTag::Repetition,
    });
    let mut ids = vec![lazy];
    for atom in rest {
        ids.push(g.add_atom(atom));
    }
    let root = g.add_atom(Atom::Sequence { atoms: ids });
    g.root = root;
    g
}

fn str_atom(s: &str) -> Atom {
    Atom::Str {
        pattern: s.to_string(),
    }
}

#[test]
fn lazy_zero_or_more_backtracks_to_the_continuation() {
    // `*?x "b"` on "aaab": k=0,1,2 fail; k=3 matches.
    let g = lazy_seq(str_atom("a"), 0, None, vec![str_atom("b")]);
    let (tree, end) = both(&g, "aaab").expect("matches");
    assert_eq!(end, 4);
    assert_eq!(
        tree,
        "[\":sequence\",[\":repetition\",\"a\",\"a\",\"a\"],\"b\"]"
    );
    assert!(both(&g, "aaa").is_none(), "no trailing b");
    let (tree, end) = both(&g, "b").expect("k=0");
    assert_eq!(end, 1);
    assert_eq!(tree, "[\":sequence\",[\":repetition\"],\"b\"]");
    assert!(walker_full(&g, "aaab"));
    assert!(!walker_full(&g, "aaa"));
}

#[test]
fn lazy_whitespace_before_newline() {
    // The `\s*\n` idiom: greedy `\s*` eats the newline and fails; lazy
    // stops at the first expansion that lets the newline match.
    let g = lazy_seq(
        Atom::Re {
            pattern: "\\s".to_string(),
        },
        0,
        None,
        vec![str_atom("\n")],
    );
    let (tree, end) = both(&g, "  \t\n").expect("matches");
    assert_eq!(end, 4);
    assert_eq!(
        tree,
        "[\":sequence\",[\":repetition\",\" \",\" \",\"\\t\"],\"\\n\"]"
    );
    assert!(both(&g, "  x").is_none());
    assert!(walker_full(&g, "  \t\n"));

    // Greedy contrast: the same grammar with a greedy repetition consumes
    // the newline and cannot match the sequence at all.
    let mut greedy = Grammar::new();
    let ws = greedy.add_atom(Atom::Re {
        pattern: "\\s".to_string(),
    });
    let rep = greedy.add_atom(Atom::Repetition {
        atom: ws,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let nl = greedy.add_atom(str_atom("\n"));
    let root = greedy.add_atom(Atom::Sequence {
        atoms: vec![rep, nl],
    });
    greedy.root = root;
    assert!(both(&greedy, "  \t\n").is_none());
    assert!(!walker_full(&greedy, "  \t\n"));
}

#[test]
fn lazy_dot_star_before_newline() {
    // `.*?\n` on "hello\n": zero iterations first, then the newline.
    let g = lazy_seq(
        Atom::Re {
            pattern: "[\\s\\S]".to_string(),
        },
        0,
        None,
        vec![str_atom("\n")],
    );
    let (tree, end) = both(&g, "hello\n").expect("matches");
    assert_eq!(end, 6);
    assert_eq!(
        tree,
        "[\":sequence\",[\":repetition\",\"h\",\"e\",\"l\",\"l\",\"o\"],\"\\n\"]"
    );
    assert!(both(&g, "hello").is_none());
    assert!(walker_full(&g, "hello\n"));
}

#[test]
fn lazy_plus_prefix_retry() {
    // `a+? "ab"` on "aaab": k=1 fails (pos 1 rest is "aab"), k=2 leaves
    // "ab" and succeeds.
    let g = lazy_seq(str_atom("a"), 1, None, vec![str_atom("ab")]);
    let (tree, end) = both(&g, "aaab").expect("matches");
    assert_eq!(end, 4);
    assert_eq!(tree, "[\":sequence\",[\":repetition\",\"a\",\"a\"],\"ab\"]");
    let (tree, end) = both(&g, "aab").expect("k=1");
    assert_eq!(end, 3);
    assert_eq!(tree, "[\":sequence\",[\":repetition\",\"a\"],\"ab\"]");
    assert!(both(&g, "ab").is_none(), "min 1 needs an 'a'");
    assert!(both(&g, "b").is_none());
    assert!(walker_full(&g, "aaab"));
    assert!(!walker_full(&g, "ab"));
}

#[test]
fn lazy_respects_the_max_bound() {
    // `0*2? "b"`: k=0 fails on 'a', k=1 fails on 'a', k=2 matches 'b';
    // a third body match is impossible once the bound is reached.
    let g = lazy_seq(str_atom("a"), 0, Some(2), vec![str_atom("b")]);
    let (tree, end) = both(&g, "b").expect("k=0");
    assert_eq!(end, 1);
    assert_eq!(tree, "[\":sequence\",[\":repetition\"],\"b\"]");
    let (_, end) = both(&g, "aab").expect("k=2");
    assert_eq!(end, 3);
    assert!(both(&g, "aaab").is_none(), "bound 2 cannot reach 'b' at 3");
    assert!(both(&g, "aaaa").is_none());
    assert!(walker_full(&g, "aab"));
    assert!(!walker_full(&g, "aaab"));
}

#[test]
fn lazy_optional_absent_until_needed() {
    // `[? x ] "y"`: "y" matches absent (k=0); "xy" needs the present
    // branch (k=1).
    let mut g = Grammar::new();
    let x = g.add_atom(str_atom("x"));
    let opt = g.add_atom(Atom::LazyRepetition {
        atom: x,
        min: 0,
        max: Some(1),
        tag: RepetitionTag::Maybe,
    });
    let y = g.add_atom(str_atom("y"));
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![opt, y],
    });
    g.root = root;
    let (tree, end) = both(&g, "y").expect("k=0");
    assert_eq!(end, 1);
    assert_eq!(tree, "[\":sequence\",[\":maybe\"],\"y\"]");
    let (tree, end) = both(&g, "xy").expect("k=1");
    assert_eq!(end, 2);
    // A present optional flattens to its value.
    assert_eq!(tree, "[\":sequence\",\"x\",\"y\"]");
    assert!(both(&g, "").is_none());
    assert!(both(&g, "x").is_none());
    assert!(walker_full(&g, "xy"));
}

#[test]
fn lazy_named_wrapper_carries_the_repetition_value() {
    // `Named("run", LazyRep("a")) "b"` — the Named spine expands together
    // with the repetition.
    let mut g = Grammar::new();
    let a = g.add_atom(str_atom("a"));
    let lazy = g.add_atom(Atom::LazyRepetition {
        atom: a,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let named = g.add_atom(Atom::Named {
        name: "run".to_string(),
        atom: lazy,
    });
    let b = g.add_atom(str_atom("b"));
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![named, b],
    });
    g.root = root;
    let (tree, end) = both(&g, "aaab").expect("matches");
    assert_eq!(end, 4);
    assert_eq!(
        tree,
        "[\":sequence\",{\"run\":[\":repetition\",\"a\",\"a\",\"a\"]},\"b\"]"
    );
    assert!(walker_full(&g, "aaab"));
}

#[test]
fn lazy_through_entity_rule_reference() {
    // `line = spaces "\n"` where `spaces = *? " "` compiles to an Entity
    // spine; the lazy expansion crosses the rule reference.
    let mut g = Grammar::new();
    let sp = g.add_atom(str_atom(" "));
    let rep = g.add_atom(Atom::LazyRepetition {
        atom: sp,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let entity = g.add_atom(Atom::Entity { atom: rep });
    let nl = g.add_atom(str_atom("\n"));
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![entity, nl],
    });
    g.root = root;
    let (tree, end) = both(&g, "   \n").expect("matches");
    assert_eq!(end, 4);
    assert_eq!(
        tree,
        "[\":sequence\",[\":repetition\",\" \",\" \",\" \"],\"\\n\"]"
    );
    assert!(walker_full(&g, "   \n"));
}

#[test]
fn lazy_multiple_in_one_sequence_backtracks_lexicographically() {
    // `*? "x"  *? "y"  "z"` on "xyz": every earlier candidate fails its
    // continuation until k1=1, k2=1.
    let mut g = Grammar::new();
    let a = g.add_atom(str_atom("x"));
    let l1 = g.add_atom(Atom::LazyRepetition {
        atom: a,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let b = g.add_atom(str_atom("y"));
    let l2 = g.add_atom(Atom::LazyRepetition {
        atom: b,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let tail = g.add_atom(str_atom("z"));
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![l1, l2, tail],
    });
    g.root = root;
    let (tree, end) = both(&g, "xyz").expect("matches");
    assert_eq!(end, 3);
    assert_eq!(
        tree,
        "[\":sequence\",[\":repetition\",\"x\"],[\":repetition\",\"y\"],\"z\"]"
    );
    // k1=1, k2=0 also succeeds: "x" + zero "y" + "z".
    let (_, end) = both(&g, "xz").expect("k1=1 k2=0");
    assert_eq!(end, 2);
    assert!(both(&g, "wz").is_none());
    assert!(both(&g, "xy").is_none());
    assert!(walker_full(&g, "xyz"));
}

#[test]
fn standalone_lazy_repetition_matches_minimally() {
    // Outside a Sequence the lazy repetition matches exactly `min`.
    let mut g = Grammar::new();
    let a = g.add_atom(str_atom("a"));
    let root = g.add_atom(Atom::LazyRepetition {
        atom: a,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    g.root = root;
    let (_, end) = both(&g, "aaa").expect("prefix match");
    assert_eq!(end, 0, "min 0 is the minimal match");

    let mut g2 = Grammar::new();
    let a2 = g2.add_atom(str_atom("a"));
    let root2 = g2.add_atom(Atom::LazyRepetition {
        atom: a2,
        min: 1,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    g2.root = root2;
    let (_, end) = both(&g2, "aa").expect("prefix match");
    assert_eq!(end, 1, "min 1 stops at one iteration, not greedy two");
    assert!(both(&g2, "b").is_none());
}

#[test]
fn lazy_stops_at_zero_width_body() {
    // A zero-width body iteration is counted once then stops expanding.
    let mut g = Grammar::new();
    let empty = g.add_atom(Atom::Sequence { atoms: vec![] });
    let lazy = g.add_atom(Atom::LazyRepetition {
        atom: empty,
        min: 0,
        max: None,
        tag: RepetitionTag::Repetition,
    });
    let b = g.add_atom(str_atom("b"));
    let root = g.add_atom(Atom::Sequence {
        atoms: vec![lazy, b],
    });
    g.root = root;
    // k=0 succeeds immediately.
    let (_, end) = both(&g, "b").expect("matches");
    assert_eq!(end, 1);
    // k=0 remainder fails on "c"; expansion tries k=1 (zero-width) once and
    // stops; remainder still fails -> whole parse fails without hanging.
    assert!(both(&g, "c").is_none());
}
