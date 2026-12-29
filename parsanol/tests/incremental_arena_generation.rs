//! #1037 regression: an arena rollback must advance the arena generation
//! monotonically. The old `rollback` set `generation = cp.generation + 1`,
//! so a nested rollback followed by an outer rollback returned the counter
//! to a value that stale cache entries (stored after the inner rollback,
//! whose pool slots the outer rollback truncated) still carried — they then
//! hit and produced trees that pointed at recycled pool slots (cycles /
//! runaway-depth trees in the incremental snapshot tier's first parse,
//! where `rollback_on_failure` was on until the session parsers
//! explicitly keep it off — see
//! `incremental_first_parse_does_not_roll_back_the_arena`).

use parsanol::portable::incremental::IncrementalParser;
use parsanol::portable::parser::{PortableParser, StackDispatch};
use parsanol::portable::{AstArena, AstNode, Atom, Grammar};

fn grammar() -> Grammar {
    // root = alt1 / alt2
    // alt1 = inner_choice "z"     (fails at the trailing z; input abc)
    // alt2 = inner_choice "c"
    // inner_choice = "x" / ("a" "b")
    //
    // alt1 runs first: inner_choice tries "x" (fails -> inner rollback),
    // then "a" "b" matches and caches its array at the rolled-forward
    // generation; alt1 then fails at "z" and the enclosing alternative
    // rolls the arena back to before alt1. alt2 re-parses inner_choice at
    // the same position.
    let mut g = Grammar::new();
    let x = g.add_atom(Atom::Str {
        pattern: "x".into(),
    });
    let a = g.add_atom(Atom::Str {
        pattern: "a".into(),
    });
    let b = g.add_atom(Atom::Str {
        pattern: "b".into(),
    });
    let inner_ok = g.add_atom(Atom::Sequence { atoms: vec![a, b] });
    let inner_choice = g.add_atom(Atom::Alternative {
        atoms: vec![x, inner_ok],
    });
    let z = g.add_atom(Atom::Str {
        pattern: "z".into(),
    });
    let c = g.add_atom(Atom::Str {
        pattern: "c".into(),
    });
    let alt1 = g.add_atom(Atom::Sequence {
        atoms: vec![inner_choice, z],
    });
    let alt2 = g.add_atom(Atom::Sequence {
        atoms: vec![inner_choice, c],
    });
    let root = g.add_atom(Atom::Alternative {
        atoms: vec![alt1, alt2],
    });
    g.root = root;
    g
}

/// Walk the tree with a kind-aware ancestor set; true when a container is
/// revisited on its own ancestor chain (a cycle), or the walk exceeds a
/// node cap (runaway).
fn cyclic_or_runaway(root: &AstNode, arena: &AstArena) -> bool {
    type Key = (u8, u32, u32);
    enum Ev {
        Enter(AstNode),
        Exit(Key),
    }
    let mut work = vec![Ev::Enter(root.clone())];
    let mut ancestors = std::collections::HashSet::<Key>::new();
    let mut nodes = 0usize;
    while let Some(ev) = work.pop() {
        match ev {
            Ev::Exit(k) => {
                ancestors.remove(&k);
            }
            Ev::Enter(n) => {
                nodes += 1;
                if nodes > 100_000 {
                    return true;
                }
                match n {
                    AstNode::Array { pool_index, length } if length > 0 => {
                        let k = (1u8, pool_index, length);
                        if ancestors.contains(&k) {
                            return true;
                        }
                        ancestors.insert(k);
                        work.push(Ev::Exit(k));
                        for c in arena
                            .get_array(pool_index as usize, length as usize)
                            .into_iter()
                            .rev()
                        {
                            work.push(Ev::Enter(c));
                        }
                    }
                    AstNode::Hash { pool_index, length } if length > 0 => {
                        let k = (2u8, pool_index, length);
                        if ancestors.contains(&k) {
                            return true;
                        }
                        ancestors.insert(k);
                        work.push(Ev::Exit(k));
                        for (_, v) in arena
                            .get_hash_items(pool_index as usize, length as usize)
                            .into_iter()
                            .rev()
                        {
                            work.push(Ev::Enter(v));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

fn digest(root: &AstNode, arena: &AstArena) -> Vec<String> {
    enum Work {
        Node(AstNode),
        Text(String),
    }
    let mut out = Vec::new();
    let mut work = vec![Work::Node(root.clone())];
    while let Some(w) = work.pop() {
        match w {
            Work::Text(t) => out.push(t),
            Work::Node(n) => match n {
                AstNode::InputRef { offset, length } => out.push(format!("i@{offset}+{length}")),
                AstNode::Nil => out.push("nil".into()),
                AstNode::StringRef { pool_index } => {
                    out.push(format!("s:{}", arena.get_string(pool_index as usize)))
                }
                AstNode::Array { pool_index, length } => {
                    out.push(format!("a:{length}"));
                    work.push(Work::Text("]".into()));
                    for c in arena
                        .get_array(pool_index as usize, length as usize)
                        .into_iter()
                        .rev()
                    {
                        work.push(Work::Node(c));
                    }
                }
                AstNode::Hash { pool_index, length } => {
                    out.push(format!("h:{length}"));
                    work.push(Work::Text("}".into()));
                    for (k, v) in arena
                        .get_hash_items(pool_index as usize, length as usize)
                        .into_iter()
                        .rev()
                    {
                        work.push(Work::Node(v));
                        work.push(Work::Text(format!("k:{k}")));
                    }
                }
                other => out.push(format!("o:{other:?}")),
            },
        }
    }
    out
}

#[test]
fn nested_rollback_generation_stays_monotonic() {
    let mut a = AstArena::new();
    let cp_outer = a.checkpoint();
    let cp_inner = a.checkpoint();
    a.rollback(cp_inner);
    let after_inner = a.generation();
    // An outer rollback to a checkpoint taken before the inner rollback must
    // still move the generation forward, never back to a value handed out
    // after the inner rollback.
    a.rollback(cp_outer);
    assert!(
        a.generation() != after_inner,
        "generation must advance monotonically across nested rollbacks (got {} == {})",
        a.generation(),
        after_inner
    );
}

#[test]
fn incremental_first_parse_after_nested_rollback_matches_fresh_parse() {
    let g = grammar();
    let input = "abc";

    let mut fresh_arena = AstArena::for_input(input.len());
    let mut fresh = PortableParser::new(&g, input, &mut fresh_arena);
    fresh.set_stack_dispatch(StackDispatch::Worker);
    let fresh_tree = fresh.parse().expect("fresh parse");

    let mut inc_arena = AstArena::for_input(input.len());
    let mut inc = IncrementalParser::owned(g.clone());
    let inc_tree = inc.parse(input, &mut inc_arena).expect("incremental parse");

    assert!(
        !cyclic_or_runaway(&inc_tree, &inc_arena),
        "incremental tree must not contain cycles/runaway structure"
    );
    assert_eq!(
        digest(&inc_tree, &inc_arena),
        digest(&fresh_tree, &fresh_arena),
        "incremental first-parse tree must equal the fresh parse"
    );
}

/// The session's first parse must not walk with the parse_fresh failure
/// rollback on. The rollback advances the arena generation, which
/// invalidates every memo entry pointing into the rolled-back pool
/// range: with a fresh (empty) session cache the `cache.is_empty()`
/// heuristic switched it on, so the EXPRESS grammar's backtracking
/// re-derived its own memo (20-48 s for the 398 KB schema against
/// 0.7-0.8 s for the plain walker — expressir-rs#254).
#[test]
fn incremental_first_parse_does_not_roll_back_the_arena() {
    let g = grammar();
    let input = "abc";

    let mut inc_arena = AstArena::for_input(input.len());
    let mut inc = IncrementalParser::owned(g);
    let _ = inc.parse(input, &mut inc_arena).expect("incremental parse");

    assert_eq!(
        inc_arena.generation(),
        0,
        "the session's first parse must not roll back the arena (rollback_on_failure \
         off): every rollback advances the generation and invalidates the memo entries \
         of the failed branches"
    );
}
