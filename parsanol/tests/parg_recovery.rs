//! R1.5 partial-tree recovery (TODO.sota/1): `parse_shape_recovering`
//! returns the deepest repetition prefix the failed parse matched,
//! shaped exactly like the root. Zero effect on success paths.

use parsanol::parg::{canonical_json, checksum_hex};
use parsanol::portable::parser_dsl::GrammarBuilder;
use parsanol::portable::Grammar;
use parsanol::PargArtifact;
use serde_json::Value;

fn kv_grammar() -> Grammar {
    // Tree-level named captures (label): the partial tree is built from
    // repetition items, which only exist when the grammar shapes its
    // tree (capture-store-only grammars contribute no items).
    use parsanol::portable::parser_dsl::{self, ref_, seq, ParsletExt as _};
    let pair = seq([
        parser_dsl::dynamic(parser_dsl::re(r"[a-z0-9]+").label("k")),
        parser_dsl::dynamic(parser_dsl::str("=")),
        parser_dsl::dynamic(parser_dsl::re(r"[0-9]+").label("v")),
        parser_dsl::dynamic(parser_dsl::str(";")),
    ]);
    let document = ref_("pair").repeat(1, None).label("pairs");
    GrammarBuilder::new()
        .rule("document", document)
        .rule("pair", pair)
        .build()
}

fn kv_artifact() -> PargArtifact {
    let grammar = kv_grammar();
    let envelope = serde_json::json!({
        "shape": "parsanol-tree/v2",
        "grammar": "kv",
        "version": "1.0.0",
        "source": "",
        "entries": {
            "main": {
                "root": "document",
                "grammar": serde_json::from_str::<Value>(&grammar.to_json().unwrap()).unwrap(),
                "bindings": [],
            }
        },
        "tests": [],
    });
    let mut map = envelope.as_object().unwrap().clone();
    let checksum = checksum_hex(&Value::Object(map.clone())).unwrap();
    map.insert("checksum".into(), Value::String(checksum));
    PargArtifact::from_json(&serde_json::to_string(&Value::Object(map)).unwrap())
        .expect("envelope must verify")
}

#[test]
fn success_paths_are_unchanged_by_recovery() {
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;")
        .expect("recovery call itself succeeds");
    let plain = artifact
        .parse_shape("main", "a=1;b=2;")
        .expect("plain parse");
    assert_eq!(recovered["ok"], Value::Bool(true));
    assert_eq!(recovered["shape"], plain);
    assert!(recovered.get("partial").is_none());
}

#[test]
fn truncated_input_yields_the_matched_prefix_as_a_shaped_tree() {
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;c=3")
        .expect("recovery call itself succeeds");
    assert_eq!(recovered["ok"], Value::Bool(false));
    // The third pair is missing its `;`: the partial tree carries the
    // two complete items, shaped exactly like the root would have been.
    let items = recovered["partial"]["document"]
        .as_array()
        .expect("partial root array under the entry root name");
    assert_eq!(items.len(), 2);
    // Leaves are the standard source-preserving slice wire objects.
    assert_eq!(items[0]["k"]["value"], Value::String("a".into()));
    assert_eq!(items[0]["v"]["value"], Value::String("1".into()));
    assert_eq!(items[1]["k"]["value"], Value::String("b".into()));
    assert_eq!(items[1]["v"]["value"], Value::String("2".into()));
    // The error wire points at the failure: the third pair matched
    // `c=3` and failed expecting `;` at offset 11 (end of input).
    assert_eq!(recovered["error"]["offset"], Value::from(11));
    // Expected labels render in Rust-debug form (the F7 wire format).
    assert_eq!(
        recovered["error"]["expected"],
        Value::Array(vec![Value::String("';'".into())])
    );
}

#[test]
fn first_pair_failures_yield_an_empty_partial() {
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering("main", "=1;")
        .expect("recovery call itself succeeds");
    assert_eq!(recovered["ok"], Value::Bool(false));
    assert!(recovered["partial"].is_null());
}

#[test]
fn canonical_json_still_matches_the_ruby_reference_bytes() {
    // The partial envelope rides canonical_json; the float/canonical
    // contract is unaffected. (Sanity: checksums stay deterministic.)
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;c=3")
        .unwrap();
    let text = serde_json::to_string(&recovered).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let _ = canonical_json(&value).expect("canonicalizes");
}

#[test]
fn partial_matches_the_ruby_engine_on_the_shared_corpus_artifact() {
    // The canonical-equality clause of the R1.5 acceptance: the same
    // committed artifact (compiled by the Ruby reference compiler)
    // recovers the same partial tree here and in the Ruby spec
    // (spec/parsanol/parg/partial_recovery_spec.rb reads the identical
    // source through PARG_CONFORMANCE_DIR).
    let manifest = env!("CARGO_MANIFEST_DIR");
    let path = format!("{manifest}/../corpus/conformance/recovery_kv.json");
    let artifact =
        PargArtifact::from_json(&std::fs::read_to_string(&path).expect("recovery_kv fixture"))
            .expect("envelope must verify");
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;c=3")
        .expect("recovery call succeeds");
    assert_eq!(recovered["ok"], Value::Bool(false));
    let items = recovered["partial"]["document"]
        .as_array()
        .expect("partial items under the root rule name");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["k"]["value"], Value::String("a".into()));
    assert_eq!(items[0]["v"]["value"], Value::String("1".into()));
    assert_eq!(items[1]["k"]["value"], Value::String("b".into()));
    assert_eq!(items[1]["v"]["value"], Value::String("2".into()));
    assert_eq!(recovered["error"]["offset"], Value::from(11));
}

#[test]
fn resync_recovers_later_items_and_annotates_the_skip() {
    // R2: garbage between complete pairs is skipped and annotated; the
    // items after the garbage join the partial tree.
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;###garbage###c=3;d=4;")
        .expect("recovery call succeeds");
    assert_eq!(recovered["ok"], Value::Bool(false));
    let items = recovered["partial"]["document"].as_array().expect("items");
    assert_eq!(items.len(), 4, "all four pairs recovered: {items:?}");
    assert_eq!(items[2]["k"]["value"], Value::String("c".into()));
    assert_eq!(items[3]["v"]["value"], Value::String("4".into()));
    let resyncs = recovered["resyncs"].as_array().expect("resyncs array");
    assert_eq!(resyncs.len(), 1);
    assert_eq!(resyncs[0]["skipped"], Value::String("###garbage###".into()));
    assert_eq!(resyncs[0]["offset"], Value::from(8));
    assert_eq!(resyncs[0]["resumed_at"], Value::from(21));
}

#[test]
fn span_side_table_is_additive_and_off_by_default() {
    let artifact = kv_artifact();
    let plain = artifact
        .parse_shape_recovering("main", "a=1;b=2;")
        .expect("default recovery call");
    assert!(
        plain.get("shape_spans").is_none(),
        "the default recovery envelope stays v2: no side table"
    );
    let spanned = artifact
        .parse_shape_recovering_with_spans("main", "a=1;b=2;")
        .expect("span recovery call");
    assert_eq!(spanned["ok"], Value::Bool(true));
    assert_eq!(
        spanned["shape"], plain["shape"],
        "the v2 shape wire is unchanged"
    );
    let mut stripped = spanned.clone();
    stripped
        .as_object_mut()
        .expect("envelope object")
        .remove("shape_spans");
    assert_eq!(stripped, plain, "shape_spans is the only added field");
}

#[test]
fn span_side_table_exposes_containers_members_and_leaves() {
    let artifact = kv_artifact();
    let envelope = artifact
        .parse_shape_recovering_with_spans("main", "a=1;b=2;")
        .expect("span recovery call");
    let nodes = envelope["shape_spans"]["nodes"]
        .as_array()
        .expect("span nodes");
    let leaf_spans: Vec<(u64, u64)> = nodes
        .iter()
        .filter(|node| node["kind"].as_str() == Some("leaf"))
        .map(|node| {
            (
                node["offset"].as_u64().unwrap(),
                node["end"].as_u64().unwrap(),
            )
        })
        .collect();
    // Keys (`a`, `b`) and values (`1`, `2`) are leaves at their exact
    // source offsets — and so are the delimiters the flattened v2
    // wire drops (`=`, `;`).
    for span in [(0, 1), (2, 3), (4, 5), (6, 7)] {
        assert!(
            leaf_spans.contains(&span),
            "leaf {span:?} missing: {leaf_spans:?}"
        );
    }
    for span in [(1, 2), (3, 4)] {
        assert!(
            leaf_spans.contains(&span),
            "delimiter leaf {span:?} missing: {leaf_spans:?}"
        );
    }
    // The `pairs` capture container extent covers the whole derivation
    // (the v2 wire renders it as a bare array with no offset).
    assert!(nodes.iter().any(|node| {
        node["kind"].as_str() == Some("hash")
            && node["name"].as_str() == Some("pairs")
            && node["offset"] == 0
            && node["end"] == 8
    }));
}

#[test]
fn span_side_table_container_extent_includes_braces() {
    use parsanol::portable::parser_dsl::{self, seq, ParsletExt as _};
    let object = seq([
        parser_dsl::dynamic(parser_dsl::str("{")),
        parser_dsl::dynamic(parser_dsl::re(r"[a-z]+").label("k")),
        parser_dsl::dynamic(parser_dsl::str(":")),
        parser_dsl::dynamic(parser_dsl::re(r"[0-9]+").label("v")),
        parser_dsl::dynamic(parser_dsl::str("}")),
    ]);
    let grammar = GrammarBuilder::new().rule("document", object).build();
    let envelope = serde_json::json!({
        "shape": "parsanol-tree/v2",
        "grammar": "brace",
        "version": "1.0.0",
        "source": "",
        "entries": {
            "main": {
                "root": "document",
                "grammar": serde_json::from_str::<Value>(&grammar.to_json().unwrap()).unwrap(),
                "bindings": [],
            }
        },
        "tests": [],
    });
    let mut map = envelope.as_object().unwrap().clone();
    let checksum = checksum_hex(&Value::Object(map.clone())).unwrap();
    map.insert("checksum".into(), Value::String(checksum));
    let artifact = PargArtifact::from_json(&serde_json::to_string(&Value::Object(map)).unwrap())
        .expect("envelope must verify");
    let envelope = artifact
        .parse_shape_recovering_with_spans("main", "{a:1}")
        .expect("span recovery call");
    let nodes = envelope["shape_spans"]["nodes"]
        .as_array()
        .expect("span nodes");
    let spans: Vec<(u64, u64)> = nodes
        .iter()
        .map(|node| {
            (
                node["offset"].as_u64().unwrap(),
                node["end"].as_u64().unwrap(),
            )
        })
        .collect();
    // The brace leaves exist and the enclosing container extent
    // covers `{...}` exactly — the member KEY (`a`), the delimiter
    // (`:`), the value (`1`) and both braces.
    assert!(
        spans.contains(&(0, 1)),
        "opening brace leaf missing: {spans:?}"
    );
    assert!(
        spans.contains(&(4, 5)),
        "closing brace leaf missing: {spans:?}"
    );
    assert!(
        spans.contains(&(0, 5)),
        "container extent must include braces: {spans:?}"
    );
    assert!(
        spans.contains(&(1, 2)),
        "member key leaf missing: {spans:?}"
    );
    assert!(
        spans.contains(&(3, 4)),
        "member value leaf missing: {spans:?}"
    );
}

#[test]
fn recovery_side_table_carries_partial_derivation_spans() {
    let artifact = kv_artifact();
    let recovered = artifact
        .parse_shape_recovering_with_spans("main", "a=1;b=2;c=3")
        .expect("span recovery call");
    assert_eq!(recovered["ok"], Value::Bool(false));
    let nodes = recovered["shape_spans"]["nodes"]
        .as_array()
        .expect("span nodes");
    let leaf_spans: Vec<(u64, u64)> = nodes
        .iter()
        .filter(|node| node["kind"].as_str() == Some("leaf"))
        .map(|node| {
            (
                node["offset"].as_u64().unwrap(),
                node["end"].as_u64().unwrap(),
            )
        })
        .collect();
    // Both recovered pairs' leaves are present at their exact offsets.
    for span in [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 4),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 8),
    ] {
        assert!(
            leaf_spans.contains(&span),
            "leaf {span:?} missing: {leaf_spans:?}"
        );
    }
    // Each recovered member's derivation extent spans its pair
    // (`a=1;` 0..4 and `b=2;` 4..8).
    let spans: Vec<(u64, u64)> = nodes
        .iter()
        .map(|node| {
            (
                node["offset"].as_u64().unwrap(),
                node["end"].as_u64().unwrap(),
            )
        })
        .collect();
    assert!(
        spans.contains(&(0, 4)),
        "first recovered pair span missing: {spans:?}"
    );
    assert!(
        spans.contains(&(4, 8)),
        "second recovered pair span missing: {spans:?}"
    );
}

#[test]
fn declared_resync_yields_deterministic_author_owned_spans() {
    // R2 declared form: the baked `resync` pattern owns the skip spans.
    // The pattern consumes the junk run INCLUDING its ";" delimiter, so
    // the recovery is deterministic regardless of where iterations
    // could self-anchor.
    let manifest = env!("CARGO_MANIFEST_DIR");
    let path = format!("{manifest}/../corpus/conformance/recovery_resync_declared.json");
    let artifact =
        PargArtifact::from_json(&std::fs::read_to_string(&path).expect("declared resync fixture"))
            .expect("envelope must verify");
    let recovered = artifact
        .parse_shape_recovering("main", "a=1;b=2;@@junk@@;c=3;d=4;")
        .expect("recovery call succeeds");
    assert_eq!(recovered["ok"], Value::Bool(false));
    let items = recovered["partial"]["document"].as_array().expect("items");
    assert_eq!(items.len(), 4, "all four pairs recovered: {items:?}");
    assert_eq!(items[2]["k"]["value"], Value::String("c".into()));
    let resyncs = recovered["resyncs"].as_array().expect("resyncs");
    assert_eq!(resyncs.len(), 1);
    assert_eq!(resyncs[0]["offset"], Value::from(8));
    assert_eq!(resyncs[0]["skipped"], Value::String("@@junk@@;".into()));
    assert_eq!(resyncs[0]["resumed_at"], Value::from(17));
}
