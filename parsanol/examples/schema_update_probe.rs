//! The schema-update latency decomposition (rs#1231): where the first-seen
//! runtime-grammar-update time goes, over the benchmark schema family
//! (`v00` -> `v01` -> ... -> `v15`, the committed artifacts under
//! `benchmarks/published/schema-update/`).
//!
//! Run from the repository root:
//!
//! ```sh
//! cargo run --release --example schema_update_probe -p parsanol -- 32768 9
//! ```
//!
//! Printed medians (ms, calling-thread CPU — the benchmark comparator on a
//! shared host; wall is printed too): the full `update_wire` (JSON text in —
//! the C ABI/binding path), the engine update on a prebuilt artifact,
//! `PargArtifact::from_json` alone (JSON parse + checksum verify), a fresh
//! `SessionOracle::new` open, and one prefix step at the committed prefix.
//! Medians pool the 15 updates of the chain over `passes` passes.

use parsanol::constrain::{SessionOracle, Token};
use parsanol::parg::PargArtifact;
use std::time::Instant;

fn bench_vocab(size: usize) -> Vec<Token> {
    let mut vocab: Vec<Token> = (0..256u32)
        .map(|b| Token {
            id: b as u64,
            text: char::from_u32(b).expect("a scalar").to_string(),
        })
        .collect();
    let mut i = 0usize;
    while vocab.len() < size {
        vocab.push(Token {
            id: vocab.len() as u64,
            text: format!("zz{i:06}"),
        });
        i += 1;
    }
    vocab
}

/// Calling-thread CPU nanoseconds (`CLOCK_THREAD_CPUTIME_ID`).
#[cfg(unix)]
fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: CLOCK_THREAD_CPUTIME_ID is a valid clock id and `ts` is
    // writable; the call has no other preconditions.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Windows has no `clock_gettime(CLOCK_THREAD_CPUTIME_ID)` in `libc`: fall
/// back to monotonic elapsed time from the probe's first call (the CPU
/// comparator degrades to wall time; the receipt numbers come from the
/// unix host).
#[cfg(not(unix))]
fn thread_cpu_ns() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

fn median_ms(mut samples: Vec<u64>) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2] as f64 / 1e6
}

fn main() {
    let mut args = std::env::args().skip(1);
    let vocab_size: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(32768);
    let passes: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(9);
    const VERSIONS: usize = 16;
    let jsons: Vec<String> = (0..VERSIONS)
        .map(|v| {
            std::fs::read_to_string(format!(
                "benchmarks/published/schema-update/tool_v{v:02}.json"
            ))
            .expect("run from the repository root")
        })
        .collect();
    let artifacts: Vec<PargArtifact> = jsons
        .iter()
        .map(|json| PargArtifact::from_json(json).expect("the artifact loads"))
        .collect();
    let vocab = bench_vocab(vocab_size);
    let prefix = "{\"tool\": \"search\", \"args\": {\"query\": \"weather report\", \"limit\": 5";

    // (cpu, wall) samples in nanoseconds.
    let mut update_wire: Vec<(u64, u64)> = Vec::new();
    let mut update_built: Vec<(u64, u64)> = Vec::new();
    let mut from_json: Vec<(u64, u64)> = Vec::new();
    let mut fresh_open: Vec<(u64, u64)> = Vec::new();
    let mut prefix_step: Vec<(u64, u64)> = Vec::new();
    let record = |samples: &mut Vec<(u64, u64)>, wall: Instant, cpu: u64| {
        samples.push((cpu, wall.elapsed().as_nanos() as u64));
    };

    for _ in 0..passes {
        let mut session =
            SessionOracle::new(artifacts[0].clone(), "main", vocab.clone()).expect("opens");
        let mut wire = vec![0u8; session.wire_len()];
        session.mask_for_wire_into(prefix, &mut wire);
        for v in 1..VERSIONS {
            // The C ABI / binding path: JSON text in.
            let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
            session
                .update_wire(&jsons[v], Some("main"))
                .expect("the next version accepts the prefix");
            record(&mut update_wire, wall0, thread_cpu_ns() - cpu0);

            // The engine update on a prebuilt artifact.
            let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
            session
                .update(artifacts[v].clone(), "main")
                .expect("the next version accepts the prefix");
            record(&mut update_built, wall0, thread_cpu_ns() - cpu0);

            // JSON parse + checksum verify alone.
            let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
            let decoded = PargArtifact::from_json(&jsons[v]).expect("the artifact loads");
            record(&mut from_json, wall0, thread_cpu_ns() - cpu0);

            // A fresh open of the new grammar, and one prefix step on it.
            let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
            let mut fresh = SessionOracle::new(decoded, "main", vocab.clone()).expect("opens");
            record(&mut fresh_open, wall0, thread_cpu_ns() - cpu0);
            let mut fresh_wire = vec![0u8; fresh.wire_len()];
            let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
            fresh.mask_for_wire_into(prefix, &mut fresh_wire);
            record(&mut prefix_step, wall0, thread_cpu_ns() - cpu0);
        }
    }
    let cpu = |s: &[(u64, u64)]| median_ms(s.iter().map(|&(c, _)| c).collect());
    let wall = |s: &[(u64, u64)]| median_ms(s.iter().map(|&(_, w)| w).collect());
    println!(
        "vocab {vocab_size} passes {passes} ({} updates pooled): median ms, CPU / wall",
        (VERSIONS - 1) * passes
    );
    println!(
        "  update_wire   {:.2} / {:.2}",
        cpu(&update_wire),
        wall(&update_wire)
    );
    println!(
        "  update(prebuilt) {:.2} / {:.2}",
        cpu(&update_built),
        wall(&update_built)
    );
    println!(
        "  from_json     {:.2} / {:.2}",
        cpu(&from_json),
        wall(&from_json)
    );
    println!(
        "  fresh open    {:.2} / {:.2}",
        cpu(&fresh_open),
        wall(&fresh_open)
    );
    println!(
        "  prefix step   {:.3} / {:.3}",
        cpu(&prefix_step),
        wall(&prefix_step)
    );
}
