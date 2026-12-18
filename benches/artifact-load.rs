//! Artifact load benchmark (rs#1009): small / medium / EXPRESS-sized
//! artifacts, sealed (with compile-time metadata) vs metadata-stripped,
//! JSON vs packed `.pargc`.
//!
//! The synthetic EXPRESS-sized grammar is 128 statement rules over a
//! shared expression vocabulary; the metadata-inflated sealed variant
//! carries 7,503 lint warnings (~800 KB of JSON), the shape the issue
//! describes. `json-full-value` is the pre-#1009 load's tree pass
//! (`serde_json::from_str::<Value>` over the whole envelope) for
//! reference.
//!
//! Run: cargo bench -p parsanol --bench artifact-load

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use parsanol::PargArtifact;
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::hint::black_box;

fn express_source(rules: usize) -> String {
    let mut s = String::new();
    s.push_str("grammar ExpressSized version \"1.0.0\" edition \"v2\" {\n\n");
    s.push_str("  ws = 1*( %x20 / %x09 / %x0A / %x0D )\n");
    s.push_str("  letter = %x41-5A / %x61-7A\n");
    s.push_str("  digit = %x30-39\n");
    s.push_str("  ident = 1*( letter / digit / %x5F )\n");
    s.push_str("  reference = ident *( \".\" ident )\n");
    s.push_str("  string = \"\\\"\" *( %x20-21 / %x23-5B / %x5D-7E ) \"\\\"\"\n");
    s.push_str("  number = [ \"-\" ] 1*digit [ \".\" 1*digit ]\n");
    s.push_str("  expr = string / number / reference / \"(\" ws [ expr *( ws \",\" ws expr ) ] ws \")\"\n\n");
    for i in 0..rules {
        let _ = writeln!(
            s,
            "  rule_{i:03} = ( \
             %i\"ENTITY_{i:03}\" ws ident ws \"=\" ws expr ws \";\" ws \
             / %i\"TYPE_{i:03}\" ws ident ws \":\" ws \"(\" ws [ expr *( ws \",\" ws expr ) ] ws \")\" ws \";\" ws \
             / %i\"RULE_{i:03}\" ws ident ws \"WHERE\" ws reference ws \";\" ws \
             ) as ent_{i:03}"
        );
    }
    s.push_str("\n  block =");
    for i in 0..rules {
        let _ = write!(s, " rule_{i:03}");
    }
    s.push_str("\n  doc = 1*block\n\n  entry main: doc\n}\n");
    s
}

fn express_lint(rules: usize, warnings: usize) -> Value {
    let list: Vec<Value> = (0..warnings)
        .map(|i| {
            Value::String(format!(
                "rule rule_{:03}: branches {} and {} are order-dependent \
                 (shared first bytes; ordered choice is decisive)",
                i % rules.max(1),
                1 + i % 3,
                2 + i % 3
            ))
        })
        .collect();
    json!({"order_warnings": list})
}

fn resign(envelope: &mut Value) {
    if let Some(obj) = envelope.as_object_mut() {
        obj.remove("checksum");
        obj.remove("byte_checksum");
    }
    let checksum = parsanol::parg::checksum_hex(envelope).expect("checksums");
    envelope["checksum"] = Value::String(checksum);
}

fn seal(envelope: &mut Value) -> String {
    envelope["byte_checksum"] = Value::String("0".repeat(64));
    let zero_text = serde_json::to_string(envelope).expect("serializes");
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(zero_text.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    envelope["byte_checksum"] = Value::String(format!("sha256:{hex}"));
    serde_json::to_string(envelope).expect("serializes")
}

struct Artifacts {
    sealed_json: String,
    stripped_json: String,
    sealed_packed: Vec<u8>,
    stripped_packed: Vec<u8>,
}

fn build_artifacts(rules: usize, lint_warnings: usize) -> Artifacts {
    let source = express_source(rules);
    let mut envelope = parsanol::parg::frontend::envelope::compile_source(&source)
        .expect("the synthetic grammar compiles");
    let object = envelope.as_object_mut().expect("envelope object");
    object.insert("lint".to_string(), express_lint(rules, lint_warnings));
    object.insert(
        "docs".to_string(),
        json!({"rule_000": "the first entity statement rule"}),
    );
    object.insert(
        "tests".to_string(),
        json!([{"entry": "main", "kind": "reject", "input": "NOPE"}]),
    );
    resign(&mut envelope);
    let mut sealed = envelope.clone();
    let sealed_json = seal(&mut sealed);
    let stripped_json =
        PargArtifact::strip_metadata_json(&sealed_json).expect("strips the artifact");
    let sealed_packed = PargArtifact::pack(&sealed_json).expect("packs the sealed artifact");
    let stripped_packed = PargArtifact::pack(&stripped_json).expect("packs the stripped artifact");
    Artifacts {
        sealed_json,
        stripped_json,
        sealed_packed,
        stripped_packed,
    }
}

fn bench_json(c: &mut Criterion, label: &str, artifacts: &Artifacts) {
    let mut group = c.benchmark_group(format!("artifact-load-json/{label}"));
    group.throughput(Throughput::Bytes(artifacts.sealed_json.len() as u64));
    group.bench_function("from_json-sealed", |b| {
        b.iter(|| PargArtifact::from_json(black_box(&artifacts.sealed_json)).expect("loads"))
    });
    group.bench_function("from_json-stripped", |b| {
        b.iter(|| PargArtifact::from_json(black_box(&artifacts.stripped_json)).expect("loads"))
    });
    group.bench_function("full-value-baseline", |b| {
        b.iter(|| serde_json::from_str::<Value>(black_box(&artifacts.sealed_json)).expect("parses"))
    });
    group.finish();

    let mut group = c.benchmark_group(format!("artifact-load-packed/{label}"));
    group.throughput(Throughput::Bytes(artifacts.sealed_packed.len() as u64));
    group.bench_function("from_bytes-sealed", |b| {
        b.iter(|| PargArtifact::from_bytes(black_box(&artifacts.sealed_packed)).expect("loads"))
    });
    group.bench_function("from_bytes-stripped", |b| {
        b.iter(|| PargArtifact::from_bytes(black_box(&artifacts.stripped_packed)).expect("loads"))
    });
    group.finish();
}

fn bench_load(c: &mut Criterion) {
    let small = build_artifacts(8, 0);
    let medium = build_artifacts(32, 512);
    let express = build_artifacts(128, 7503);
    for (label, artifacts) in [
        ("small", &small),
        ("medium", &medium),
        ("express", &express),
    ] {
        eprintln!(
            "{label}: sealed_json={} stripped_json={} sealed_packed={} stripped_packed={}",
            artifacts.sealed_json.len(),
            artifacts.stripped_json.len(),
            artifacts.sealed_packed.len(),
            artifacts.stripped_packed.len(),
        );
        bench_json(c, label, artifacts);
    }
}

criterion_group!(benches, bench_load);
criterion_main!(benches);
