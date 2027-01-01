//! Downstream-style tests for the public compact batch/slice API
//! (rs#1263): a reusable, thread-shareable compiled artifact handle and
//! the tagged-u64 flat tree with zero-copy slices of the input.

use std::sync::Arc;

use parsanol::batch::{BatchError, BatchGrammar, FlatEvent, FlatTree};
use parsanol::ffi::shared::parse_and_transform_flat;
use parsanol::PargArtifact;
use serde_json::Value;

const FIXTURE: &str = include_str!("constrain_fixtures/json.json");

const DOCUMENTS: &[&str] = &[
    "[]",
    "{}",
    "{\"key\": 1, \"value\": [10, 20, 30], \"alpha\": {\"id\": 7, \"deep\": [true, null]}, \"beta\": \"text\"}",
    "[1, 2.5, -3, true, false, null, \"s\", {\"a\": [{}], \"b\": []}]",
];

/// The artifact entry's `grammar` object as the JSON text the one-shot
/// batch doors take (the same text `parse_and_transform_flat` decodes).
fn grammar_wire() -> String {
    let artifact = PargArtifact::from_json(FIXTURE).expect("the fixture verifies");
    let entry = artifact.default_entry().expect("default entry");
    let grammar = artifact.grammar(entry).expect("entry grammar");
    serde_json::to_string(&serde_json::to_value(grammar).unwrap()).unwrap()
}

fn artifact_grammar() -> BatchGrammar {
    BatchGrammar::from_artifact_json(FIXTURE, None).expect("artifact entry compiles")
}

#[test]
fn batch_handle_matches_the_one_shot_batch_door() {
    let grammar = artifact_grammar();
    let wire = grammar_wire();
    for document in DOCUMENTS {
        let expected = parse_and_transform_flat(&wire, document).expect("one-shot parses");
        let tree = grammar.parse(document).expect("handle parses");
        assert_eq!(
            tree.cells(),
            expected.as_slice(),
            "the reusable handle emits the one-shot batch encoding for {document}"
        );
    }
}

#[test]
fn reader_sees_slices_into_the_caller_input() {
    let grammar = artifact_grammar();
    let document = DOCUMENTS[2];
    let input = String::from(document);
    let tree = grammar.parse(&input).expect("parses");
    let base = input.as_ptr() as usize;
    let end = base + input.len();
    let mut strings = Vec::new();
    let mut keys = Vec::new();
    tree.visit(&input, |event| match event {
        FlatEvent::Str(slice) => {
            let ptr = slice.as_ptr() as usize;
            assert!(
                ptr >= base && ptr <= end,
                "slice {slice:?} lies in the input"
            );
            strings.push(slice.to_string());
        }
        FlatEvent::Key(key) => keys.push(key.to_string()),
        _ => {}
    })
    .expect("valid flat wire");
    for expected in ["object", "member", "string", "number", "array"] {
        assert!(
            keys.iter().any(|key| key == expected),
            "key {expected:?} in {keys:?}"
        );
    }
    assert!(
        strings.iter().any(|slice| slice.contains("text")),
        "a string leaf in {strings:?}"
    );
    // The keys are capture names, the string leaves are the input slices.
    assert!(!tree.cells().is_empty());
}

#[test]
fn one_handle_serves_many_threads() {
    let grammar = Arc::new(artifact_grammar());
    let wire = grammar_wire();
    let expected: Vec<Vec<u64>> = DOCUMENTS
        .iter()
        .map(|doc| parse_and_transform_flat(&wire, doc).expect("parses"))
        .collect();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let grammar = Arc::clone(&grammar);
            std::thread::spawn(move || -> Vec<Vec<u64>> {
                DOCUMENTS
                    .iter()
                    .map(|doc| grammar.parse(doc).expect("parses").cells().to_vec())
                    .collect()
            })
        })
        .collect();
    for handle in handles {
        let got = handle.join().expect("worker");
        assert_eq!(got, expected);
    }
}

#[test]
fn parse_into_keeps_its_allocation_across_a_batch_loop() {
    let grammar = artifact_grammar();
    let wire = grammar_wire();
    let largest = DOCUMENTS[2];
    let mut tree = FlatTree::default();
    grammar.parse_into(largest, &mut tree).expect("parses");
    let capacity = tree.capacity();
    let pointer = tree.cells().as_ptr();
    for document in DOCUMENTS {
        grammar.parse_into(document, &mut tree).expect("parses");
        let expected = parse_and_transform_flat(&wire, document).expect("one-shot");
        assert_eq!(tree.cells(), expected.as_slice());
        assert_eq!(tree.capacity(), capacity, "no regrowth inside the batch");
        if !tree.is_empty() {
            assert_eq!(tree.cells().as_ptr(), pointer, "same cell buffer");
        }
    }
}

#[test]
fn parse_batch_each_bounds_one_buffer_and_reports_every_index() {
    let grammar = artifact_grammar();
    let wire = grammar_wire();
    let mut seen = Vec::new();
    grammar.parse_batch_each(DOCUMENTS.iter().copied(), |index, document, result| {
        let tree = result.expect("parses");
        let expected = parse_and_transform_flat(&wire, document).expect("one-shot");
        assert_eq!(tree.cells(), expected.as_slice());
        seen.push(index);
    });
    assert_eq!(seen, [0, 1, 2, 3]);
}

#[test]
fn parse_batch_returns_one_tree_per_document() {
    let grammar = artifact_grammar();
    let wire = grammar_wire();
    let trees = grammar.parse_batch(DOCUMENTS.iter().copied());
    assert_eq!(trees.len(), DOCUMENTS.len());
    for (tree, document) in trees.into_iter().zip(DOCUMENTS) {
        let tree = tree.expect("parses");
        let expected = parse_and_transform_flat(&wire, document).expect("one-shot");
        assert_eq!(tree.cells(), expected.as_slice());
    }
}

#[test]
fn parse_failure_names_the_error_and_keeps_the_handle() {
    let grammar = artifact_grammar();
    let error = grammar.parse("not json").expect_err("rejects the input");
    assert!(matches!(error, BatchError::Parse(_)), "{error}");
    assert!(!error.to_string().is_empty());
    let tree = grammar.parse("{}").expect("handle still usable");
    assert!(!tree.is_empty());
}

#[test]
fn raw_parse_is_the_collapsed_wire_without_the_parslet_transform() {
    let grammar = artifact_grammar();
    let document = DOCUMENTS[2];
    let raw = grammar.parse_raw(document).expect("parses");
    let transformed = grammar.parse(document).expect("parses");
    let mut raw_events = Vec::new();
    raw.visit(document, |event| raw_events.push(format!("{event:?}")))
        .expect("valid raw wire");
    let mut transformed_events = Vec::new();
    transformed
        .visit(document, |event| {
            transformed_events.push(format!("{event:?}"))
        })
        .expect("valid wire");
    // Raw collapse keeps the capture tree (hash -> key -> value); the
    // parslet transform merges sequences and repetitions on top.
    assert!(raw_events.contains(&"HashStart".to_string()));
    assert!(transformed_events.contains(&"HashStart".to_string()));
    assert!(!raw_events.is_empty() && !transformed_events.is_empty());
}

#[test]
fn grammar_from_artifact_and_from_grammar_json_agree() {
    let artifact = PargArtifact::from_json(FIXTURE).expect("verifies");
    let from_artifact = BatchGrammar::from_artifact(&artifact, "main").expect("compiles");
    let from_json = artifact_grammar();
    for document in DOCUMENTS {
        let a = from_artifact
            .parse(document)
            .expect("parses")
            .cells()
            .to_vec();
        let b = from_json.parse(document).expect("parses").cells().to_vec();
        assert_eq!(a, b);
    }
}

#[test]
fn unknown_entry_is_an_artifact_error() {
    let error = BatchGrammar::from_artifact_json(FIXTURE, Some("no_such_entry"))
        .expect_err("unknown entry rejected");
    assert!(matches!(error, BatchError::Artifact(_)), "{error}");
    // An explicit default-less call still names the artifact error type.
    let artifact = PargArtifact::from_json(FIXTURE).expect("verifies");
    assert!(artifact.default_entry().is_some());
    let value: Value = serde_json::from_str(FIXTURE).expect("fixture json");
    assert_eq!(
        value.get("shape").and_then(Value::as_str),
        Some("parsanol-tree/v2")
    );
}
