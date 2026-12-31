//! The forced-token probe (rs#1229 receipt): drives a decode loop over a
//! MaskBench-class corpus — the compiled schema artifacts, their valid
//! instances, and a tokenizer's vocabulary — using the session's
//! forced-token step (`SessionOracle::mask_advance_forced_into`), and
//! reports the forced-token share, model steps skipped, and the per-call
//! cost against the plain mask advance.
//!
//! The "model" at a branching state is deterministic: the longest
//! vocabulary token that is a prefix of the remaining instance text (the
//! same sampler the Python `llguidance` comparator drives).
//!
//!   cargo run --release --example forced_tokens_probe -- \
//!     <artifacts-dir> <instances.json> <vocab.json> <out.json>

use parsanol::constrain::{ForcedRun, SessionOracle};
use std::collections::HashMap;
use std::time::Instant;

/// Thread CPU nanoseconds (hosts are shared: wall clock measures the
/// scheduler, thread CPU measures the work).
#[cfg(unix)]
fn thread_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a live `timespec`; the call writes it.
    unsafe {
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts);
    }
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

/// Windows has no `clock_gettime(CLOCK_THREAD_CPUTIME_ID)` in `libc`: fall
/// back to monotonic elapsed time from the probe's first call (the CPU
/// comparator degrades to wall time; the receipt numbers come from the
/// unix host).
#[cfg(not(unix))]
fn thread_ns() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// The greedy vocabulary tokenizer: the longest token that is a prefix of
/// `rest`, found by descending byte length. Returns `(id, byte len)`.
struct Greedy {
    map: HashMap<String, u64>,
    max_len: usize,
}

impl Greedy {
    fn new(bytes: &[String], ids: &[u64]) -> Self {
        let mut map = HashMap::with_capacity(bytes.len());
        let mut max_len = 1;
        for (text, &id) in bytes.iter().zip(ids) {
            if text.len() > max_len {
                max_len = text.len();
            }
            map.entry(text.clone()).or_insert(id);
        }
        Self { map, max_len }
    }

    fn next(&self, rest: &str) -> Option<(u64, usize)> {
        let limit = self.max_len.min(rest.len());
        for len in (1..=limit).rev() {
            if let Some(prefix) = rest.get(..len) {
                if let Some(&id) = self.map.get(prefix) {
                    return Some((id, len));
                }
            }
        }
        None
    }
}

fn wire_allows(out: &[u8], id: u64) -> bool {
    let i = id as usize;
    out.get(i / 8).is_some_and(|&b| b & (1 << (i % 8)) != 0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        panic!(
            "usage: forced_tokens_probe <artifacts-dir> <instances.json> <vocab.json> <out.json>"
        );
    }
    let artifacts_dir = std::path::Path::new(&args[1]);
    let instances: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&args[2]).expect("instances"))
            .expect("instances json");
    let vocab_json = std::fs::read_to_string(&args[3]).expect("vocab");
    let vocab: serde_json::Value = serde_json::from_str(&vocab_json).expect("vocab json");
    let mut ids: Vec<u64> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for entry in vocab.as_array().expect("vocab array") {
        ids.push(entry["id"].as_u64().expect("id"));
        texts.push(entry["text"].as_str().expect("text").to_string());
    }
    let greedy = Greedy::new(&texts, &ids);
    let max_forced = 1024usize;
    let wall_start = Instant::now();

    let mut per_instance: Vec<serde_json::Value> = Vec::new();
    let mut totals = serde_json::json!({
        "schemas": 0, "instances": 0,
        "tokens": 0u64, "forced_tokens": 0u64, "model_calls": 0u64,
        "forced_bytes": 0u64, "total_bytes": 0u64,
        "baseline_tokens": 0u64,
        "forced_calls": 0u64, "advance_calls": 0u64, "forced_call_ns": 0u64,
        "forced_fills": 0u64, "truncated_runs": 0u64,
        "plain_calls": 0u64, "plain_call_ns": 0u64,
        "open_ns": 0u64,
    });
    let mut failed = 0usize;
    let mut names: Vec<String> = instances
        .as_object()
        .expect("instances object")
        .keys()
        .cloned()
        .collect();
    names.sort();
    for name in names {
        let artifact_path = artifacts_dir.join(format!("{name}.json"));
        let Ok(artifact_text) = std::fs::read_to_string(&artifact_path) else {
            continue;
        };
        let t0 = thread_ns();
        let session = SessionOracle::open_wire(&artifact_text, None, Some(&vocab_json));
        let open_ns = thread_ns() - t0;
        let mut session = match session {
            Ok(s) => s,
            Err(error) => {
                eprintln!("{name}: open failed: {error}");
                failed += 1;
                continue;
            }
        };
        totals["schemas"] = (totals["schemas"].as_u64().unwrap() + 1).into();
        totals["open_ns"] = (totals["open_ns"].as_u64().unwrap() + open_ns).into();
        let bytes = session.wire_len();
        let mut out = vec![0u8; bytes];
        for (instance_index, text) in instances[&name]
            .as_array()
            .expect("instance list")
            .iter()
            .enumerate()
        {
            let text = text.as_str().expect("instance text");
            // Baseline: the greedy tokenization of the whole instance.
            let mut baseline_tokens = 0u64;
            {
                let mut pos = 0usize;
                while pos < text.len() {
                    let Some((_, len)) = greedy.next(&text[pos..]) else {
                        break;
                    };
                    pos += len;
                    baseline_tokens += 1;
                }
            }
            // Rewind the session to the empty prefix for the next instance.
            let _ = session.mask_for_wire_into("", &mut out);

            let mut pos = 0usize;
            let mut tokens = 0u64;
            let mut forced_tokens = 0u64;
            let mut forced_bytes = 0u64;
            let mut forced_calls = 0u64;
            let mut forced_call_ns = 0u64;
            let mut advance_calls = 0u64;
            let mut model_calls = 0u64;
            let mut truncated_runs = 0u64;
            let fills_before = session.forced_fills();
            let t0 = thread_ns();
            let mut run = match session.mask_advance_forced_into("", max_forced, &mut out) {
                Ok(run) => run,
                Err(needed) => panic!("{name}: wire {needed} > {}", out.len()),
            };
            forced_call_ns += thread_ns() - t0;
            advance_calls += 1;
            let mut guard = 0usize;
            loop {
                guard += 1;
                assert!(guard < 100_000, "{name}: decode loop did not terminate");
                while !run.tokens.is_empty() {
                    if !text[pos..].starts_with(&run.text) {
                        panic!(
                            "{name}: forced text {:?} diverges from the instance at {pos}",
                            run.text
                        );
                    }
                    forced_tokens += run.count as u64;
                    forced_bytes += run.text.len() as u64;
                    forced_calls += 1;
                    pos += run.text.len();
                    if run.truncated {
                        truncated_runs += 1;
                        let t0 = thread_ns();
                        run = match session.mask_advance_forced_into("", max_forced, &mut out) {
                            Ok(r) => r,
                            Err(needed) => panic!("{name}: wire {needed} > {}", out.len()),
                        };
                        forced_call_ns += thread_ns() - t0;
                        advance_calls += 1;
                    } else {
                        run = ForcedRun::default();
                    }
                }
                if pos >= text.len() {
                    break;
                }
                let Some((id, len)) = greedy.next(&text[pos..]) else {
                    panic!("{name}: no vocabulary token at byte {pos} of {text:?}");
                };
                assert!(
                    wire_allows(&out, id),
                    "{name}: the model's token {id} is not allowed at {pos} ({text:?})"
                );
                let token = &text[pos..pos + len];
                pos += len;
                model_calls += 1;
                tokens += 1;
                let t0 = thread_ns();
                run = match session.mask_advance_forced_into(token, max_forced, &mut out) {
                    Ok(r) => r,
                    Err(needed) => panic!("{name}: wire {needed} > {}", out.len()),
                };
                forced_call_ns += thread_ns() - t0;
                advance_calls += 1;
            }
            let forced_fills = session.forced_fills() - fills_before;
            tokens += forced_tokens;

            // The plain decode: the same greedy tokens through the plain
            // advance (no forced detection) — the mask-side baseline.
            let _ = session.mask_for_wire_into("", &mut out);
            let mut plain_calls = 0u64;
            let mut plain_call_ns = 0u64;
            {
                let mut pos = 0usize;
                while pos < text.len() {
                    let Some((_, len)) = greedy.next(&text[pos..]) else {
                        break;
                    };
                    let token = &text[pos..pos + len];
                    pos += len;
                    let t0 = thread_ns();
                    let _ = session.mask_advance_into(token, &mut out);
                    plain_call_ns += thread_ns() - t0;
                    plain_calls += 1;
                }
            }

            per_instance.push(serde_json::json!({
                "schema": name,
                "instance": instance_index,
                "ok": true,
                "bytes": text.len(),
                "baseline_tokens": baseline_tokens,
                "tokens": tokens,
                "forced_tokens": forced_tokens,
                "forced_bytes": forced_bytes,
                "model_calls": model_calls,
                "forced_calls": forced_calls,
                "advance_calls": advance_calls,
                "forced_fills": forced_fills,
                "truncated_runs": truncated_runs,
                "plain_calls": plain_calls,
                "forced_call_ns": forced_call_ns,
                "plain_call_ns": plain_call_ns,
            }));
            totals["instances"] = (totals["instances"].as_u64().unwrap() + 1).into();
            totals["tokens"] = (totals["tokens"].as_u64().unwrap() + tokens).into();
            totals["forced_tokens"] =
                (totals["forced_tokens"].as_u64().unwrap() + forced_tokens).into();
            totals["model_calls"] = (totals["model_calls"].as_u64().unwrap() + model_calls).into();
            totals["forced_bytes"] =
                (totals["forced_bytes"].as_u64().unwrap() + forced_bytes).into();
            totals["total_bytes"] =
                (totals["total_bytes"].as_u64().unwrap() + text.len() as u64).into();
            totals["baseline_tokens"] =
                (totals["baseline_tokens"].as_u64().unwrap() + baseline_tokens).into();
            totals["forced_calls"] =
                (totals["forced_calls"].as_u64().unwrap() + forced_calls).into();
            totals["advance_calls"] =
                (totals["advance_calls"].as_u64().unwrap() + advance_calls).into();
            totals["forced_fills"] =
                (totals["forced_fills"].as_u64().unwrap() + forced_fills).into();
            totals["truncated_runs"] =
                (totals["truncated_runs"].as_u64().unwrap() + truncated_runs).into();
            totals["forced_call_ns"] =
                (totals["forced_call_ns"].as_u64().unwrap() + forced_call_ns).into();
            totals["plain_calls"] = (totals["plain_calls"].as_u64().unwrap() + plain_calls).into();
            totals["plain_call_ns"] =
                (totals["plain_call_ns"].as_u64().unwrap() + plain_call_ns).into();
        }
    }
    totals["wall_ns"] = serde_json::json!(wall_start.elapsed().as_nanos() as u64);
    let report = serde_json::json!({
        "totals": totals,
        "failed_schemas": failed,
        "instances": per_instance,
    });
    std::fs::write(&args[4], serde_json::to_string_pretty(&report).unwrap()).expect("write");
    println!("{}", serde_json::to_string(&report["totals"]).unwrap());
}
