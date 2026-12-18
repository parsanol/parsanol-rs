//! Artifact-load probe (rs#1009): load-time, allocation and materialization
//! measurements for one JSON or packed PARG artifact.
//!
//!   cargo run --release --example artifact_load_probe -- <artifact> [rounds]
//!
//! Prints one line per leg (`<leg>\t<cpu_ms>\t<wall_ms>\tallocs=...\t...`):
//!   - `json.load`: `PargArtifact::from_json` (sealed loads skip
//!     compile-time metadata; unsealed loads take the canonical tier)
//!   - `json.legacy-equivalent`: the pre-#1009 sealed load shape — full
//!     `Value` parse + overlapped zero-hole digest
//!   - `json.full-value`: the full envelope as a `serde_json::Value`
//!   - `json.load+materialize`: a skipping load followed by
//!     `envelope_value()` (the metadata decoded back into the tree)
//!   - `json.stripped.load`: the stripped runtime artifact (canonical tier)
//!   - `packed.load`: `PargArtifact::from_bytes` over the packed bytes
//!   - `packed.stripped.load`: the packed stripped runtime artifact
//!
//! CPU is this process's user+sys (`getrusage`), the repo's load-lane
//! comparator; wall is reported beside it. Allocation counts/bytes are the
//! global allocator's delta across the call. Both are the min over rounds.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::Value;
use sha2::{Digest, Sha256};

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

struct CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = System.realloc(ptr, layout, new_size);
        if !new_ptr.is_null() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[cfg(unix)]
fn cpu_ms() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    let sec = usage.ru_utime.tv_sec as f64 + usage.ru_stime.tv_sec as f64;
    let usec = usage.ru_utime.tv_usec as f64 + usage.ru_stime.tv_usec as f64;
    sec * 1000.0 + usec / 1000.0
}

/// Windows has no `getrusage`: fall back to monotonic elapsed time from
/// the probe's first call (the CPU comparator degrades to wall time).
#[cfg(not(unix))]
fn cpu_ms() -> f64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
        * 1000.0
}

struct Sample {
    cpu_ms: f64,
    wall_ms: f64,
    allocs: u64,
    alloc_bytes: u64,
}

fn measure<T>(rounds: usize, mut run: impl FnMut() -> T) -> Sample {
    let mut best = Sample {
        cpu_ms: f64::INFINITY,
        wall_ms: f64::INFINITY,
        allocs: 0,
        alloc_bytes: 0,
    };
    for _ in 0..rounds {
        let count0 = ALLOC_COUNT.load(Ordering::Relaxed);
        let bytes0 = ALLOC_BYTES.load(Ordering::Relaxed);
        let cpu0 = cpu_ms();
        let start = Instant::now();
        let value = run();
        let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        let used_cpu = cpu_ms() - cpu0;
        let allocs = ALLOC_COUNT.load(Ordering::Relaxed) as u64 - count0 as u64;
        let alloc_bytes = ALLOC_BYTES.load(Ordering::Relaxed) as u64 - bytes0 as u64;
        std::hint::black_box(value);
        if used_cpu < best.cpu_ms {
            best = Sample {
                cpu_ms: used_cpu,
                wall_ms,
                allocs,
                alloc_bytes,
            };
        }
    }
    best
}

fn report(leg: &str, sample: &Sample) {
    println!(
        "{leg}\tcpu={:.3}ms\twall={:.3}ms\tallocs={}\talloc_bytes={}\talloc_mb={:.2}",
        sample.cpu_ms,
        sample.wall_ms,
        sample.allocs,
        sample.alloc_bytes,
        sample.alloc_bytes as f64 / (1024.0 * 1024.0)
    );
}

/// The pre-parse `byte_checksum` hint (mod.rs's `raw_byte_checksum`).
fn raw_byte_checksum(text: &str) -> Option<&str> {
    const KEY: &str = "\"byte_checksum\"";
    let mut from = 0;
    while let Some(offset) = text[from..].find(KEY) {
        let key_at = from + offset;
        let after = text[key_at + KEY.len()..].trim_start();
        if let Some(after) = after.strip_prefix(':') {
            let after = after.trim_start();
            if let Some(after) = after.strip_prefix('"') {
                if let Some(end) = after.find('"') {
                    let value = &after[..end];
                    if !value.is_empty() {
                        return Some(value);
                    }
                }
            }
        }
        from = key_at + KEY.len();
    }
    None
}

/// The zero-hole digest (mod.rs's `byte_tier_digest`).
fn zero_hole_digest(text: &str, stored: &str) -> String {
    const ZERO_HOLE: [u8; 64] = [b'0'; 64];
    let mut hasher = Sha256::new();
    let bytes = text.as_bytes();
    let mut cursor = 0;
    for (index, _) in text.match_indices(stored) {
        hasher.update(&bytes[cursor..index]);
        hasher.update(ZERO_HOLE);
        cursor = index + stored.len();
    }
    hasher.update(&bytes[cursor..]);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("sha256:{hex}")
}

/// The pre-#1009 sealed JSON load: full `Value` tree, byte-tier digest
/// overlapped on a scoped thread, envelope shape check.
fn legacy_load(text: &str) {
    let hint = raw_byte_checksum(text);
    let value: Value = if let Some(stored) = hint {
        std::thread::scope(|scope| {
            let digest = scope.spawn(|| zero_hole_digest(text, stored));
            let value: Value = serde_json::from_str(text).expect("parses");
            assert_eq!(
                value.get("byte_checksum").and_then(Value::as_str),
                Some(stored)
            );
            assert_eq!(digest.join().expect("digest"), stored);
            value
        })
    } else {
        serde_json::from_str(text).expect("parses")
    };
    assert!(value.get("shape").is_some());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: artifact_load_probe <artifact.json|.pargc> [rounds]");
        std::process::exit(2);
    }
    let path = &args[1];
    let rounds: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(5);
    let raw = std::fs::read(path).expect("artifact bytes");
    println!("artifact\t{}\tbytes={}", path, raw.len());
    if parsanol::parg::packed::is_packed(&raw) {
        let sample = measure(rounds, || {
            parsanol::PargArtifact::from_bytes(&raw).expect("packed loads")
        });
        report("packed.load", &sample);
        return;
    }
    let text = String::from_utf8(raw).expect("utf-8 json");

    let sample = measure(rounds, || {
        parsanol::PargArtifact::from_json(&text).expect("json loads")
    });
    report("json.load", &sample);
    let artifact = parsanol::PargArtifact::from_json(&text).expect("json loads");
    println!("json.metadata_skipped\t{}", artifact.metadata_skipped());

    let sample = measure(rounds, || legacy_load(&text));
    report("json.legacy-equivalent", &sample);

    let sample = measure(rounds, || {
        serde_json::from_str::<Value>(&text).expect("value")
    });
    report("json.full-value", &sample);

    if artifact.metadata_skipped() {
        let sample = measure(rounds, || {
            let fresh = parsanol::PargArtifact::from_json(&text).expect("json loads");
            let _ = fresh.envelope_value();
        });
        report("json.load+materialize", &sample);
    }

    let stripped_text = parsanol::PargArtifact::strip_metadata_json(&text).expect("strips");
    println!("json.stripped_bytes\t{}", stripped_text.len());
    let sample = measure(rounds, || {
        parsanol::PargArtifact::from_json(&stripped_text).expect("stripped json loads")
    });
    report("json.stripped.load", &sample);

    let packed = parsanol::PargArtifact::pack(&text).expect("packs");
    println!("packed.bytes\t{}", packed.len());
    let sample = measure(rounds, || {
        parsanol::PargArtifact::from_bytes(&packed).expect("packed loads")
    });
    report("packed.load", &sample);

    let stripped_packed = parsanol::PargArtifact::pack(&stripped_text).expect("stripped packs");
    println!("packed.stripped_bytes\t{}", stripped_packed.len());
    let sample = measure(rounds, || {
        parsanol::PargArtifact::from_bytes(&stripped_packed).expect("packed stripped loads")
    });
    report("packed.stripped.load", &sample);
}
