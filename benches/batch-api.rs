//! Compact batch/slice parse API benchmark (rs#1263).
//!
//! One reusable, thread-shareable `BatchGrammar` handle against the
//! one-shot batch door (`ffi::shared::parse_and_transform_flat`) that
//! re-decodes the grammar JSON on every call, plus the `FlatTree::visit`
//! decode walk (zero-copy input slices).
//!
//! Run: cargo bench -p parsanol --bench batch-api

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use parsanol::batch::{BatchGrammar, FlatEvent, FlatTree};
use std::hint::black_box;

const FIXTURE: &str = include_str!("../parsanol/tests/constrain_fixtures/json.json");

fn json_document(users: usize) -> String {
    let mut document = String::from("{\"users\":[");
    for i in 0..users {
        if i > 0 {
            document.push(',');
        }
        document.push_str(&format!(
            "{{\"id\":{i},\"name\":\"user{i}\",\"email\":\"user{i}@example.com\",\"age\":{},\"active\":{}}}",
            20 + (i % 50),
            i % 2 == 0
        ));
    }
    document.push_str("]}");
    document
}

fn bench_batch_api(c: &mut Criterion) {
    let batch_grammar = BatchGrammar::from_artifact_json(FIXTURE, None).expect("artifact compiles");
    let artifact = parsanol::PargArtifact::from_json(FIXTURE).expect("artifact verifies");
    let entry = artifact.default_entry().expect("default entry");
    let portable = artifact.grammar(entry).expect("entry grammar");
    let wire = serde_json::to_string(&serde_json::to_value(portable).unwrap()).unwrap();

    let inputs = [
        ("small-2kb", json_document(18)),
        ("large-105kb", json_document(1000)),
    ];
    for (name, input) in &inputs {
        let tree = batch_grammar.parse(input).expect("the document parses");
        assert!(!tree.is_empty());
        let mut group = c.benchmark_group(format!("batch-api/{name}"));
        group.throughput(Throughput::Bytes(input.len() as u64));

        group.bench_function("BatchGrammar::parse_into (reusable handle)", |b| {
            let mut buffer = FlatTree::default();
            b.iter(|| {
                batch_grammar
                    .parse_into(black_box(input), &mut buffer)
                    .expect("parses");
                black_box(buffer.len());
            });
        });

        group.bench_function(
            "one-shot parse_and_transform_flat (grammar decoded per call)",
            |b| {
                b.iter(|| {
                    black_box(
                        parsanol::ffi::shared::parse_and_transform_flat(&wire, black_box(input))
                            .expect("parses"),
                    );
                });
            },
        );

        group.bench_function("FlatTree::visit (decode walk, zero-copy slices)", |b| {
            b.iter(|| {
                let mut bytes = 0usize;
                tree.visit(black_box(input), |event| {
                    if let FlatEvent::Str(slice) = event {
                        bytes += slice.len();
                    }
                })
                .expect("valid flat wire");
                black_box(bytes);
            });
        });

        group.finish();
    }
}

criterion_group!(benches, bench_batch_api);
criterion_main!(benches);
