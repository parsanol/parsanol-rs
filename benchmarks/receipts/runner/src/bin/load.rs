//! Fresh-process artifact load measurement (parsanol-rs#1011).
//!
//! Runs in its own subprocess per sample so peak RSS and cold-start
//! allocations are isolated. A counting global allocator records the
//! allocation count and bytes attributed to the load region; the load
//! region is `from_path` (file read + verification + decode) plus
//! `entry_names()`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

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

fn cpu_time_ns() -> u128 {
    let mut usage = libc::rusage {
        ru_utime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_stime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    (usage.ru_utime.tv_sec as u128 * 1_000_000_000
        + usage.ru_utime.tv_usec as u128 * 1_000
        + usage.ru_stime.tv_sec as u128 * 1_000_000_000
        + usage.ru_stime.tv_usec as u128 * 1_000) as u128
}

fn max_rss_kb() -> u64 {
    let mut usage = libc::rusage {
        ru_utime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_stime: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
    }
    // macOS reports ru_maxrss in bytes; Linux in KiB.
    #[cfg(target_os = "macos")]
    {
        usage.ru_maxrss as u64 / 1024
    }
    #[cfg(not(target_os = "macos"))]
    {
        usage.ru_maxrss as u64
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: parsanol-receipts-load <artifact>");
        std::process::exit(2);
    };
    if !args.get(2).map(|s| s.starts_with("--")).unwrap_or(true) {
        eprintln!("usage: parsanol-receipts-load <artifact>");
        std::process::exit(2);
    }

    let alloc_count0 = ALLOC_COUNT.load(Ordering::Relaxed);
    let alloc_bytes0 = ALLOC_BYTES.load(Ordering::Relaxed);
    let cpu0 = cpu_time_ns();
    let wall0 = Instant::now();
    let artifact = match parsanol::PargArtifact::from_path(path) {
        Ok(a) => a,
        Err(error) => {
            eprintln!("load failed: {error:?}");
            std::process::exit(1);
        }
    };
    let entries = artifact.entry_names();
    let entries: Vec<String> = entries.iter().map(|s| s.to_string()).collect();
    let wall_ns = wall0.elapsed().as_nanos();
    let cpu_ns = cpu_time_ns().saturating_sub(cpu0);
    let alloc_count = ALLOC_COUNT
        .load(Ordering::Relaxed)
        .saturating_sub(alloc_count0);
    let alloc_bytes = ALLOC_BYTES
        .load(Ordering::Relaxed)
        .saturating_sub(alloc_bytes0);

    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let output = serde_json::json!({
        "path": path,
        "bytes": bytes,
        "packed": artifact.is_packed(),
        "entries": entries,
        "wall_ns": wall_ns,
        "cpu_ns": cpu_ns,
        "maxrss_kb": max_rss_kb(),
        "alloc_count": alloc_count,
        "alloc_bytes": alloc_bytes,
    });
    println!(
        "{}",
        serde_json::to_string(&output).expect("json serializes")
    );
}
