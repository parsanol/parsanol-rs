//! The JSON Schema / regex -> PARG lowering helper for the MaskBench
//! harness (rs#1228, the front door of rs#1227).
//!
//! The MaskBench ruler compiles one grammar per JSON Schema task and
//! times it as TTFM (time to first mask).  For parsanol, compiling a
//! JSON Schema is the rs#1227 lowering (`parsanol::jsonschema`) followed
//! by `mask_open`'s vocabulary trie build; the harness worker measures
//! `mask_open` in-process and this helper measures the lowering
//! in-process over the same batch, so the two add up to TTFM.
//!
//! Protocol (one process per harness worker leg, no per-schema process
//! spawn in any timing):
//!
//!   stdin   JSON array: [{"name": "...", "schema_json": "<json text>"},
//!                        {"name": "...", "regex": "<pattern>"}, ...]
//!   stdout  JSON array, same order:
//!           [{"name": "...", "artifact": "<PARG artifact JSON>"|null,
//!             "entry": "main"|null, "lower_ns": u64, "lower_cpu_ns": u64,
//!             "error": "<LowerError display>"|null}, ...]
//!
//! `lower_ns` is wall time (std::time::Instant) and `lower_cpu_ns` the
//! calling thread's CPU time (CLOCK_THREAD_CPUTIME_ID) around the
//! lowering call — the same two clocks the harness records for
//! `mask_open` and the competitors' compiles.  The schema text is
//! passed through verbatim (the workspace's serde_json preserves object
//! key order, which the lowering relies on for property order).

use std::io::Read;
use std::time::Instant;

fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: CLOCK_THREAD_CPUTIME_ID is a valid clock id on every Unix
    // target this runner builds on; `ts` is a local out-parameter.
    unsafe {
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts);
    }
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

fn lower(req: &serde_json::Value) -> Result<String, String> {
    if let Some(schema_json) = req.get("schema_json").and_then(|v| v.as_str()) {
        parsanol::jsonschema::lower_to_json(schema_json).map_err(|e| e.to_string())
    } else if let Some(pattern) = req.get("regex").and_then(|v| v.as_str()) {
        parsanol::jsonschema::lower_regex_to_json(pattern).map_err(|e| e.to_string())
    } else {
        Err("request carries neither \"schema_json\" nor \"regex\"".to_string())
    }
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("read the request JSON from stdin");
    let requests: Vec<serde_json::Value> =
        serde_json::from_str(&input).expect("the request must be a JSON array");
    let mut out = Vec::with_capacity(requests.len());
    for req in &requests {
        let name = req
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cpu0 = thread_cpu_ns();
        let t0 = Instant::now();
        let result = lower(req);
        let lower_ns = t0.elapsed().as_nanos() as u64;
        let lower_cpu_ns = thread_cpu_ns().saturating_sub(cpu0);
        let rec = match result {
            Ok(artifact) => serde_json::json!({
                "name": name,
                "artifact": artifact,
                "entry": "main",
                "lower_ns": lower_ns,
                "lower_cpu_ns": lower_cpu_ns,
                "error": serde_json::Value::Null,
            }),
            Err(error) => serde_json::json!({
                "name": name,
                "artifact": serde_json::Value::Null,
                "entry": serde_json::Value::Null,
                "lower_ns": lower_ns,
                "lower_cpu_ns": lower_cpu_ns,
                "error": error,
            }),
        };
        out.push(rec);
    }
    println!(
        "{}",
        serde_json::to_string(&out).expect("serialize the result array")
    );
}
