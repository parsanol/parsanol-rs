//! The engine-side probe for the binary shaped-tree wire (rs#1172):
//! the wire's size and the encode cost against the JSON wire on one
//! artifact entry and one input document, plus the end-to-end
//! `parse_shape` + wire serialization.
//!
//!     cargo run --release --example binary_wire_probe -- <artifact.json> <input.txt> [rounds]
//!
//! Both legs run interleaved per round on the calling thread; the
//! comparator is CPU time (`Instant`; the engine's parse door is not
//! involved — this is `PargArtifact::parse_shape` + the encoder directly).

use std::time::Instant;

use parsanol::parg::binary_wire;
use parsanol::PargArtifact;

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    values[values.len() / 2]
}

fn minimum(values: &[f64]) -> f64 {
    values.iter().copied().fold(f64::INFINITY, f64::min)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let artifact_path = args
        .next()
        .expect("usage: binary_wire_probe <artifact.json> <input.txt> [rounds]");
    let input_path = args
        .next()
        .expect("usage: binary_wire_probe <artifact.json> <input.txt> [rounds]");
    let rounds: usize = args
        .next()
        .map(|text| text.parse().expect("rounds"))
        .unwrap_or(15);
    let iters: usize = args
        .next()
        .map(|text| text.parse().expect("iters"))
        .unwrap_or(3);

    let artifact_text = std::fs::read_to_string(&artifact_path).expect("artifact readable");
    let artifact = PargArtifact::from_json(&artifact_text).expect("artifact verifies");
    let entry = artifact.default_entry().expect("default entry").to_string();
    let input = std::fs::read_to_string(&input_path).expect("input readable");
    let value = artifact
        .parse_shape(&entry, &input)
        .expect("the input parses");

    let json = serde_json::to_string(&value).expect("the tree serializes");
    let binary = binary_wire::encode(&value);
    assert_eq!(
        binary_wire::decode(&binary).expect("the binary wire decodes"),
        value,
        "the binary wire carries the same tree"
    );
    println!(
        "# artifact={artifact_path} input={input_path} input_bytes={} entry={entry} \
         json_wire_bytes={} binary_wire_bytes={} ratio={:.3}",
        input.len(),
        json.len(),
        binary.len(),
        binary.len() as f64 / json.len() as f64
    );

    let mut json_rounds = Vec::with_capacity(rounds);
    let mut binary_rounds = Vec::with_capacity(rounds);
    let mut end_to_end_json = Vec::with_capacity(rounds);
    let mut end_to_end_binary = Vec::with_capacity(rounds);
    // Warm both legs.
    for _ in 0..iters {
        std::hint::black_box(serde_json::to_string(&value).unwrap());
        std::hint::black_box(binary_wire::encode(&value));
        std::hint::black_box(artifact.parse_shape(&entry, &input).unwrap());
    }
    for _ in 0..rounds {
        let start = Instant::now();
        for _ in 0..iters {
            std::hint::black_box(serde_json::to_string(&value).unwrap());
        }
        json_rounds.push(start.elapsed().as_secs_f64() * 1e6 / iters as f64);

        let start = Instant::now();
        for _ in 0..iters {
            std::hint::black_box(binary_wire::encode(&value));
        }
        binary_rounds.push(start.elapsed().as_secs_f64() * 1e6 / iters as f64);

        let start = Instant::now();
        for _ in 0..iters {
            let tree = artifact.parse_shape(&entry, &input).unwrap();
            std::hint::black_box(serde_json::to_string(&tree).unwrap());
        }
        end_to_end_json.push(start.elapsed().as_secs_f64() * 1e6 / iters as f64);

        let start = Instant::now();
        for _ in 0..iters {
            let tree = artifact.parse_shape(&entry, &input).unwrap();
            std::hint::black_box(binary_wire::encode(&tree));
        }
        end_to_end_binary.push(start.elapsed().as_secs_f64() * 1e6 / iters as f64);
    }
    println!(
        "  json encode      min {:9.2} us  med {:9.2} us",
        minimum(&json_rounds),
        median(json_rounds)
    );
    println!(
        "  binary encode    min {:9.2} us  med {:9.2} us",
        minimum(&binary_rounds),
        median(binary_rounds)
    );
    println!(
        "  parse+json wire  min {:9.2} us  med {:9.2} us",
        minimum(&end_to_end_json),
        median(end_to_end_json)
    );
    println!(
        "  parse+bin wire   min {:9.2} us  med {:9.2} us",
        minimum(&end_to_end_binary),
        median(end_to_end_binary)
    );
}
