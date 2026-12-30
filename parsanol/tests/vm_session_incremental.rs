//! The edit-aware bytecode-VM session (parsanol-rs#1155): an edit
//! re-parses only the region it touched, and the tree it returns is the
//! tree a full parse of the edited text produces.
//!
//! Every edit is checked against a fresh full VM parse of the same text
//! (canonical tree materialization: values, shapes and input spans), and
//! the session's reuse counters are asserted so a regression that
//! silently falls back to a full parse fails the test.

use parsanol::portable::arena::AstArena;
use parsanol::portable::ast::{AstNode, ParseError};
use parsanol::portable::parser_dsl::{
    choice, dynamic, dynamic_with_id, re, ref_, seq, str, GrammarBuilder, ParsletExt as _,
};
use parsanol::portable::{compile_bytecode, to_parslet_compatible, Edit, Grammar, Program};
use parsanol::VmSession;
use std::fmt::Write as _;

fn kv_grammar() -> Grammar {
    // Single-class regex atoms plus explicit repetition: the VM's exact
    // read-extent class (a general regex's lookahead is not reported).
    // Named rule atoms are the VM's Call boundaries (memo entries): the
    // per-item derivatives reuse across edits. The recursive `val` rule
    // keeps the compiler's regular-language DFA lowering off the item
    // loop, so every item is a Call the memo can serve.
    let item = seq([
        dynamic(re("[a-z]").repeat(1, None)),
        dynamic(str("=")),
        dynamic(ref_("val")),
        dynamic(str(";")),
    ])
    .label("item");
    let val = choice([
        dynamic(seq([
            dynamic(str("(")),
            dynamic(ref_("val")),
            dynamic(str(")")),
        ])),
        // The lookahead keeps the rule off the regular DFA and LR lanes,
        // so the item loop stays a Call/Return memo boundary.
        dynamic(seq([
            dynamic(re("[0-9]").lookahead()),
            dynamic(re("[0-9]").repeat(1, None)),
        ])),
    ]);
    let document = ref_("item").repeat(1, None);
    GrammarBuilder::new()
        .rule("document", document)
        .rule("item", item)
        .rule("val", val)
        .build()
}

fn kv_input(items: usize) -> String {
    let mut s = String::new();
    for i in 0..items {
        let key: String = std::iter::repeat_n(char::from(b'a' + (i % 26) as u8), 3).collect();
        let _ = write!(s, "{key}={i};");
    }
    s
}

/// Canonical tree text over resolved (shift-aware) arena reads.
fn materialize(node: &AstNode, arena: &AstArena, input: &str) -> String {
    let mut out = String::new();
    materialize_into(node, arena, input, &mut out);
    out
}

fn materialize_into(node: &AstNode, arena: &AstArena, input: &str, out: &mut String) {
    match node {
        AstNode::Nil => out.push_str("nil;"),
        AstNode::Bool(b) => {
            let _ = write!(out, "b:{b};");
        }
        AstNode::Int(i) => {
            let _ = write!(out, "i:{i};");
        }
        AstNode::Float(f) => {
            let _ = write!(out, "f:{f};");
        }
        AstNode::StringRef { pool_index } => {
            let _ = write!(out, "s:{:?};", arena.get_string(*pool_index as usize));
        }
        AstNode::InputRef { offset, length } => {
            let end = *offset as usize + *length as usize;
            let _ = write!(out, "in:{:?};", &input[*offset as usize..end]);
        }
        AstNode::Array { pool_index, length } => {
            let _ = write!(out, "[{}(", length);
            for child in arena.get_array(*pool_index as usize, *length as usize) {
                materialize_into(&child, arena, input, out);
            }
            out.push_str(")];");
        }
        AstNode::Hash { pool_index, length } => {
            out.push('{');
            for (k, v) in arena.get_hash_items(*pool_index as usize, *length as usize) {
                let _ = write!(out, "{k:?}->");
                materialize_into(&v, arena, input, out);
            }
            out.push_str("};");
        }
        other => {
            let _ = write!(out, "other:{other:?};");
        }
    }
}

/// A fresh full VM parse of `input` (the parity reference), normalized
/// through the same `to_parslet_compatible` the consumers use.
fn reference(program: &Program, input: &str) -> String {
    let mut arena = AstArena::for_input(input.len());
    arena.set_input(input.to_string());
    let result = parsanol::portable::parse_with_vm(program, input, &mut arena)
        .unwrap_or_else(|e| panic!("reference parse: {e:?}"));
    assert_eq!(result.end_pos, input.len(), "reference short match");
    let root = to_parslet_compatible(&result.value, &mut arena, input);
    materialize(&root, &arena, input)
}

fn session_tree(session: &mut VmSession, input: &str) -> String {
    let result = session
        .parse(input)
        .unwrap_or_else(|e| panic!("session parse: {e:?}"));
    assert_eq!(result.end_pos, input.len(), "session short match");
    let root = to_parslet_compatible(&result.value, session.arena_mut(), input);
    materialize(&root, session.arena(), input)
}

fn session_edit_tree(session: &mut VmSession, input: &str, edit: Edit) -> String {
    let result = session
        .parse_with_edit(input, edit)
        .unwrap_or_else(|e| panic!("session edit parse: {e:?}"));
    assert_eq!(result.end_pos, input.len(), "session edit short match");
    let root = to_parslet_compatible(&result.value, session.arena_mut(), input);
    materialize(&root, session.arena(), input)
}

/// The session's incrementally normalized tree text (parsanol-rs#1169).
fn session_normalized_tree(session: &mut VmSession, input: &str) -> String {
    let root = session
        .normalize(input)
        .expect("session normalize: no tree");
    materialize(&root, session.arena(), input)
}

/// Apply `edit` to `text`, returning the edited text (the caller's edit
/// contract: replace `[offset, offset + old_length)` with `new_length`
/// bytes from `replacement`).
fn apply(text: &str, offset: usize, old_length: usize, replacement: &str) -> String {
    let mut next = String::with_capacity(text.len() + replacement.len());
    next.push_str(&text[..offset]);
    next.push_str(replacement);
    next.push_str(&text[offset + old_length..]);
    next
}

fn assert_parity(session: &mut VmSession, program: &Program, input: &str, label: &str) {
    let got = session_tree(session, input);
    let want = reference(program, input);
    assert_eq!(got, want, "tree mismatch at {label}");
}

#[test]
fn session_edit_reuses_untouched_regions_and_matches_full_parse() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let source = kv_input(400);
    let mut session = VmSession::new(program.clone());
    assert_parity(&mut session, &program, &source, "initial");
    let cold_misses = session.last_stats().misses;
    assert!(cold_misses > 0, "a cold parse has misses");

    // 1. Replace a value digit in the middle of the document.
    let mid = source.len() / 2;
    let pos = source[mid..]
        .find("=1")
        .map(|i| mid + i + 1)
        .unwrap_or_else(|| {
            // Find any digit after the midpoint.
            let mut p = mid;
            while !source.as_bytes()[p].is_ascii_digit() {
                p += 1;
            }
            p
        });
    let old_digit = &source[pos..pos + 1];
    let new_digit = if old_digit == "1" { "7" } else { "1" };
    let edited = apply(&source, pos, 1, new_digit);
    let got = session_edit_tree(&mut session, &edited, Edit::replace(pos, 1, 1));
    let want = reference(&program, &edited);
    assert_eq!(got, want, "middle replace");
    let stats = session.last_stats();
    assert!(!stats.cold, "middle edit must reuse, not cold-parse");
    assert!(stats.kept_prefix > 0, "prefix entries kept: {stats:?}");
    assert!(
        stats.shifted_suffix > 0,
        "suffix entries shifted: {stats:?}"
    );
    assert!(
        stats.misses < cold_misses / 4,
        "edit re-executed {} rule calls vs {} cold ({stats:?})",
        stats.misses,
        cold_misses
    );

    // 2. Insert a new item at an item boundary before the midpoint.
    let boundary = source[..mid].rfind(';').expect("a boundary") + 1;
    let inserted = apply(&source, boundary, 0, "xyz=42;");
    let got = session_edit_tree(&mut session, &inserted, Edit::insert(boundary, 7));
    let want = reference(&program, &inserted);
    assert_eq!(got, want, "insert item");
    assert!(!session.last_stats().cold, "insert must reuse");

    // 3. Delete an item in the middle.
    let del_start = inserted[mid..].find("abc=").map(|i| mid + i).unwrap_or(0);
    let del_end = del_start + inserted[del_start..].find(';').expect("item end") + 1;
    let deleted = apply(&inserted, del_start, del_end - del_start, "");
    let got = session_edit_tree(
        &mut session,
        &deleted,
        Edit::delete(del_start, del_end - del_start),
    );
    let want = reference(&program, &deleted);
    assert_eq!(got, want, "delete item");

    // 4. Append and prepend items (edits at the document's ends).
    let appended = apply(&deleted, deleted.len(), 0, "zzz=9;");
    let got = session_edit_tree(&mut session, &appended, Edit::insert(deleted.len(), 6));
    assert_eq!(got, reference(&program, &appended), "append item");
    let prepended = apply(&appended, 0, 0, "qqq=8;");
    let got = session_edit_tree(&mut session, &prepended, Edit::insert(0, 6));
    assert_eq!(got, reference(&program, &prepended), "prepend item");
}

#[test]
fn repeated_edits_to_the_same_region_match_full_parse() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let mut text = kv_input(200);
    let mut session = VmSession::new(program.clone());
    assert_parity(&mut session, &program, &text, "initial");

    // 120 edits inside the same item's value: digits replaced in place.
    let mut digit_pos = text.find("=99;").map(|i| i + 1).unwrap_or(1);
    for step in 0..120 {
        let digit = char::from(b'0' + (step % 10) as u8);
        let mut old_pos = digit_pos;
        while !text.as_bytes()[old_pos].is_ascii_digit() {
            old_pos += 1;
        }
        digit_pos = old_pos;
        let edited = apply(&text, digit_pos, 1, &digit.to_string());
        let got = session_edit_tree(&mut session, &edited, Edit::replace(digit_pos, 1, 1));
        let want = reference(&program, &edited);
        assert_eq!(got, want, "repeated edit step {step}");
        assert!(!session.last_stats().cold, "step {step} must reuse");
        text = edited;
    }

    let stats = session.last_stats();
    assert!(stats.hits > 0, "repeated edits hit the memo: {stats:?}");
}

#[test]
fn arena_compaction_keeps_repeated_edits_correct_and_bounded() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let mut text = kv_input(100);
    let mut session = VmSession::new(program.clone());
    assert_parity(&mut session, &program, &text, "initial");

    // Grow/shrink edits in the same region for long enough to trip the
    // arena compaction budget more than once.
    let anchor = text.find("=50;").expect("anchor");
    let val_start = anchor + 1;
    for step in 0..600 {
        let val_end = val_start + text[val_start..].find(';').expect("value end");
        let old_len = val_end - val_start;
        // Alternate a long and a short all-digit value in the same item.
        let next_val = "7".repeat(if step % 2 == 0 {
            (step / 2 + 1) * 200
        } else {
            (step / 2 + 1) * 100
        });
        let edited = apply(&text, val_start, old_len, &next_val);
        let got = session_edit_tree(
            &mut session,
            &edited,
            Edit::replace(val_start, old_len, next_val.len()),
        );
        if step % 50 == 0 {
            assert_eq!(got, reference(&program, &edited), "compaction step {step}");
        }
        text = edited;
    }
    assert!(
        session.compactions() >= 1,
        "long edit sequence must have compacted"
    );
    let (arrays, hashes) = session.arena().pool_lens();
    assert!(
        arrays + hashes < 4_000_000,
        "arena pools stayed bounded: {arrays} arrays + {hashes} hashes"
    );
    assert_eq!(
        session_tree(&mut session, &text),
        reference(&program, &text),
        "final"
    );
}

#[test]
fn failed_edit_then_recovery_matches_full_parse() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let source = kv_input(50);
    let mut session = VmSession::new(program.clone());
    assert_parity(&mut session, &program, &source, "initial");

    // Break the text: drop the final semicolon (a syntax error).
    let broken = apply(&source, source.len() - 1, 1, "");
    let result = session.parse_with_edit(&broken, Edit::delete(source.len() - 1, 1));
    assert!(result.is_err(), "the broken text must fail to parse");
    assert!(!session.has_tree());
    if let Err(ParseError::Failed { .. }) = result {
        // expected
    } else if result.is_ok() {
        panic!("broken parse succeeded");
    }

    // Repairing edit: no tree, so it cold-parses and recovers.
    let repaired = apply(&broken, broken.len(), 0, ";");
    let got = session_edit_tree(&mut session, &repaired, Edit::insert(broken.len(), 1));
    assert_eq!(got, reference(&program, &repaired), "recovery");
    assert!(session.has_tree());
}

#[test]
fn reusable_class_reports_through_is_reusable() {
    let program = compile_bytecode(kv_grammar()).expect("compile");
    assert!(VmSession::new(program).is_reusable());

    // A Dynamic atom compiles to InvokeDynamic (a host callback): the
    // session still parses it cold, but cross-edit reuse is unsound, so
    // the program is outside the reusable class.
    let dynamic_grammar = GrammarBuilder::new()
        .rule("doc", dynamic_with_id(7))
        .build();
    let program = compile_bytecode(dynamic_grammar).expect("compile");
    assert!(!VmSession::new(program).is_reusable());
}

#[test]
fn incremental_normalize_reuses_unchanged_subtrees_and_matches_fresh_parse() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let source = kv_input(400);
    let mut session = VmSession::new(program.clone());
    session.parse(&source).expect("session parse");

    // Cold normalize: every raw container is a miss; the tree matches a
    // fresh full parse's.
    let cold = session_normalized_tree(&mut session, &source);
    assert_eq!(cold, reference(&program, &source), "initial normalize");
    let cold_stats = session.normalize_stats();
    assert!(cold_stats.misses > 0, "cold normalize misses: {cold_stats:?}");
    assert_eq!(cold_stats.hits, 0, "cold normalize hits: {cold_stats:?}");
    assert!(
        cold_stats.entries > 0 && cold_stats.entries <= cold_stats.misses as usize,
        "cold normalize cache entries vs misses: {cold_stats:?}"
    );

    // Normalizing again with no edit answers the root from the cache.
    let again = session_normalized_tree(&mut session, &source);
    assert_eq!(again, cold, "second normalize");
    let again_stats = session.normalize_stats();
    assert_eq!(again_stats.misses, 0, "repeat normalize: {again_stats:?}");
    assert!(again_stats.hits > 0, "repeat normalize: {again_stats:?}");

    // Middle edit: only the changed region and its path to the root
    // re-normalize; every untouched raw container is a cache hit.
    let mid = source.len() / 2;
    let pos = source[mid..]
        .find('=')
        .map(|i| mid + i + 1)
        .expect("a value after the midpoint");
    let old_digit = &source[pos..pos + 1];
    let new_digit = if old_digit == "1" { "7" } else { "1" };
    let edited = apply(&source, pos, 1, new_digit);
    session
        .parse_with_edit(&edited, Edit::replace(pos, 1, 1))
        .expect("edit parse");
    let got = session_normalized_tree(&mut session, &edited);
    assert_eq!(got, reference(&program, &edited), "middle edit normalize");
    let stats = session.normalize_stats();
    assert!(stats.hits > 0, "middle edit must reuse: {stats:?}");
    assert!(
        stats.misses < cold_stats.misses / 4,
        "middle edit re-normalized {} raw containers vs {} cold ({stats:?})",
        stats.misses,
        cold_stats.misses
    );

    // Insert / delete / append / prepend edit sequence: parity holds at
    // every step and the cache keeps serving the untouched regions.
    let boundary = edited[..mid].rfind(';').expect("a boundary") + 1;
    let inserted = apply(&edited, boundary, 0, "xyz=42;");
    session
        .parse_with_edit(&inserted, Edit::insert(boundary, 7))
        .expect("insert parse");
    assert_eq!(
        session_normalized_tree(&mut session, &inserted),
        reference(&program, &inserted),
        "insert normalize"
    );
    assert!(
        session.normalize_stats().hits > 0,
        "insert reuse: {:?}",
        session.normalize_stats()
    );

    let del_start = inserted[mid..].find("abc=").map(|i| mid + i).unwrap_or(0);
    let del_end = del_start + inserted[del_start..].find(';').expect("item end") + 1;
    let deleted = apply(&inserted, del_start, del_end - del_start, "");
    session
        .parse_with_edit(&deleted, Edit::delete(del_start, del_end - del_start))
        .expect("delete parse");
    assert_eq!(
        session_normalized_tree(&mut session, &deleted),
        reference(&program, &deleted),
        "delete normalize"
    );

    let appended = apply(&deleted, deleted.len(), 0, "zzz=9;");
    session
        .parse_with_edit(&appended, Edit::insert(deleted.len(), 6))
        .expect("append parse");
    assert_eq!(
        session_normalized_tree(&mut session, &appended),
        reference(&program, &appended),
        "append normalize"
    );

    let prepended = apply(&appended, 0, 0, "qqq=8;");
    session
        .parse_with_edit(&prepended, Edit::insert(0, 6))
        .expect("prepend parse");
    assert_eq!(
        session_normalized_tree(&mut session, &prepended),
        reference(&program, &prepended),
        "prepend normalize"
    );
    assert!(
        session.normalize_stats().hits > 0,
        "prepend reuse: {:?}",
        session.normalize_stats()
    );
}

#[test]
fn incremental_normalize_survives_compaction_remap() {
    let grammar = kv_grammar();
    let program = compile_bytecode(grammar.clone()).expect("compile");
    let mut text = kv_input(100);
    let mut session = VmSession::new(program.clone());
    session.parse(&text).expect("session parse");
    assert_eq!(
        session_normalized_tree(&mut session, &text),
        reference(&program, &text),
        "initial normalize"
    );

    // Grow/shrink edits in one region until the arena compacts several
    // times; the normalize cache must follow the pool remap.
    let anchor = text.find("=50;").expect("anchor");
    let val_start = anchor + 1;
    let mut hit_after_compaction = false;
    for step in 0..600 {
        let val_end = val_start + text[val_start..].find(';').expect("value end");
        let old_len = val_end - val_start;
        let next_val = "7".repeat(if step % 2 == 0 {
            (step / 2 + 1) * 200
        } else {
            (step / 2 + 1) * 100
        });
        let edited = apply(&text, val_start, old_len, &next_val);
        let before_compactions = session.compactions();
        session
            .parse_with_edit(
                &edited,
                Edit::replace(val_start, old_len, next_val.len()),
            )
            .expect("edit parse");
        let got = session_normalized_tree(&mut session, &edited);
        let stats = session.normalize_stats();
        if session.compactions() > before_compactions {
            hit_after_compaction |= stats.hits > 0;
        }
        if step % 50 == 0 {
            assert_eq!(got, reference(&program, &edited), "compaction step {step}");
        }
        text = edited;
    }
    assert!(
        session.compactions() >= 1,
        "long edit sequence must have compacted"
    );
    assert!(
        hit_after_compaction,
        "the normalize cache must remap across compaction, not miss everything"
    );
    let (arrays, hashes) = session.arena().pool_lens();
    assert!(
        arrays + hashes < 4_000_000,
        "arena pools stayed bounded: {arrays} arrays + {hashes} hashes"
    );
    assert_eq!(
        session_normalized_tree(&mut session, &text),
        reference(&program, &text),
        "final normalize"
    );
}
