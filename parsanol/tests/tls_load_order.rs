//! rs#1103 — Windows load-order regression: a host thread that predates
//! the cdylib's load must get an answer from the engine, not an abort.
//!
//! Rust 1.101 enabled native TLS for `windows-gnu`: `thread_local!`
//! lives in the DLL's PE static-TLS block, which Windows initializes
//! only for the thread that called `LoadLibrary` and for threads
//! created afterwards. A host thread that existed before the load
//! reads `AccessError` on its first thread-local access; `LocalKey::with`
//! turns that into `panic_access_error`, and across the host's
//! `extern "C"` boundary a panic is an abort (metanorma/metanorma-pdfa#199).
//!
//! The engine's thread-local slots now degrade through `try_with`.
//! This test reproduces the load order with no host runtime:
//!
//!   1. spawn a thread that blocks on a channel — it predates the load;
//!   2. load the parsanol cdylib from the main thread;
//!   3. signal the older thread to register a grammar and parse through
//!      the C ABI, and assert it returned a result.
//!
//! Before the fallbacks, the older thread's first TLS access (the C-ABI
//! `C_LAST_ERROR` slot, `ON_PARSER_STACK` in the parse entry) aborted
//! the whole test binary on a target whose TLS is the PE static block.
//!
//! The harness runs on every native platform (`dlopen` on unix,
//! `LoadLibraryA` on Windows): on unix it pins the C-ABI load-order
//! plumbing, on Windows it is the regression itself.
//!
//! The cdylib is looked up from `PARSANOL_TEST_CDYLIB` when set (a
//! missing file there is an error), else beside the test binary
//! (`cargo build -p parsanol --no-default-features` produces it), else
//! from the workspace `target/` directory. When no cdylib has been
//! built the test reports a skip and returns; the CI
//! `windows-tls-load-order` job builds it before running this test and
//! greps for the exercised marker.

#![cfg(any(windows, unix))]

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

type RegisterFn = unsafe extern "C" fn(*const c_char) -> u64;
type ParseFn = unsafe extern "C" fn(u64, *const c_char, *mut u64, usize) -> isize;
type LastErrorFn = unsafe extern "C" fn() -> *const c_char;
type ReleaseFn = unsafe extern "C" fn(u64);

// ---------------------------------------------------------------------------
// Dynamic-library shim: LoadLibraryA on Windows, dlopen on unix.
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod loader {
    use super::{c_char, c_void, CString};

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    pub struct Library(*mut c_void);

    impl Library {
        pub fn open(path: &std::path::Path) -> Result<Self, String> {
            let path = CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| "path contains NUL".to_string())?;
            // SAFETY: `path` is a valid NUL-terminated string.
            let handle = unsafe { LoadLibraryA(path.as_ptr()) };
            if handle.is_null() {
                return Err(format!(
                    "LoadLibraryA({}) failed: {}",
                    path.to_string_lossy(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self(handle))
        }

        pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
            let cname = CString::new(name).map_err(|_| "name contains NUL".to_string())?;
            // SAFETY: the module handle came from LoadLibraryA and the
            // name is a valid NUL-terminated string.
            let p = unsafe { GetProcAddress(self.0, cname.as_ptr()) };
            if p.is_null() {
                Err(format!("GetProcAddress({name}) failed"))
            } else {
                Ok(p)
            }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: the handle came from LoadLibraryA and the test is
            // done calling into the module.
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
}

#[cfg(unix)]
mod loader {
    use super::{c_void, CStr, CString};

    pub struct Library(*mut c_void);

    impl Library {
        pub fn open(path: &std::path::Path) -> Result<Self, String> {
            let path = CString::new(path.to_string_lossy().as_bytes())
                .map_err(|_| "path contains NUL".to_string())?;
            // SAFETY: `path` is a valid NUL-terminated string.
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                // SAFETY: dlopen failed, so dlerror's thread-local slot
                // holds a NUL-terminated message.
                let message = unsafe {
                    let p = libc::dlerror();
                    if p.is_null() {
                        String::from("unknown dlopen error")
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                };
                return Err(format!(
                    "dlopen({}) failed: {message}",
                    path.to_string_lossy()
                ));
            }
            Ok(Self(handle))
        }

        pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
            let cname = CString::new(name).map_err(|_| "name contains NUL".to_string())?;
            // SAFETY: the module handle came from dlopen and the name is
            // a valid NUL-terminated string.
            let p = unsafe { libc::dlsym(self.0, cname.as_ptr()) };
            if p.is_null() {
                Err(format!("dlsym({name}) failed"))
            } else {
                Ok(p)
            }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: the handle came from dlopen and the test is done
            // calling into the module.
            unsafe {
                libc::dlclose(self.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Finding the cdylib
// ---------------------------------------------------------------------------

#[cfg(windows)]
const CDYLIB_FILE: &str = "parsanol.dll";
#[cfg(target_os = "macos")]
const CDYLIB_FILE: &str = "libparsanol.dylib";
#[cfg(all(unix, not(target_os = "macos")))]
const CDYLIB_FILE: &str = "libparsanol.so";

/// Directories the built cdylib can live in: the test binary's own
/// artifact directory (its `deps/..`), plus the workspace `target/`
/// profile and installed-target directories.
fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent().and_then(|deps| deps.parent()) {
            dirs.push(dir.to_path_buf());
        }
    }
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        if let Some(root) = Path::new(&manifest).parent().map(|p| p.join("target")) {
            dirs.push(root.join(profile));
            if let Ok(entries) = std::fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        dirs.push(p.join(profile));
                    }
                }
            }
        }
    }
    dirs
}

/// The built cdylib, or why it could not be found. An explicit
/// `PARSANOL_TEST_CDYLIB` must exist: a missing file there is an error,
/// not a skip.
fn find_cdylib() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("PARSANOL_TEST_CDYLIB") {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!(
                "PARSANOL_TEST_CDYLIB points at a missing file: {}",
                path.display()
            ))
        };
    }
    let dirs = candidate_dirs();
    for dir in &dirs {
        let candidate = dir.join(CDYLIB_FILE);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "no {CDYLIB_FILE} in any of {:?}; build it with `cargo build -p parsanol --no-default-features`",
        dirs
    ))
}

// ---------------------------------------------------------------------------
// The older thread's work: register a grammar, parse, check the answer.
// ---------------------------------------------------------------------------

fn call_c_abi(
    register: RegisterFn,
    parse: ParseFn,
    last_error: LastErrorFn,
    release: ReleaseFn,
) -> Result<(), String> {
    let str_grammar =
        CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "hello"}}]}"#).unwrap();
    let regex_grammar =
        CString::new(r#"{"root": 0, "atoms": [{"Re": {"pattern": "[0-9]+"}}]}"#).unwrap();

    let read_error = |last_error: LastErrorFn| -> String {
        let p = unsafe { last_error() };
        if p.is_null() {
            return String::from("<null>");
        }
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    };

    // A literal grammar: exercises the C-ABI error slots and the parse
    // entry's thread-local state on this (older) thread.
    let handle = unsafe { register(str_grammar.as_ptr()) };
    if handle == 0 {
        return Err(format!("register failed: {}", read_error(last_error)));
    }
    let input = CString::new("hello").unwrap();
    let mut out = vec![0u64; 64];
    let n = unsafe { parse(handle, input.as_ptr(), out.as_mut_ptr(), out.len()) };
    if n <= 0 {
        return Err(format!(
            "literal parse returned {n}: {}",
            read_error(last_error)
        ));
    }
    // A failing parse takes the failure wire (the second TLS slot).
    let bad = CString::new("nope").unwrap();
    let failed = unsafe { parse(handle, bad.as_ptr(), out.as_mut_ptr(), out.len()) };
    if failed != 0 {
        return Err(format!("failing parse answered {failed}, expected 0"));
    }
    unsafe { release(handle) };

    // A regex grammar: exercises the thread-local regex and scan caches
    // on this (older) thread.
    let handle = unsafe { register(regex_grammar.as_ptr()) };
    if handle == 0 {
        return Err(format!("register failed: {}", read_error(last_error)));
    }
    let digits = CString::new("12345").unwrap();
    let n = unsafe { parse(handle, digits.as_ptr(), out.as_mut_ptr(), out.len()) };
    if n <= 0 {
        return Err(format!(
            "regex parse returned {n}: {}",
            read_error(last_error)
        ));
    }
    unsafe { release(handle) };
    Ok(())
}

/// The load-order regression: the thread exists BEFORE the cdylib loads,
/// then calls into the loaded C ABI and must get an answer, not an abort.
#[test]
fn older_thread_answers_after_the_cdylib_loads() {
    let path = match find_cdylib() {
        Ok(path) => path,
        Err(why) => {
            eprintln!("tls_load_order: skipping — {why}");
            return;
        }
    };

    // 1. The host thread predates the load: spawn it and wait until it
    //    is parked on the channel before touching the cdylib.
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (funcs_tx, funcs_rx) = mpsc::channel::<(RegisterFn, ParseFn, LastErrorFn, ReleaseFn)>();
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();

    let host = std::thread::spawn(move || {
        if ready_tx.send(()).is_err() {
            return;
        }
        let Ok((register, parse, last_error, release)) = funcs_rx.recv() else {
            return;
        };
        // 3. The older thread calls into the loaded C ABI.
        let outcome = call_c_abi(register, parse, last_error, release);
        let _ = done_tx.send(outcome);
    });
    ready_rx.recv().expect("the host thread signals ready");

    // 2. The main thread loads the cdylib after the host thread exists.
    let library = loader::Library::open(&path).expect("the cdylib loads");
    let symbol =
        |name: &str| -> *mut c_void { library.symbol(name).unwrap_or_else(|e| panic!("{e}")) };
    let register: RegisterFn = unsafe { std::mem::transmute(symbol("parsanol_c_register")) };
    let parse: ParseFn = unsafe { std::mem::transmute(symbol("parsanol_c_parse")) };
    let last_error: LastErrorFn = unsafe { std::mem::transmute(symbol("parsanol_c_last_error")) };
    let release: ReleaseFn = unsafe { std::mem::transmute(symbol("parsanol_c_release")) };

    // 3. Release the older thread and collect its answer.
    funcs_tx
        .send((register, parse, last_error, release))
        .expect("the host thread waits for the load");
    let outcome = done_rx
        .recv()
        .expect("the host thread answers instead of aborting");
    host.join().expect("the host thread joins");

    // Keep the library mapped until the host thread is done.
    drop(library);

    outcome.expect("the older thread's C-ABI call answers");
    println!("tls_load_order: load-order: exercised {}", path.display());
}
