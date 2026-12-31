//! C ABI for Parsanol
//!
//! This module provides a stable C ABI for using parsanol from other languages
//! like Python, C++, or any language that can call C functions.
//!
//! # Overview
//!
//! The C ABI provides opaque handles to grammars and parsers, along with
//! functions for creating, using, and destroying them.
//!
//! # Example (C)
//!
//! ```c
//! #include <parsanol.h>
//!
//! int main() {
//!     // Create a grammar from JSON
//!     const char* json = "{\"root\": 0, \"atoms\": [{\"Str\": \"hello\"}]}";
//!     ParsanolGrammar* grammar = parsanol_grammar_new(json);
//!
//!     // Parse some input
//!     const char* input = "hello world";
//!     char* output = NULL;
//!     int result = parsanol_parse(grammar, input, &output);
//!
//!     if (result == 0 && output != NULL) {
//!         printf("Parse result: %s\n", output);
//!         parsanol_string_free(output);
//!     }
//!
//!     // Clean up
//!     parsanol_grammar_free(grammar);
//!     return 0;
//! }
//! ```
//!
//! # Thread Safety
//!
//! All functions in this module are thread-safe. Different threads can
//! safely use different grammars simultaneously.
//!
//! # Memory Management
//!
//! The caller is responsible for freeing all resources returned by the API:
//! - Use `parsanol_grammar_free()` to free grammars
//! - Use `parsanol_string_free()` to free strings
//! - Use `parsanol_result_free()` to free parse results
//! - Use `parsanol_parg_free()` to free the parg/mask JSON and bitmask
//!   buffers
//! - Use `parsanol_mask_free()` to free mask-emitter handles

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_ulong};
use std::ptr;

use crate::parg::export::ExportTarget;
use crate::portable::Grammar;

// ============================================================================
// Opaque Types
// ============================================================================

/// Opaque handle to a grammar
pub struct ParsanolGrammar {
    grammar: Grammar,
}

/// Opaque handle to a parse result
pub struct ParsanolResult {
    success: bool,
    end_pos: usize,
    error_message: Option<CString>,
    ast_json: Option<CString>,
}

// ============================================================================
// Error Codes
// ============================================================================

/// Success
pub const PARSANOL_OK: c_int = 0;
/// Null pointer passed
pub const PARSANOL_ERROR_NULL_POINTER: c_int = -1;
/// Invalid JSON
pub const PARSANOL_ERROR_INVALID_JSON: c_int = -2;
/// Parse failed
pub const PARSANOL_ERROR_PARSE_FAILED: c_int = -3;
/// Out of memory
pub const PARSANOL_ERROR_OUT_OF_MEMORY: c_int = -4;
/// Invalid grammar
pub const PARSANOL_ERROR_INVALID_GRAMMAR: c_int = -5;
/// Buffer too small for the requested output (see the `*_into` entries)
pub const PARSANOL_ERROR_BUFFER_TOO_SMALL: c_int = -6;

// ============================================================================
// Grammar Functions
// ============================================================================

/// Create a new grammar from JSON
///
/// The JSON format is:
/// ```json
/// {
///     "root": 0,
///     "atoms": [
///         {"Str": {"pattern": "hello"}},
///         {"Re": {"pattern": "[0-9]+"}},
///         {"Sequence": {"atoms": [0, 1]}},
///         {"Alternative": {"atoms": [0, 1]}},
///         {"Repetition": {"atom": 0, "min": 0, "max": null}},
///         {"Named": {"name": "value", "atom": 0}},
///         {"Entity": {"atom": 0}},
///         {"Lookahead": {"atom": 0, "positive": true}},
///         {"Cut": null},
///         {"Ignore": {"atom": 0}},
///         {"Custom": {"id": 100}}
///     ]
/// }
/// ```
///
/// # Safety
///
/// - `json` must be a valid null-terminated C string
/// - The returned pointer must be freed with `parsanol_grammar_free`
#[no_mangle]
pub unsafe extern "C" fn parsanol_grammar_new(json: *const c_char) -> *mut ParsanolGrammar {
    if json.is_null() {
        return ptr::null_mut();
    }

    let json_str = match CStr::from_ptr(json).to_str() {
        Ok(s) => s,
        Err(_) => return ptr::null_mut(),
    };

    let grammar = match Grammar::from_json(json_str) {
        Ok(g) => g,
        Err(_) => return ptr::null_mut(),
    };

    let boxed = Box::new(ParsanolGrammar { grammar });
    Box::into_raw(boxed)
}

/// Create a new grammar from JSON and return an error code
///
/// This is similar to `parsanol_grammar_new` but provides error details.
///
/// # Safety
///
/// - `json` must be a valid null-terminated C string
/// - `grammar_out` must be a valid pointer to a `ParsanolGrammar*`
/// - The returned pointer in `grammar_out` must be freed with `parsanol_grammar_free`
#[no_mangle]
pub unsafe extern "C" fn parsanol_grammar_new_with_error(
    json: *const c_char,
    grammar_out: *mut *mut ParsanolGrammar,
) -> c_int {
    if json.is_null() || grammar_out.is_null() {
        return PARSANOL_ERROR_NULL_POINTER;
    }

    let json_str = match CStr::from_ptr(json).to_str() {
        Ok(s) => s,
        Err(_) => return PARSANOL_ERROR_INVALID_JSON,
    };

    let grammar = match Grammar::from_json(json_str) {
        Ok(g) => g,
        Err(_) => return PARSANOL_ERROR_INVALID_JSON,
    };

    let boxed = Box::new(ParsanolGrammar { grammar });
    *grammar_out = Box::into_raw(boxed);
    PARSANOL_OK
}

/// Free a grammar
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
/// - The pointer must not be used after this call
#[no_mangle]
pub unsafe extern "C" fn parsanol_grammar_free(grammar: *mut ParsanolGrammar) {
    if !grammar.is_null() {
        let _ = Box::from_raw(grammar);
    }
}

/// Get the number of atoms in a grammar
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
#[no_mangle]
pub unsafe extern "C" fn parsanol_grammar_atom_count(grammar: *const ParsanolGrammar) -> c_ulong {
    if grammar.is_null() {
        return 0;
    }

    let grammar = &*grammar;
    grammar.grammar.atoms.len() as c_ulong
}

/// Get the root atom index
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
#[no_mangle]
pub unsafe extern "C" fn parsanol_grammar_root(grammar: *const ParsanolGrammar) -> c_ulong {
    if grammar.is_null() {
        return 0;
    }

    let grammar = &*grammar;
    grammar.grammar.root as c_ulong
}

// ============================================================================
// Parsing Functions
// ============================================================================

/// Parse input using a grammar
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
/// - `input` must be a valid null-terminated C string
/// - `result_out` must be a valid pointer to a `ParsanolResult*`
/// - The returned pointer in `result_out` must be freed with `parsanol_result_free`
#[no_mangle]
pub unsafe extern "C" fn parsanol_parse(
    grammar: *const ParsanolGrammar,
    input: *const c_char,
    result_out: *mut *mut ParsanolResult,
) -> c_int {
    if grammar.is_null() || input.is_null() || result_out.is_null() {
        return PARSANOL_ERROR_NULL_POINTER;
    }

    let grammar_ref = &*grammar;
    let input_str = match CStr::from_ptr(input).to_str() {
        Ok(s) => s,
        Err(_) => return PARSANOL_ERROR_PARSE_FAILED,
    };

    let parse_result = grammar_ref.grammar.parse_with_pos(input_str);

    let result = match parse_result {
        Ok(ast_result) => {
            // Serialize AST to JSON
            let ast_json = serde_json::to_string(&ast_result.value).ok();
            let ast_cstring = ast_json.and_then(|j| CString::new(j).ok());

            ParsanolResult {
                success: true,
                end_pos: ast_result.end_pos,
                error_message: None,
                ast_json: ast_cstring,
            }
        }
        Err(e) => {
            let error_msg = format!("{}", e);
            let error_cstring = CString::new(error_msg).ok();

            ParsanolResult {
                success: false,
                end_pos: 0,
                error_message: error_cstring,
                ast_json: None,
            }
        }
    };

    let boxed = Box::new(result);
    *result_out = Box::into_raw(boxed);
    PARSANOL_OK
}

/// Parse input and return only success/failure
///
/// This is a simpler API for cases where you don't need the AST.
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
/// - `input` must be a valid null-terminated C string
#[no_mangle]
pub unsafe extern "C" fn parsanol_parse_simple(
    grammar: *const ParsanolGrammar,
    input: *const c_char,
) -> c_int {
    if grammar.is_null() || input.is_null() {
        return PARSANOL_ERROR_NULL_POINTER;
    }

    let grammar_ref = &*grammar;
    let input_str = match CStr::from_ptr(input).to_str() {
        Ok(s) => s,
        Err(_) => return PARSANOL_ERROR_PARSE_FAILED,
    };

    match grammar_ref.grammar.parse(input_str) {
        Ok(_) => PARSANOL_OK,
        Err(_) => PARSANOL_ERROR_PARSE_FAILED,
    }
}

/// Parse input and return end position
///
/// Returns the position after the matched content, or -1 on failure.
///
/// # Safety
///
/// - `grammar` must be a valid pointer returned by `parsanol_grammar_new`
/// - `input` must be a valid null-terminated C string
#[no_mangle]
pub unsafe extern "C" fn parsanol_parse_end_pos(
    grammar: *const ParsanolGrammar,
    input: *const c_char,
) -> c_int {
    if grammar.is_null() || input.is_null() {
        return PARSANOL_ERROR_NULL_POINTER;
    }

    let grammar_ref = &*grammar;
    let input_str = match CStr::from_ptr(input).to_str() {
        Ok(s) => s,
        Err(_) => return PARSANOL_ERROR_PARSE_FAILED,
    };

    match grammar_ref.grammar.parse_with_pos(input_str) {
        Ok(result) => result.end_pos as c_int,
        Err(_) => PARSANOL_ERROR_PARSE_FAILED,
    }
}

// ============================================================================
// Result Functions
// ============================================================================

/// Check if a parse result was successful
///
/// # Safety
///
/// - `result` must be a valid pointer returned by `parsanol_parse`
#[no_mangle]
pub unsafe extern "C" fn parsanol_result_success(result: *const ParsanolResult) -> c_int {
    if result.is_null() {
        return 0;
    }

    let result = &*result;
    if result.success {
        1
    } else {
        0
    }
}

/// Get the end position from a parse result
///
/// # Safety
///
/// - `result` must be a valid pointer returned by `parsanol_parse`
#[no_mangle]
pub unsafe extern "C" fn parsanol_result_end_pos(result: *const ParsanolResult) -> c_ulong {
    if result.is_null() {
        return 0;
    }

    let result = &*result;
    result.end_pos as c_ulong
}

/// Get the error message from a parse result
///
/// Returns NULL if the parse was successful or there is no error message.
///
/// # Safety
///
/// - `result` must be a valid pointer returned by `parsanol_parse`
/// - The returned string is valid until `parsanol_result_free` is called
#[no_mangle]
pub unsafe extern "C" fn parsanol_result_error(result: *const ParsanolResult) -> *const c_char {
    if result.is_null() {
        return ptr::null();
    }

    let result = &*result;
    match &result.error_message {
        Some(msg) => msg.as_ptr(),
        None => ptr::null(),
    }
}

/// Get the AST as JSON from a parse result
///
/// Returns NULL if the parse failed or there is no AST.
///
/// # Safety
///
/// - `result` must be a valid pointer returned by `parsanol_parse`
/// - The returned string is valid until `parsanol_result_free` is called
#[no_mangle]
pub unsafe extern "C" fn parsanol_result_ast_json(result: *const ParsanolResult) -> *const c_char {
    if result.is_null() {
        return ptr::null();
    }

    let result = &*result;
    match &result.ast_json {
        Some(json) => json.as_ptr(),
        None => ptr::null(),
    }
}

/// Free a parse result
///
/// # Safety
///
/// - `result` must be a valid pointer returned by `parsanol_parse`
/// - The pointer must not be used after this call
#[no_mangle]
pub unsafe extern "C" fn parsanol_result_free(result: *mut ParsanolResult) {
    if !result.is_null() {
        let _ = Box::from_raw(result);
    }
}

// ============================================================================
// String Functions
// ============================================================================

/// Free a string returned by the API
///
/// # Safety
///
/// - `s` must be a pointer returned by a parsanol function that returns a string
/// - The pointer must not be used after this call
#[no_mangle]
pub unsafe extern "C" fn parsanol_string_free(s: *mut c_char) {
    if !s.is_null() {
        let _ = CString::from_raw(s);
    }
}

// ============================================================================
// Version Functions
// ============================================================================

/// Get the library version
///
/// Returns a static string like "0.1.3".
///
/// # Safety
///
/// The returned string is static and must not be freed.
#[no_mangle]
pub extern "C" fn parsanol_version() -> *const c_char {
    static VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
    VERSION.as_ptr() as *const c_char
}

// ============================================================================
// Tests
// ============================================================================

// ---------------------------------------------------------------------------
// Handle + batch API (for the Ruby `ffi`-gem tier and other runtimes that
// cannot load C-API extensions). Grammars register once and parse by handle;
// results cross the boundary in the shared flat-u64 batch format, decoded on
// the Ruby side by BatchDecoder. Pure portable code — no magnus.
// ---------------------------------------------------------------------------

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Mutex;

use crate::ffi::shared::{collapse_ast, flatten_ast_to_u64};
use crate::portable::tls_slot::slot;
use crate::portable::{AstArena, PortableParser};

static C_NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
thread_local! { static C_LAST_ERROR: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default()); }
thread_local! { static C_LAST_FAILURE: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default()); }

/// The valid NUL-terminated empty string [`parsanol_c_last_error`] and
/// [`parsanol_c_last_failure`] answer with when the calling thread has
/// no TLS slot (rs#1103): a thread that predates the DLL load still
/// gets a readable pointer.
static C_EMPTY_STRING: [u8; 1] = [0];

fn c_handle_map() -> &'static Mutex<HashMap<u64, Grammar>> {
    static MAP: std::sync::OnceLock<Mutex<HashMap<u64, Grammar>>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record (or clear, with `None`) the native-format failure message of the
/// last parse on this caller thread — see [`parsanol_c_last_failure`].
fn c_set_failure(msg: Option<&str>) {
    // A thread whose TLS slot is unreachable (rs#1103) has no buffer:
    // the record is a no-op and `parsanol_c_last_failure` answers "".
    slot(
        &C_LAST_FAILURE,
        |cell| {
            let mut buf = cell.borrow_mut();
            match msg {
                Some(msg) => {
                    let end = msg.find('\0').unwrap_or(msg.len());
                    *buf = CString::new(&msg[..end]).expect("NUL prefix removed");
                }
                None => {
                    if !buf.as_bytes().is_empty() {
                        *buf = CString::new("").expect("empty string");
                    }
                }
            }
        },
        || {},
    );
}

fn c_set_error(msg: &str) {
    // C strings expose only the prefix before an embedded NUL. Each caller
    // thread owns its buffer; parsing workers return errors to that caller.
    let end = msg.find('\0').unwrap_or(msg.len());
    let prefix = &msg[..end];
    slot(
        &C_LAST_ERROR,
        |cell| {
            let mut buf = cell.borrow_mut();
            // The common success path clears an already-empty slot: skip the
            // tiny CString allocation a per-step mask call would otherwise
            // pay (rs#988).
            if prefix.is_empty() && buf.as_bytes().is_empty() {
                return;
            }
            *buf = CString::new(prefix).expect("NUL prefix removed");
        },
        || {},
    );
}

/// Register a grammar JSON and get a handle (0 on failure).
///
/// # Safety
///
/// - `json` must be a valid null-terminated C string
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_register(json: *const c_char) -> u64 {
    if json.is_null() {
        c_set_error("null grammar json");
        return 0;
    }
    let json_str = match CStr::from_ptr(json).to_str() {
        Ok(s) => s,
        Err(_) => {
            c_set_error("grammar json is not valid UTF-8");
            return 0;
        }
    };
    match Grammar::from_json(json_str) {
        Ok(grammar) => {
            let handle = C_NEXT_HANDLE.fetch_add(1, AtomicOrdering::Relaxed);
            if let Ok(mut map) = c_handle_map().lock() {
                map.insert(handle, grammar);
            }
            handle
        }
        Err(e) => {
            c_set_error(&format!("grammar json error: {e}"));
            0
        }
    }
}

/// Release a grammar registered with `parsanol_c_register`.
///
/// Safe to call with an unknown handle (no-op).
#[no_mangle]
pub extern "C" fn parsanol_c_release(handle: u64) {
    if let Ok(mut map) = c_handle_map().lock() {
        map.remove(&handle);
    }
}

/// Last error message for the current caller thread.
/// The borrowed pointer remains valid until this thread sets another error
/// or exits. Other caller threads cannot replace or invalidate its buffer.
///
/// The returned pointer stays valid until the next library call and must
/// not be freed.
#[no_mangle]
pub extern "C" fn parsanol_c_last_error() -> *const c_char {
    slot(
        &C_LAST_ERROR,
        |cell| cell.borrow().as_ptr(),
        // No slot (rs#1103): a valid static empty string, never a panic.
        || C_EMPTY_STRING.as_ptr().cast::<c_char>(),
    )
}

/// Native-format failure message for the last failed parse on this caller
/// thread (ruby#752): the `Failed to match: expected ...\n@@parsanol_pos:N`
/// wire the Ruby extension raises, plus the `@@parsanol_diag:{...}` line
/// — the deepest-failure diagnostics the Ruby ffi tier builds its
/// `Parsanol::ParseFailed` cause from. Empty when the last call on this
/// thread did not fail a parse; cleared as soon as a parse succeeds.
///
/// The returned pointer stays valid until the next library call on this
/// thread and must not be freed.
#[no_mangle]
pub extern "C" fn parsanol_c_last_failure() -> *const c_char {
    slot(
        &C_LAST_FAILURE,
        |cell| cell.borrow().as_ptr(),
        // No slot (rs#1103): a valid static empty string, never a panic.
        || C_EMPTY_STRING.as_ptr().cast::<c_char>(),
    )
}

/// Parse `input` (NUL-free UTF-8, NUL-terminated) with a registered handle
/// and write the flat-u64 batch encoding into `out`.
///
/// Returns:
/// - `> 0`: number of u64 cells written (parse succeeded)
/// - `0`: parse failed; see `parsanol_c_last_error` (empty on clean failure)
/// - `< 0`: `-needed` — `out` is too small; retry with `cap >= needed`
///
/// # Safety
///
/// - `handle` must come from `parsanol_c_register` and not be released
/// - `input` must be a valid null-terminated C string
/// - `out` must be valid for writes of `cap` u64 cells
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_parse(
    handle: u64,
    input: *const c_char,
    out: *mut u64,
    cap: usize,
) -> isize {
    let input_str = if input.is_null() {
        ""
    } else {
        match CStr::from_ptr(input).to_str() {
            Ok(s) => s,
            Err(_) => {
                c_set_error("input is not valid UTF-8");
                return 0;
            }
        }
    };

    c_parse_input(handle, input_str, out, cap)
}

/// Binary-safe variant of [`parsanol_c_parse`]: reads exactly `len` bytes,
/// so inputs may contain interior NULs.
///
/// `input` must be valid for reads of `len` bytes (no terminator needed,
/// but one right after the region is fine).
///
/// # Safety
///
/// - `handle` must come from `parsanol_c_register` and not be released
/// - `input` must be valid for reads of `len` bytes
/// - `out` must be valid for writes of `cap` u64 cells
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_parse_len(
    handle: u64,
    input: *const c_char,
    len: usize,
    out: *mut u64,
    cap: usize,
) -> isize {
    let input_str = if input.is_null() || len == 0 {
        ""
    } else {
        match std::str::from_utf8(std::slice::from_raw_parts(input.cast::<u8>(), len)) {
            Ok(s) => s,
            Err(_) => {
                c_set_error("input is not valid UTF-8");
                return 0;
            }
        }
    };

    c_parse_input(handle, input_str, out, cap)
}

/// Shared parse tail of `parsanol_c_parse`/`parsanol_c_parse_len`.
unsafe fn c_parse_input(handle: u64, input_str: &str, out: *mut u64, cap: usize) -> isize {
    use flatten_ast_to_u64;

    let grammar = {
        let map = match c_handle_map().lock() {
            Ok(m) => m,
            Err(_) => {
                c_set_error("internal: handle map poisoned");
                return 0;
            }
        };
        match map.get(&handle) {
            Some(g) => g.clone(),
            None => {
                c_set_error("unknown grammar handle");
                return 0;
            }
        }
    };

    let mut arena = AstArena::for_input(input_str.len());
    arena.set_input(input_str.to_string());
    let mut parser = PortableParser::new(&grammar, input_str, &mut arena);
    let ast = match parser.parse() {
        Ok(ast) => {
            c_set_failure(None);
            ast
        }
        Err(e) => {
            c_set_error(&format!("{e}"));
            // The same deepest-failure wire the Ruby extension raises
            // (position + expected set + structured diagnostic), so the
            // ffi tier reports what the magnus tier reports (ruby#752).
            let diagnostics = parser.failure_diagnostics();
            let diagnostic = parser.structured_diagnostic(&e);
            let message = crate::ffi::shared::native_failure_message_with_diagnostic(
                &e,
                diagnostics,
                Some(&diagnostic),
            );
            c_set_failure(Some(&message));
            return 0;
        }
    };

    // Same pipeline as the extension tier: collapse adjacent input refs
    // (semantically neutral, shrinks the flat encoding), then flatten
    // the RAW tagged tree — NOT to_parslet_compatible's pre-fold. The
    // Ruby-side AstTransformer must see the same tagged shapes on every
    // tier, or the backends build different trees for one grammar.
    let collapsed = collapse_ast(&ast, &mut arena);
    let mut flat: Vec<u64> = Vec::new();
    flatten_ast_to_u64(&collapsed, &arena, input_str, &mut flat);

    if flat.len() > cap {
        return -(flat.len() as isize);
    }
    if !flat.is_empty() {
        ptr::copy_nonoverlapping(flat.as_ptr(), out, flat.len());
    }
    c_set_error("");
    flat.len() as isize
}

// ---------------------------------------------------------------------------
// Edit-aware bytecode-VM parse sessions (parsanol-ruby#809, rs#1155).
// Additive to the handle + batch API above; the same flat-u64 batch
// encoding. A session handle owns one `VmSession` over a compiled
// static VM program; `parsanol_c_vm_session_new` answers 0 with the
// last error `grammar has no static VM program` when the grammar does
// not compile to the bytecode VM or invokes host callbacks during
// parsing (dynamic / custom atoms), and the caller keeps its walker
// path. A compiled program outside the reusable class (lookbehind,
// LR-table runs) still opens a session; its edits cold-parse.
//
// The two-call buffer protocol is idempotent across the retry: when the
// encoded batch does not fit the caller's buffer, the batch is held on
// the session and the retry (same handle, `cap >= needed`) copies it out
// without re-parsing and without re-applying the edit.
// ---------------------------------------------------------------------------

use crate::portable::bytecode::VmSession;
use crate::portable::incremental::Edit;

/// The last-error message `parsanol_c_vm_session_new` reports when the
/// grammar has no static VM program (it does not compile to the
/// bytecode VM, or it invokes host callbacks). The ffi tier matches on
/// it to fall back to its non-session path.
pub const PARSANOL_VM_SESSION_NO_PROGRAM: &str = "grammar has no static VM program";

/// The last-error message the VM session entries report for a handle
/// the session map does not hold.
pub const PARSANOL_VM_SESSION_UNKNOWN: &str = "unknown vm session handle";

/// The number of u64 cells `parsanol_c_vm_session_stats` writes.
pub const PARSANOL_VM_SESSION_STATS_CELLS: usize = 14;

struct CVmSession {
    session: VmSession,
    /// The encoded batch of a parse whose output did not fit the
    /// caller's buffer: the retry copies it out instead of re-parsing.
    pending: Option<Vec<u64>>,
    /// Wall-clock microseconds of the most recent derivation.
    last_derive_us: u64,
}

impl CVmSession {
    fn new(session: VmSession) -> Self {
        Self {
            session,
            pending: None,
            last_derive_us: 0,
        }
    }
}

static C_VM_NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn c_vm_session_map() -> &'static Mutex<HashMap<u64, CVmSession>> {
    static MAP: std::sync::OnceLock<Mutex<HashMap<u64, CVmSession>>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Puts a session back into the map when dropped: the parse path lifts
/// the session out so the map lock is not held while the VM runs, and
/// must return it on every exit (including a panic).
struct CVmSessionSlot {
    handle: u64,
    session: Option<CVmSession>,
}

impl Drop for CVmSessionSlot {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            if let Ok(mut map) = c_vm_session_map().lock() {
                map.insert(self.handle, session);
            }
        }
    }
}

/// Compile a grammar on a big-stack thread: compilation recurses over the
/// atom tree (the EXPRESS grammar is ~2,273 atoms) and can exceed the
/// caller thread's stack guard.
fn c_compile_vm_program(grammar: &Grammar) -> Option<crate::portable::bytecode::Program> {
    let grammar = grammar.clone();
    match std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || crate::portable::bytecode::compile_bytecode(grammar).ok())
    {
        Ok(handle) => handle.join().ok().flatten(),
        Err(_) => None,
    }
}

/// Open an edit-aware bytecode-VM parse session over a grammar JSON.
/// Returns the session handle, or 0 on failure with the last error set
/// (`grammar has no static VM program` for a grammar that does not
/// compile to the bytecode VM or invokes host callbacks, `grammar json
/// error: ...` for a malformed wire).
///
/// A compiled program outside the reusable class (lookbehind,
/// LR-table runs) still opens a session: the engine's contract is a
/// cold parse per edit for those.
///
/// # Safety
///
/// - `json` must be a valid null-terminated C string
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_vm_session_new(json: *const c_char) -> u64 {
    if json.is_null() {
        c_set_error("null grammar json");
        return 0;
    }
    let json_str = match CStr::from_ptr(json).to_str() {
        Ok(s) => s,
        Err(_) => {
            c_set_error("grammar json is not valid UTF-8");
            return 0;
        }
    };
    let grammar = match Grammar::from_json(json_str) {
        Ok(grammar) => grammar,
        Err(e) => {
            c_set_error(&format!("grammar json error: {e}"));
            return 0;
        }
    };
    let key = crate::portable::bytecode::artifact_cache::grammar_key(json_str);
    let program = match crate::portable::bytecode::artifact_cache::load(key) {
        Some(program) => program,
        None => match c_compile_vm_program(&grammar) {
            Some(program) => {
                crate::portable::bytecode::artifact_cache::store(key, &program);
                program
            }
            None => {
                c_set_error(PARSANOL_VM_SESSION_NO_PROGRAM);
                return 0;
            }
        },
    };
    let session = VmSession::new(program);
    if session.invokes_host() {
        c_set_error(PARSANOL_VM_SESSION_NO_PROGRAM);
        return 0;
    }
    let handle = C_VM_NEXT_SESSION.fetch_add(1, AtomicOrdering::Relaxed);
    if let Ok(mut map) = c_vm_session_map().lock() {
        map.insert(handle, CVmSession::new(session));
        c_set_error("");
        return handle;
    }
    c_set_error("internal: session map poisoned");
    0
}

/// Parse within a VM session. `edit_offset < 0` runs a cold parse (the
/// session's first call) and keeps the memo and arena; otherwise
/// `(edit_offset, old_length, new_length)` describes the edit that
/// produced `input` since the previous call.
///
/// `input` is explicit-length (`input_len` bytes, binary-safe). Writes
/// the flat-u64 batch encoding into `out`.
///
/// Returns:
/// - `> 0`: number of u64 cells written (parse succeeded)
/// - `0`: parse failed or unknown handle; see `parsanol_c_last_error`
///   (`unknown vm session handle` for a handle the map does not hold)
/// - `< 0`: `-needed` — `out` is too small; retry with `cap >= needed`.
///   The result is held on the session, so the retry does not re-parse
///   and does not re-apply the edit.
///
/// # Safety
///
/// - `handle` must come from `parsanol_c_vm_session_new` and not be released
/// - `input` must be valid for reads of `input_len` bytes
/// - `out` must be valid for writes of `cap` u64 cells
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_vm_session_parse(
    handle: u64,
    input: *const c_char,
    input_len: usize,
    edit_offset: i64,
    old_length: i64,
    new_length: i64,
    out: *mut u64,
    cap: usize,
) -> isize {
    let input_str = if input.is_null() || input_len == 0 {
        ""
    } else {
        match std::str::from_utf8(std::slice::from_raw_parts(input.cast::<u8>(), input_len)) {
            Ok(s) => s,
            Err(_) => {
                c_set_error("input is not valid UTF-8");
                return 0;
            }
        }
    };

    // A retry of a too-small-buffer parse is served from the held batch:
    // the session already parsed and applied the edit once.
    {
        let mut map = match c_vm_session_map().lock() {
            Ok(m) => m,
            Err(_) => {
                c_set_error("internal: session map poisoned");
                return 0;
            }
        };
        let Some(entry) = map.get_mut(&handle) else {
            c_set_error(PARSANOL_VM_SESSION_UNKNOWN);
            return 0;
        };
        if let Some(pending) = &entry.pending {
            if pending.len() <= cap {
                let pending = entry.pending.take().expect("pending checked");
                if !pending.is_empty() {
                    ptr::copy_nonoverlapping(pending.as_ptr(), out, pending.len());
                }
                c_set_error("");
                return pending.len() as isize;
            }
            return -(pending.len() as isize);
        }
    }

    let session = match c_vm_session_map().lock() {
        Ok(mut map) => map.remove(&handle),
        Err(_) => {
            c_set_error("internal: session map poisoned");
            return 0;
        }
    };
    let Some(session) = session else {
        c_set_error(PARSANOL_VM_SESSION_UNKNOWN);
        return 0;
    };
    let mut slot = CVmSessionSlot {
        handle,
        session: Some(session),
    };
    let entry = slot.session.as_mut().expect("session slot set");
    let started = std::time::Instant::now();
    let outcome = if edit_offset < 0 {
        entry.session.parse(input_str)
    } else {
        let edit = Edit::replace(
            edit_offset.max(0) as usize,
            old_length.max(0) as usize,
            new_length.max(0) as usize,
        );
        entry.session.parse_with_edit(input_str, edit)
    };
    entry.last_derive_us = started.elapsed().as_micros() as u64;
    let ast = match outcome {
        Ok(result) => {
            c_set_failure(None);
            result.value
        }
        Err(e) => {
            let message = format!("{e}");
            c_set_error(&message);
            c_set_failure(Some(&message));
            return 0;
        }
    };

    // Same pipeline as the handle parse above: collapse adjacent input
    // refs, then flatten the RAW tagged tree.
    let collapsed = collapse_ast(&ast, entry.session.arena_mut());
    let mut flat: Vec<u64> = Vec::new();
    flatten_ast_to_u64(&collapsed, entry.session.arena(), input_str, &mut flat);

    if flat.len() > cap {
        let needed = flat.len();
        entry.pending = Some(flat);
        // `slot` returns the session (with its held batch) to the map.
        return -(needed as isize);
    }
    if !flat.is_empty() {
        ptr::copy_nonoverlapping(flat.as_ptr(), out, flat.len());
    }
    c_set_error("");
    flat.len() as isize
}

/// Release a VM session. Returns 1 when a handle was removed, 0
/// otherwise (unknown handle or poisoned map).
#[no_mangle]
pub extern "C" fn parsanol_c_vm_session_release(handle: u64) -> c_int {
    match c_vm_session_map().lock() {
        Ok(mut map) => {
            if map.remove(&handle).is_some() {
                1
            } else {
                0
            }
        }
        Err(_) => 0,
    }
}

/// Session counters of the most recent parse. Writes
/// [`PARSANOL_VM_SESSION_STATS_CELLS`] u64 cells into `out`, in order:
/// `[hits, misses, stores, entries, kept_prefix, shifted_suffix,
/// dropped, cold, compacted, reusable, memo_len, input_len,
/// compactions, last_derive_us]`.
///
/// Returns the number written (14), 0 for an unknown handle (the last
/// error is set), or `-14` when `cap` is too small.
///
/// # Safety
///
/// - `out` must be valid for writes of `min(cap, 14)` u64 cells
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_vm_session_stats(
    handle: u64,
    out: *mut u64,
    cap: usize,
) -> isize {
    if cap < PARSANOL_VM_SESSION_STATS_CELLS {
        return -(PARSANOL_VM_SESSION_STATS_CELLS as isize);
    }
    let values = {
        let map = match c_vm_session_map().lock() {
            Ok(m) => m,
            Err(_) => {
                c_set_error("internal: session map poisoned");
                return 0;
            }
        };
        let Some(entry) = map.get(&handle) else {
            c_set_error(PARSANOL_VM_SESSION_UNKNOWN);
            return 0;
        };
        let stats = entry.session.last_stats();
        [
            stats.hits,
            stats.misses,
            stats.stores,
            stats.entries as u64,
            stats.kept_prefix as u64,
            stats.shifted_suffix as u64,
            stats.dropped as u64,
            stats.cold as u64,
            stats.compacted as u64,
            entry.session.is_reusable() as u64,
            entry.session.memo_len() as u64,
            entry.session.input_len() as u64,
            entry.session.compactions() as u64,
            entry.last_derive_us,
        ]
    };
    ptr::copy_nonoverlapping(values.as_ptr(), out, PARSANOL_VM_SESSION_STATS_CELLS);
    c_set_error("");
    PARSANOL_VM_SESSION_STATS_CELLS as isize
}

// ============================================================================
// PARG artifact C ABI (PN 2): parse an artifact entry, return the shaped tree
// as JSON, or the structured failure wire. Owned returns are freed with
// parsanol_parg_free.
// ============================================================================

enum Outcome {
    ShapeJson(String),
    ShapeBinary(Vec<u8>),
    Failed {
        offset: usize,
        ranked: Vec<(usize, Vec<String>)>,
        diagnostic: crate::portable::diagnostic::ParseDiagnostic,
    },
}

/// Which shaped-tree wire the door returns (rs#1172). Both are encoded
/// from the same `serde_json::Value` inside the parser-worker call: the
/// encode and the value's drop are the worker's work, never the calling
/// thread's (the handoff floor the 2026-12-30 receipt measured).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeWire {
    Json,
    Binary,
}

fn shape_outcome(value: serde_json::Value, wire: ShapeWire) -> Result<Outcome, String> {
    match wire {
        ShapeWire::Json => serde_json::to_string(&value)
            .map(Outcome::ShapeJson)
            .map_err(|e| e.to_string()),
        ShapeWire::Binary => Ok(Outcome::ShapeBinary(crate::parg::binary_wire::encode(
            &value,
        ))),
    }
}

fn execute(text: &str, input: &str, collect: bool, wire: ShapeWire) -> Result<Outcome, String> {
    crate::parg::suite::with_parser_stack(|| execute_inner(text, input, collect, wire))?
}
fn execute_inner(
    text: &str,
    input: &str,
    collect: bool,
    wire: ShapeWire,
) -> Result<Outcome, String> {
    // Artifact-first: a full parsanol-tree/v2 envelope (checksum-verified)
    // parses through the artifact's default entry; a bare portable grammar
    // JSON keeps the historical behavior. One surface, both callers.
    let probe: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if probe.get("entries").is_some() {
        let artifact = crate::parg::PargArtifact::from_json(text).map_err(|e| e.to_string())?;
        let entry = artifact
            .default_entry()
            .or_else(|| artifact.entry_names().first().copied())
            .ok_or_else(|| "envelope has no entries".to_string())?;
        return match artifact.parse_shape(entry, input) {
            Ok(value) => shape_outcome(value, wire),
            Err(error @ crate::parg::PargError::ParseWire { .. }) => {
                let ranked = match &error {
                    crate::parg::PargError::ParseWire { ranked, .. } => ranked.clone(),
                    _ => Vec::new(),
                };
                let diagnostic = error
                    .diagnostic()
                    .expect("a ParseWire error carries a diagnostic");
                Ok(Outcome::Failed {
                    offset: diagnostic.offset,
                    ranked,
                    diagnostic,
                })
            }
            Err(e) => Err(e.to_string()),
        };
    }

    let grammar: Grammar = serde_json::from_value(probe.clone()).map_err(|e| e.to_string())?;
    let analysis = std::sync::Arc::new(crate::portable::parser_analysis::ParserAnalysis::compute(
        &grammar,
    ));
    let rule_names = rule_names_from_value(&probe, grammar.atoms.len());
    let prepared = PreparedPargGrammar {
        grammar: Box::new(grammar),
        analysis,
        rule_names,
    };
    parse_prepared_inner(&prepared, input, collect, wire)
}

/// The bare-grammar parse. The one-shot `parsanol_parg_parse` and the
/// prepared handle both run this, so a prepared grammar returns exactly
/// what its grammar wire returns.
fn parse_prepared_inner(
    prepared: &PreparedPargGrammar,
    input: &str,
    collect: bool,
    wire: ShapeWire,
) -> Result<Outcome, String> {
    let mut arena = AstArena::for_input(input.len().max(1 << 12));
    let mut parser =
        PortableParser::with_analysis(&prepared.grammar, input, &mut arena, &prepared.analysis);
    if let Some(table) = &prepared.rule_names {
        parser.set_rule_names(table.clone());
    }
    if collect {
        // The failure-wire entry point only ever runs a failing parse:
        // one collecting derivation instead of the light pass plus the
        // cold label pass (#847).
        parser.set_deferred_failure_labels(false);
    }
    match parser.parse() {
        Ok(raw) => {
            let shaped = crate::portable::parslet_transform::to_parslet_compatible_compact(
                &raw, &mut arena, input,
            );
            let value = crate::parg::suite::ast_to_value(&shaped, &arena, input);
            shape_outcome(value, wire)
        }
        Err(error) if error.is_abort() => Err(crate::parg::PargError::runtime_abort(
            error,
            parser.call_depth_limit_hit(),
        )
        .to_string()),
        Err(error) => {
            let diagnostic = parser.structured_diagnostic(&error);
            let ranked = parser
                .failure_ranks()
                .iter()
                .map(|(p, labels)| (*p, labels.clone()))
                .collect();
            Ok(Outcome::Failed {
                offset: diagnostic.offset,
                ranked,
                diagnostic,
            })
        }
    }
}

fn run(
    grammar_json: *const c_char,
    input: *const c_char,
    collect: bool,
    wire: ShapeWire,
) -> Result<Outcome, String> {
    let grammar_json = unsafe { CStr::from_ptr(grammar_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let input = unsafe { CStr::from_ptr(input) }
        .to_str()
        .map_err(|e| e.to_string())?;
    execute(grammar_json, input, collect, wire)
}

/// A portable grammar decoded and analyzed once, for a caller that
/// parses many inputs against it. The one-shot `parsanol_parg_parse`
/// takes the grammar wire on every call, so the engine decoded and
/// analyzed the same grammar each time (a runtime passing an entry's
/// grammar paid that on every parse). Opaque to C.
pub struct PreparedPargGrammar {
    grammar: Box<Grammar>,
    analysis: std::sync::Arc<crate::portable::parser_analysis::ParserAnalysis>,
    rule_names: Option<std::sync::Arc<Vec<Option<String>>>>,
}

/// Read an optional `rule_names` object (rs#1010) from a grammar wire
/// value: keys are atom ids, values rule names.
fn rule_names_from_value(
    value: &serde_json::Value,
    atom_count: usize,
) -> Option<std::sync::Arc<Vec<Option<String>>>> {
    let map = value.get("rule_names")?.as_object()?;
    if map.is_empty() {
        return None;
    }
    let mut table = vec![None; atom_count];
    for (key, name) in map {
        let index: usize = key.parse().ok()?;
        let name = name.as_str()?.to_string();
        if index < table.len() {
            table[index] = Some(name);
        }
    }
    Some(std::sync::Arc::new(table))
}

impl PreparedPargGrammar {
    /// Decode a bare portable grammar (an artifact entry's `grammar`
    /// object). An artifact envelope is refused: it carries several
    /// entries and a checksum, and is not a grammar.
    fn decode(text: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if value.get("entries").is_some() {
            return Err("expected a portable grammar, got an artifact envelope".into());
        }
        let grammar: Grammar = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        let rule_names = rule_names_from_value(&value, grammar.atoms.len());
        let analysis = std::sync::Arc::new(
            crate::portable::parser_analysis::ParserAnalysis::compute(&grammar),
        );
        Ok(Self {
            grammar: Box::new(grammar),
            analysis,
            rule_names,
        })
    }

    /// An entry of a loaded PACKED artifact (format v2): the entry's
    /// grammar block decodes here, once, with the same construction as
    /// [`Self::decode`].
    fn from_artifact_entry(
        artifact: &crate::parg::PargArtifact,
        entry: &str,
    ) -> Result<Self, String> {
        let grammar = artifact.grammar(entry).map_err(|e| e.to_string())?;
        let rule_names = artifact.rule_name_table(entry);
        let analysis = std::sync::Arc::new(
            crate::portable::parser_analysis::ParserAnalysis::compute(&grammar),
        );
        Ok(Self {
            grammar: Box::new(grammar),
            analysis,
            rule_names,
        })
    }
}

fn to_c(string: String) -> *mut c_char {
    CString::new(string)
        .map(|s| s.into_raw())
        .unwrap_or_else(|_| std::ptr::null_mut())
}

/// The shaped-tree half of the result protocol: the JSON on success,
/// NULL on rejection and on error (which also sets last_error).
fn finish_shape(result: Result<Outcome, String>) -> *mut c_char {
    match result {
        Ok(Outcome::ShapeJson(json)) => {
            c_set_error("");
            to_c(json)
        }
        Ok(_) => {
            c_set_error("");
            std::ptr::null_mut()
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// The binary shaped-tree half of the result protocol: the `PSW1` wire
/// on success (its byte length written to `*out_len`), NULL on rejection
/// and on error (which also sets last_error). The successful buffer is
/// freed with `parsanol_parg_binary_free`.
fn finish_shape_binary(result: Result<Outcome, String>, out_len: *mut usize) -> *mut u8 {
    let report = |length: usize| {
        if !out_len.is_null() {
            unsafe { *out_len = length };
        }
    };
    match result {
        Ok(Outcome::ShapeBinary(bytes)) => {
            c_set_error("");
            let mut bytes = bytes.into_boxed_slice();
            let length = bytes.len();
            let pointer = bytes.as_mut_ptr();
            std::mem::forget(bytes);
            report(length);
            pointer
        }
        Ok(_) => {
            c_set_error("");
            report(0);
            std::ptr::null_mut()
        }
        Err(error) => {
            c_set_error(&error);
            report(0);
            std::ptr::null_mut()
        }
    }
}

/// The failure-wire half of the result protocol: `{offset, ranked}` plus
/// the structured diagnostic fields (`code`, `line`, `column`,
/// `expected`, `rule_path`, `message`, `severity`) on rejection, NULL
/// on success and on error.
fn finish_wire(result: Result<Outcome, String>) -> *mut c_char {
    match result {
        Ok(Outcome::Failed {
            offset,
            ranked,
            diagnostic,
        }) => {
            c_set_error("");
            to_c(
                serde_json::json!({
                    "offset": offset,
                    "ranked": ranked,
                    "code": diagnostic.code,
                    "line": diagnostic.line,
                    "column": diagnostic.column,
                    "expected": diagnostic.expected,
                    "rule_path": diagnostic.rule_path,
                    "message": diagnostic.message,
                    "severity": diagnostic.severity,
                })
                .to_string(),
            )
        }
        Ok(_) => {
            c_set_error("");
            std::ptr::null_mut()
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// Arguments must be valid C strings. Returns shaped-tree JSON (owned;
/// free with `parsanol_parg_free`) or NULL when parsing fails.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse(
    grammar_json: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    finish_shape(run(grammar_json, input, false, ShapeWire::Json))
}

/// # Safety
/// Arguments must be valid C strings. Returns the failure-wire JSON
/// (owned; free with `parsanol_parg_free`) or NULL when parsing succeeds.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_error(
    grammar_json: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    finish_wire(run(grammar_json, input, true, ShapeWire::Json))
}

/// # Safety
/// `grammar_json` must be a non-NULL valid UTF-8 C string holding a
/// portable grammar (an artifact entry's `grammar` object). Returns an
/// owned prepared grammar, or NULL and sets last_error. Decode and
/// analysis happen here, once.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_grammar_prepare(
    grammar_json: *const c_char,
) -> *mut PreparedPargGrammar {
    let result = if grammar_json.is_null() {
        Err("grammar must be non-NULL".to_string())
    } else {
        CStr::from_ptr(grammar_json)
            .to_str()
            .map_err(|e| e.to_string())
            .and_then(PreparedPargGrammar::decode)
    };
    match result {
        Ok(prepared) => {
            c_set_error("");
            Box::into_raw(Box::new(prepared))
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

fn run_prepared(
    prepared: *const PreparedPargGrammar,
    input: *const c_char,
    collect: bool,
    wire: ShapeWire,
) -> Result<Outcome, String> {
    if prepared.is_null() || input.is_null() {
        return Err("prepared grammar and input must be non-NULL".into());
    }
    let input = unsafe { CStr::from_ptr(input) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let prepared = unsafe { &*prepared };
    crate::parg::suite::with_parser_stack(|| parse_prepared_inner(prepared, input, collect, wire))?
}

/// # Safety
/// `prepared` must come from `parsanol_parg_grammar_prepare` and stay
/// alive; `input` must be a valid C string. Same results and ownership
/// as `parsanol_parg_parse`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_prepared(
    prepared: *const PreparedPargGrammar,
    input: *const c_char,
) -> *mut c_char {
    finish_shape(run_prepared(prepared, input, false, ShapeWire::Json))
}

/// # Safety
/// Arguments must be valid C strings; `out_len` must be non-NULL. Returns
/// the binary shaped-tree wire (`PSW1`, owned; its length is written to
/// `*out_len`, free it with `parsanol_parg_binary_free`) or NULL when
/// parsing fails. The JSON wire (`parsanol_parg_parse`) stays the
/// default for existing callers; this door carries the same tree.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_binary(
    grammar_json: *const c_char,
    input: *const c_char,
    out_len: *mut usize,
) -> *mut u8 {
    finish_shape_binary(run(grammar_json, input, false, ShapeWire::Binary), out_len)
}

/// # Safety
/// `prepared` must come from `parsanol_parg_grammar_prepare` (or
/// `parsanol_parg_artifact_prepare`) and stay alive; `input` must be a
/// valid C string; `out_len` must be non-NULL. Same results and
/// ownership as `parsanol_parg_parse_binary`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_prepared_binary(
    prepared: *const PreparedPargGrammar,
    input: *const c_char,
    out_len: *mut usize,
) -> *mut u8 {
    finish_shape_binary(
        run_prepared(prepared, input, false, ShapeWire::Binary),
        out_len,
    )
}

/// # Safety
/// Free a buffer from `parsanol_parg_parse_binary` /
/// `parsanol_parg_parse_prepared_binary` exactly once, with the length
/// it reported.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_binary_free(bytes: *mut u8, len: usize) {
    if !bytes.is_null() {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(bytes, len)));
    }
}

/// # Safety
/// `prepared` must come from `parsanol_parg_grammar_prepare` and stay
/// alive; `input` must be a valid C string. Same results and ownership
/// as `parsanol_parg_error`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_error_prepared(
    prepared: *const PreparedPargGrammar,
    input: *const c_char,
) -> *mut c_char {
    finish_wire(run_prepared(prepared, input, true, ShapeWire::Json))
}

/// # Safety
/// Free a handle returned by `parsanol_parg_grammar_prepare` exactly
/// once, and never use it afterwards.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_grammar_free(prepared: *mut PreparedPargGrammar) {
    if !prepared.is_null() {
        drop(Box::from_raw(prepared));
    }
}

/// # Safety
/// `bytes` must point to `len` readable bytes of a packed artifact
/// (format v2). Returns an owned artifact handle -- the digest over the
/// bytes and the envelope checks ran here -- or NULL and sets the last
/// error.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_load(
    bytes: *const u8,
    len: usize,
) -> *mut crate::parg::PargArtifact {
    let result = if bytes.is_null() {
        Err("artifact bytes must be non-NULL".to_string())
    } else {
        crate::parg::PargArtifact::from_bytes(std::slice::from_raw_parts(bytes, len))
            .map_err(|e| e.to_string())
    };
    match result {
        Ok(artifact) => {
            c_set_error("");
            Box::into_raw(Box::new(artifact))
        }
        Err(error) => {
            c_set_error(&error);
            ptr::null_mut()
        }
    }
}

/// # Safety
/// Free a handle from `parsanol_parg_artifact_load` exactly once, and
/// never use it afterwards.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_free(artifact: *mut crate::parg::PargArtifact) {
    if !artifact.is_null() {
        drop(Box::from_raw(artifact));
    }
}

/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive. Returns the envelope WITHOUT the entry grammar bodies as JSON
/// text (owned; free with `parsanol_parg_free`) -- the members a runtime
/// needs at construction -- or NULL and sets the last error.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_small_envelope_json(
    artifact: *const crate::parg::PargArtifact,
) -> *mut c_char {
    envelope_json(artifact, false)
}

/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive. Returns the WHOLE envelope as JSON text (owned; free with
/// `parsanol_parg_free`) -- on a packed artifact every entry's grammar
/// body decodes here -- or NULL and sets the last error.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_envelope_json(
    artifact: *const crate::parg::PargArtifact,
) -> *mut c_char {
    envelope_json(artifact, true)
}

fn envelope_json(artifact: *const crate::parg::PargArtifact, whole: bool) -> *mut c_char {
    let result = if artifact.is_null() {
        Err("artifact must be non-NULL".to_string())
    } else {
        let artifact = unsafe { &*artifact };
        let value = if whole {
            artifact.envelope_value()
        } else {
            artifact.small_envelope()
        };
        serde_json::to_string(value).map_err(|e| e.to_string())
    };
    match result {
        Ok(json) => {
            c_set_error("");
            to_c(json)
        }
        Err(error) => {
            c_set_error(&error);
            ptr::null_mut()
        }
    }
}

/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive; `entry` must be a valid C string. Returns an owned prepared
/// grammar for the prepared ABI above (`parsanol_parg_parse_prepared`,
/// `parsanol_parg_error_prepared`, `parsanol_parg_grammar_free`), or
/// NULL and sets the last error.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_prepare(
    artifact: *const crate::parg::PargArtifact,
    entry: *const c_char,
) -> *mut PreparedPargGrammar {
    let result = if artifact.is_null() || entry.is_null() {
        Err("artifact and entry must be non-NULL".to_string())
    } else {
        CStr::from_ptr(entry)
            .to_str()
            .map_err(|e| e.to_string())
            .and_then(|entry| PreparedPargGrammar::from_artifact_entry(&*artifact, entry))
    };
    match result {
        Ok(prepared) => {
            c_set_error("");
            Box::into_raw(Box::new(prepared))
        }
        Err(error) => {
            c_set_error(&error);
            ptr::null_mut()
        }
    }
}

/// # Safety
/// `artifact_json` must be a non-NULL valid UTF-8 C string holding a
/// JSON artifact; `out_len` must be non-NULL. The artifact is verified
/// with the JSON load's own tiers, then packed (format v2). Returns an
/// owned buffer of `*out_len` bytes (free with `parsanol_parg_pack_free`),
/// or NULL and sets the last error.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_pack(
    artifact_json: *const c_char,
    out_len: *mut usize,
) -> *mut u8 {
    let result = if artifact_json.is_null() || out_len.is_null() {
        Err("artifact_json and out_len must be non-NULL".to_string())
    } else {
        CStr::from_ptr(artifact_json)
            .to_str()
            .map_err(|e| e.to_string())
            .and_then(|text| crate::parg::PargArtifact::pack(text).map_err(|e| e.to_string()))
    };
    match result {
        Ok(bytes) => {
            c_set_error("");
            let mut bytes = bytes.into_boxed_slice();
            let pointer = bytes.as_mut_ptr();
            unsafe { *out_len = bytes.len() };
            std::mem::forget(bytes);
            pointer
        }
        Err(error) => {
            c_set_error(&error);
            unsafe { *out_len = 0 };
            ptr::null_mut()
        }
    }
}

/// # Safety
/// Free a buffer from `parsanol_parg_pack` exactly once, with the length
/// it reported.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_pack_free(bytes: *mut u8, len: usize) {
    if !bytes.is_null() {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(bytes, len)));
    }
}

/// Parse a checksum-verified artifact entry with an explicit policy:
/// 0 = Strict (the existing default), 1 = Parslet. Returns an owned JSON
/// envelope `{ok:true,shape:...}` or `{ok:false,error:{offset,ranked}}`.
/// Runtime/artifact errors and unknown policies return NULL and set last_error.
/// No recovery captures are fabricated by this API.
///
/// # Safety
/// Artifact, entry and input must be non-NULL valid UTF-8 C strings.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_with_compatibility(
    artifact_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
    compatibility: u32,
) -> *mut c_char {
    parsanol_parg_parse_with_reporter(artifact_json, entry, input, compatibility, 0)
}

/// The envelope of a compatibility parse: `{ok:true,shape}` on
/// acceptance, `{ok:false,error}` on a rejection or a typed abort. The
/// one door both the envelope (`parsanol_parg_parse_with_reporter`) and
/// the loaded-artifact (`parsanol_parg_artifact_parse_with_compatibility`)
/// entries render, so the two cannot drift.
fn compatibility_envelope(
    artifact: &crate::parg::PargArtifact,
    entry: &str,
    input: &str,
    compatibility: crate::portable::parser::ParserCompatibility,
    reporter: crate::portable::parser::FailureReporter,
) -> Result<serde_json::Value, String> {
    match artifact.parse_shape_with_reporter(entry, input, compatibility, reporter) {
        Ok(shape) => Ok(serde_json::json!({"ok": true, "shape": shape})),
        Err(error @ crate::parg::PargError::ParseWire { .. }) => {
            let ranked = match &error {
                crate::parg::PargError::ParseWire { ranked, .. } => ranked.clone(),
                _ => Vec::new(),
            };
            let diagnostic = error
                .diagnostic()
                .expect("a ParseWire error carries a diagnostic");
            Ok(serde_json::json!({"ok": false, "error": {
                "offset": diagnostic.offset,
                "ranked": ranked,
                "code": diagnostic.code,
                "line": diagnostic.line,
                "column": diagnostic.column,
                "expected": diagnostic.expected,
                "rule_path": diagnostic.rule_path,
                "message": diagnostic.message,
                "severity": diagnostic.severity,
            }}))
        }
        Err(crate::parg::PargError::RecursionLimitExceeded { depth, max_depth }) => Ok(
            serde_json::json!({"ok": false, "error": {"category": "recursion_limit", "offset": null, "depth": depth, "max_depth": max_depth}}),
        ),
        Err(crate::parg::PargError::CallDepthLimitExceeded { depth, max_depth }) => Ok(
            serde_json::json!({"ok": false, "error": {"category": "call_depth_limit", "offset": null, "depth": depth, "max_depth": max_depth}}),
        ),
        Err(error) => Err(error.to_string()),
    }
}

/// Parse with explicit compatibility (0 = Strict, 1 = Parslet) and failure
/// reporter (0 = existing default, 1 = Deepest). Deepest retains speculative
/// reporter-visible failures without changing acceptance or memo ordering.
/// Ownership, envelope shape and error handling match
/// `parsanol_parg_parse_with_compatibility`; unknown values return NULL.
///
/// # Safety
/// Artifact, entry and input must be non-NULL valid UTF-8 C strings.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_with_reporter(
    artifact_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
    compatibility: u32,
    reporter: u32,
) -> *mut c_char {
    let result = (|| -> Result<serde_json::Value, String> {
        use crate::portable::parser::{FailureReporter, ParserCompatibility};
        if artifact_json.is_null() || entry.is_null() || input.is_null() {
            return Err("artifact, entry and input must be non-NULL".into());
        }
        let policy = match compatibility {
            0 => ParserCompatibility::Strict,
            1 => ParserCompatibility::Parslet,
            _ => return Err("unknown parsing compatibility policy".into()),
        };
        let reporter = match reporter {
            0 => FailureReporter::Default,
            1 => FailureReporter::Deepest,
            _ => return Err("unknown failure reporter".into()),
        };
        let text = CStr::from_ptr(artifact_json)
            .to_str()
            .map_err(|e| e.to_string())?;
        let entry = CStr::from_ptr(entry).to_str().map_err(|e| e.to_string())?;
        let input = CStr::from_ptr(input).to_str().map_err(|e| e.to_string())?;
        let artifact = crate::parg::PargArtifact::from_json(text).map_err(|e| e.to_string())?;
        compatibility_envelope(&artifact, entry, input, policy, reporter)
    })();
    match result {
        Ok(value) => {
            c_set_error("");
            to_c(value.to_string())
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// The compatibility door of a LOADED packed artifact (the
/// `parsanol_parg_artifact_load` handle): the prepared-artifact path of
/// `parsanol_parg_parse_with_compatibility`. The artifact's checksum ran at
/// load, so a caller that parses many inputs pays no re-verification per
/// call — the same economy `parsanol_parg_artifact_parse_and_bind` gives the
/// bindings ABI.
///
/// `compatibility` names the policy: `"strict"` (the default, and what NULL
/// selects) or `"parslet"`. The envelope is byte-identical to
/// `parsanol_parg_parse_with_compatibility`'s for the same policy
/// (`{ok:true,shape}` on acceptance, `{ok:false,error}` on a rejection or a
/// typed abort); an unknown policy, an artifact/entry error or a runtime
/// error returns NULL and sets the last error.
///
/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive; `input` must be a valid UTF-8 C string (`entry` may be NULL for
/// the artifact's default entry, `compatibility` may be NULL for the
/// default policy). Free a non-NULL result exactly once with
/// `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_parse_with_compatibility(
    artifact: *const crate::parg::PargArtifact,
    entry: *const c_char,
    input: *const c_char,
    compatibility: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<String, String> {
        use crate::portable::parser::{FailureReporter, ParserCompatibility};
        if artifact.is_null() || input.is_null() {
            return Err("artifact and input must be non-NULL".into());
        }
        let policy = if compatibility.is_null() {
            ParserCompatibility::Strict
        } else {
            match CStr::from_ptr(compatibility)
                .to_str()
                .map_err(|e| e.to_string())?
            {
                "strict" => ParserCompatibility::Strict,
                "parslet" => ParserCompatibility::Parslet,
                _ => return Err("unknown parsing compatibility policy".into()),
            }
        };
        let entry = if entry.is_null() {
            None
        } else {
            Some(CStr::from_ptr(entry).to_str().map_err(|e| e.to_string())?)
        };
        let input = CStr::from_ptr(input).to_str().map_err(|e| e.to_string())?;
        let resolved = resolve_entry(&*artifact, entry)?;
        let value = compatibility_envelope(
            &*artifact,
            &resolved,
            input,
            policy,
            FailureReporter::Default,
        )?;
        Ok(value.to_string())
    })();
    finish_string(result)
}

/// # Safety
/// Frees a pointer returned by `parsanol_parg_parse` / `parsanol_parg_error`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
}

/// Lower a checksum-verified PARG artifact to a constrained-decoder
/// grammar form: target `"xgrammar"` (EBNF `name ::= body`) or
/// `"llguidance"` (Lark `name: body`, `start:` prologue). `recovery`
/// (non-zero) lowers each declared resync pattern as an escape
/// alternative at the repetition spine. Rust is the authoritative
/// lowering; Python inherits it through this surface. Returns the
/// owned grammar text (free with `parsanol_parg_free`) or NULL with
/// last_error set — an unsupported construct or a recursive grammar
/// is named, never silently dropped.
///
/// # Safety
/// artifact_json and target must be non-NULL valid UTF-8 C strings.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_export(
    artifact_json: *const c_char,
    target: *const c_char,
    recovery: c_int,
) -> *mut c_char {
    let result = (|| -> Result<String, String> {
        if artifact_json.is_null() || target.is_null() {
            return Err("artifact and target must be non-NULL".into());
        }
        let text = CStr::from_ptr(artifact_json)
            .to_str()
            .map_err(|e| e.to_string())?;
        let target = CStr::from_ptr(target).to_str().map_err(|e| e.to_string())?;
        let target = match target {
            "xgrammar" => ExportTarget::Xgrammar,
            "llguidance" => ExportTarget::Llguidance,
            other => {
                return Err(format!(
                    "unknown export target {other:?} (supported: xgrammar, llguidance)"
                ))
            }
        };
        let artifact = crate::parg::PargArtifact::from_json(text).map_err(|e| e.to_string())?;
        artifact
            .export(target, recovery != 0)
            .map_err(|e| e.message)
    })();
    match result {
        Ok(text) => {
            c_set_error("");
            to_c(text)
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// Emit a render variant against a bound attribute map (rs#459 slice
/// 2 — the graduated generation path). `model_json` is the bound map
/// as JSON text (what `parsanol_parg_parse` returns). Rust is the
/// authoritative lowering; Python inherits it through this surface.
/// Returns the owned string (free with `parsanol_parg_free`) or NULL
/// with last_error set.
///
/// # Safety
/// artifact_json, variant and model_json must be non-NULL valid UTF-8
/// C strings. Free a non-NULL result exactly once with
/// `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_generate(
    artifact_json: *const c_char,
    variant: *const c_char,
    model_json: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<String, String> {
        if artifact_json.is_null() || variant.is_null() || model_json.is_null() {
            return Err("artifact, variant and model must be non-NULL".into());
        }
        let text = CStr::from_ptr(artifact_json)
            .to_str()
            .map_err(|e| e.to_string())?;
        let variant = CStr::from_ptr(variant)
            .to_str()
            .map_err(|e| e.to_string())?;
        let model: serde_json::Value = serde_json::from_str(
            CStr::from_ptr(model_json)
                .to_str()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("model is not valid JSON: {e}"))?;
        let artifact = crate::parg::PargArtifact::from_json(text).map_err(|e| e.to_string())?;
        artifact
            .generate(variant, &model)
            .map_err(|e| e.to_string())
    })();
    match result {
        Ok(text) => {
            c_set_error("");
            to_c(text)
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

fn run_recovering(
    envelope_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
) -> Result<String, String> {
    let envelope_json = unsafe { CStr::from_ptr(envelope_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    // A null entry selects the artifact's default entry.
    let entry = if entry.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(entry) }
                .to_str()
                .map_err(|e| e.to_string())?,
        )
    };
    let input = unsafe { CStr::from_ptr(input) }
        .to_str()
        .map_err(|e| e.to_string())?;

    // The envelope is checksum-verified here, exactly like every other
    // loader — the caller passes the artifact file's bytes unchanged.
    let artifact = load_artifact(envelope_json)?;
    recovering_envelope(&artifact, entry, input)
}

/// The recovery envelope of one parse: `{ok, shape}` on success and the
/// best-effort `{ok:false, partial, error, resyncs, captures,
/// consumed_upto}` wire on failure. The one door both the envelope
/// (`parsanol_parg_parse_recovering`) and the loaded-artifact
/// (`parsanol_parg_artifact_parse_recovering`) entries render, so the two
/// cannot drift.
fn recovering_envelope(
    artifact: &crate::parg::PargArtifact,
    entry: Option<&str>,
    input: &str,
) -> Result<String, String> {
    let resolved = resolve_entry(artifact, entry)?;
    let value = artifact
        .parse_shape_recovering(&resolved, input)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

/// # Safety
/// Arguments must be valid C strings (`entry` may be NULL for the artifact's
/// default entry). Returns the recovery envelope JSON — `{ok, shape}` on
/// success; `{ok:false, partial, error, resyncs, captures, consumed_upto}`
/// on failure, byte-identical to the wasm `parseShapeRecovering` wire.
/// Owned; free with `parsanol_parg_free`. The envelope JSON is
/// checksum-verified before parsing.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_recovering(
    envelope_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    match run_recovering(envelope_json, entry, input) {
        Ok(json) => {
            c_set_error("");
            to_c(json)
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// The recovery door of a LOADED packed artifact (the
/// `parsanol_parg_artifact_load` handle): the prepared-artifact path of
/// `parsanol_parg_parse_recovering`. The artifact's checksum ran at load, so
/// a caller that recovers many inputs pays no re-verification per call.
///
/// The envelope is byte-identical to `parsanol_parg_parse_recovering`'s —
/// `{ok:true,shape}` on acceptance, the best-effort partial/error wire on a
/// rejection (recovery never fails hard on bad input) — and an artifact or
/// entry error returns NULL and sets the last error.
///
/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive; `input` must be a valid UTF-8 C string (`entry` may be NULL for
/// the artifact's default entry). Free a non-NULL result exactly once with
/// `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_parse_recovering(
    artifact: *const crate::parg::PargArtifact,
    entry: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<String, String> {
        if artifact.is_null() || input.is_null() {
            return Err("artifact and input must be non-NULL".into());
        }
        let entry = if entry.is_null() {
            None
        } else {
            Some(CStr::from_ptr(entry).to_str().map_err(|e| e.to_string())?)
        };
        let input = CStr::from_ptr(input).to_str().map_err(|e| e.to_string())?;
        recovering_envelope(&*artifact, entry, input)
    })();
    finish_string(result)
}

// ============================================================================
// Bindings ABI (issue #906, leg 1): a parse that carries the entry's bound
// attribute map across the boundary. The bound map crosses as owned JSON
// text — the same wire the shaped tree uses (parsanol_parg_parse) and the
// same map the wasm `parseAndBind`/`applyBindings` exports render — so a
// runtime turns a parse into its attribute model without a port of the
// bindings runtime. Owned returns are freed with parsanol_parg_free; a
// rejection or error returns NULL and sets `parsanol_c_last_error`.
// ============================================================================

/// The entry a caller named, or the artifact's default: the shared
/// resolution behind the envelope calls and the loaded-artifact doors
/// (NULL entry = default).
fn resolve_entry(
    artifact: &crate::parg::PargArtifact,
    entry: Option<&str>,
) -> Result<String, String> {
    match entry {
        Some(name) => Ok(name.to_string()),
        None => artifact
            .default_entry()
            .or_else(|| artifact.entry_names().first().copied())
            .map(|name| name.to_string())
            .ok_or_else(|| "envelope has no entries".to_string()),
    }
}

/// The owned-JSON-text tail of the bindings calls: the payload on
/// success (with a clean last_error), NULL and the message on failure.
fn finish_string(result: Result<String, String>) -> *mut c_char {
    match result {
        Ok(text) => {
            c_set_error("");
            to_c(text)
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// The checksum-verified envelope load of the bindings calls.
fn load_artifact(envelope_json: &str) -> Result<crate::parg::PargArtifact, String> {
    crate::parg::PargArtifact::from_json(envelope_json).map_err(|e| e.to_string())
}

fn parse_and_bind_run(
    envelope_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
) -> Result<String, String> {
    if envelope_json.is_null() || input.is_null() {
        return Err("envelope and input must be non-NULL".into());
    }
    let envelope = unsafe { CStr::from_ptr(envelope_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let entry = if entry.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(entry) }
                .to_str()
                .map_err(|e| e.to_string())?,
        )
    };
    let input = unsafe { CStr::from_ptr(input) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let artifact = load_artifact(envelope)?;
    let resolved = resolve_entry(&artifact, entry)?;
    let bound = artifact
        .parse_and_bind(&resolved, input)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&bound).map_err(|e| e.to_string())
}

fn apply_bindings_run(
    envelope_json: *const c_char,
    entry: *const c_char,
    shape_json: *const c_char,
) -> Result<String, String> {
    if envelope_json.is_null() || shape_json.is_null() {
        return Err("envelope and shape must be non-NULL".into());
    }
    let envelope = unsafe { CStr::from_ptr(envelope_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let entry = if entry.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(entry) }
                .to_str()
                .map_err(|e| e.to_string())?,
        )
    };
    let shape_json = unsafe { CStr::from_ptr(shape_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    let artifact = load_artifact(envelope)?;
    let resolved = resolve_entry(&artifact, entry)?;
    let shape =
        crate::ffi::shared::decode_binding_shape(shape_json).map_err(|error| match error {
            crate::ffi::shared::ShapeDecodeError::DepthLimit { depth } => format!(
                "binding shape exceeds the JSON container depth budget (depth {depth} > {})",
                crate::ffi::shared::MAX_SHAPE_JSON_DEPTH
            ),
            crate::ffi::shared::ShapeDecodeError::Invalid(message) => message,
        })?;
    let bound = artifact
        .apply_bindings(&resolved, &shape)
        .map_err(|e| e.to_string())?;
    serde_json::to_string(&bound).map_err(|e| e.to_string())
}

/// Parse `input` against a checksum-verified artifact envelope and apply
/// the entry's bindings: the bound attribute map as owned JSON text
/// (free with `parsanol_parg_free`). `entry` may be NULL for the
/// artifact's default entry. A rejected input or an artifact/entry
/// error returns NULL and sets the last error — a rejection renders the
/// failure wire's diagnosis (the offset/line/column/expected set).
///
/// # Safety
/// `envelope_json` and `input` must be valid UTF-8 C strings (`entry`
/// may be NULL). Free a non-NULL result exactly once with
/// `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_parse_and_bind(
    envelope_json: *const c_char,
    entry: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    finish_string(parse_and_bind_run(envelope_json, entry, input))
}

/// Apply an entry's bindings to an ALREADY parsed parsanol-shape tree —
/// the shape JSON `parsanol_parg_parse` returned. The bound attribute
/// map as owned JSON text (free with `parsanol_parg_free`). `entry` may
/// be NULL for the artifact's default entry. The shape may be deep: the
/// decoder carries the same explicit structural budget (512 containers)
/// as the wasm `applyBindings` export.
///
/// # Safety
/// `envelope_json` and `shape_json` must be valid UTF-8 C strings
/// (`entry` may be NULL). Free a non-NULL result exactly once with
/// `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_apply_bindings(
    envelope_json: *const c_char,
    entry: *const c_char,
    shape_json: *const c_char,
) -> *mut c_char {
    finish_string(apply_bindings_run(envelope_json, entry, shape_json))
}

/// The parse-and-bind of a LOADED packed artifact (the
/// `parsanol_parg_artifact_load` handle): the prepared-artifact path of
/// the bindings ABI — an entry's grammar decodes once, on the first
/// parse, and the artifact's checksum ran at load. Same wire, ownership
/// and error protocol as `parsanol_parg_parse_and_bind`.
///
/// # Safety
/// `artifact` must come from `parsanol_parg_artifact_load` and stay
/// alive; `input` must be a valid UTF-8 C string (`entry` may be NULL).
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_artifact_parse_and_bind(
    artifact: *const crate::parg::PargArtifact,
    entry: *const c_char,
    input: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<String, String> {
        if artifact.is_null() || input.is_null() {
            return Err("artifact and input must be non-NULL".into());
        }
        let entry = if entry.is_null() {
            None
        } else {
            Some(CStr::from_ptr(entry).to_str().map_err(|e| e.to_string())?)
        };
        let input = CStr::from_ptr(input).to_str().map_err(|e| e.to_string())?;
        let resolved = resolve_entry(&*artifact, entry)?;
        let bound = (*artifact)
            .parse_and_bind(&resolved, input)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&bound).map_err(|e| e.to_string())
    })();
    finish_string(result)
}

// ============================================================================
// Canonical gate and reverse writer ABI (issue #906, legs 2 and 3): the
// engine halves a runtime calls instead of porting either. A value map
// crosses as JSON text in both directions, so the gate is one call
// (`parsanol_parg_canonical_json` / `parsanol_parg_canonical_sha256` carry
// RFC 8785 + sha256) and the writer is one call
// (`parsanol_parg_render_templates` renders a value map through the
// emission templates keyed by its attributes). Same ownership and error
// protocol as the bindings ABI above.
// ============================================================================

/// The JSON-text argument of the canonical-gate calls: a non-NULL UTF-8
/// C string decoding to one value tree.
fn value_argument(name: &str, json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err(format!("{name} must be non-NULL"));
    }
    let text = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|error| error.to_string())?;
    serde_json::from_str(text).map_err(|error| format!("{name} is not valid JSON: {error}"))
}

/// The RFC 8785 (JCS) canonical JSON of a value tree: object keys sorted
/// by UTF-16 code unit at every depth, no whitespace, floats in the
/// ECMAScript spelling. This is the cross-runtime canonical form — every
/// runtime's canonicalizer reproduces these bytes for the same value map
/// — and it is NOT the artifact checksum's canonicalization.
///
/// # Safety
/// `value_json` must be a valid UTF-8 C string holding one JSON value.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_canonical_json(value_json: *const c_char) -> *mut c_char {
    finish_string(value_argument("value", value_json).and_then(|value| {
        crate::parg::canonical::canonical_json(&value).map_err(|error| error.to_string())
    }))
}

/// The lowercase hex sha256 of [`parsanol_parg_canonical_json`]: the
/// canonical gate a runtime checks its own value map against.
///
/// # Safety
/// `value_json` must be a valid UTF-8 C string holding one JSON value.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_canonical_sha256(value_json: *const c_char) -> *mut c_char {
    finish_string(value_argument("value", value_json).and_then(|value| {
        crate::parg::canonical::canonical_sha256(&value).map_err(|error| error.to_string())
    }))
}

fn render_templates_run(
    values_json: *const c_char,
    templates_json: *const c_char,
) -> Result<String, String> {
    if values_json.is_null() || templates_json.is_null() {
        return Err("values and templates must be non-NULL".into());
    }
    let values = unsafe { CStr::from_ptr(values_json) }
        .to_str()
        .map_err(|error| error.to_string())?;
    let templates = unsafe { CStr::from_ptr(templates_json) }
        .to_str()
        .map_err(|error| error.to_string())?;
    crate::parg::writer::render_templates_json(values, templates).map_err(|error| error.to_string())
}

/// The reverse writer: render a value map (`values_json`) through the
/// emission templates keyed by its attributes (`templates_json`, the
/// object `{"attribute": "{field} ..."}`), in the map's own order — the
/// text a writer emits for a model, and the half of GetPut a runtime
/// checks by parsing the result again. A value with no template, or a
/// template naming a field the captures do not carry, returns NULL and
/// sets the last error: the writer never drops a value silently.
///
/// # Safety
/// `values_json` and `templates_json` must be valid UTF-8 C strings.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_render_templates(
    values_json: *const c_char,
    templates_json: *const c_char,
) -> *mut c_char {
    finish_string(render_templates_run(values_json, templates_json))
}

// ============================================================================
// Normative text export ABI (parsanol-rs#902): a sealed artifact rendered as
// the grammar document published beside it. Same ownership and error
// protocol as the canonical-gate ABI above.
// ============================================================================

fn export_text_run(envelope_json: *const c_char, format: *const c_char) -> Result<String, String> {
    if envelope_json.is_null() || format.is_null() {
        return Err("envelope and format must be non-NULL".into());
    }
    let envelope = unsafe { CStr::from_ptr(envelope_json) }
        .to_str()
        .map_err(|error| error.to_string())?;
    let format = unsafe { CStr::from_ptr(format) }
        .to_str()
        .map_err(|error| error.to_string())?;
    crate::ffi::shared::export_text_json(envelope, format)
}

/// The normative text export: `envelope_json` (an artifact envelope) rendered
/// in `format` — `"abnf"` (RFC 5234 with RFC 7405 `%i`/`%s` strings) or
/// `"ebnf"` (the W3C XML notation). A pure function of the envelope: the same
/// artifact bytes render byte-identical text, the `##` doc comments and the
/// artifact-checksum header included. The envelope renders as given — this
/// door verifies no checksum (the loaders do). Returns the owned text (free
/// with `parsanol_parg_free`) or NULL with last_error set: an unknown format,
/// or a construct no dialect spells, is named — never silently dropped.
///
/// # Safety
/// envelope_json and format must be non-NULL valid UTF-8 C strings.
/// Free a non-NULL result exactly once with `parsanol_parg_free`.
#[no_mangle]
pub unsafe extern "C" fn parsanol_parg_export_text(
    envelope_json: *const c_char,
    format: *const c_char,
) -> *mut c_char {
    finish_string(export_text_run(envelope_json, format))
}

// ============================================================================
// Constrained-decoding mask ABI (rs#530, additive): a TokenOracle/MaskEmitter
// handle per artifact entry + tokenizer vocabulary. `parsanol_mask_step`
// returns the next-step token bitmask in the llguidance wire format (bit i of
// word i/32, little-endian u32 words) — byte-identical to
// `TokenBitmask::to_wire`. Owned masks are freed with the existing
// `parsanol_parg_free`; handles with `parsanol_mask_free`.
// ============================================================================

/// Opaque handle to a constrained-decoding mask emitter (rs#530). Build
/// with `parsanol_mask_open`, step with `parsanol_mask_step`, release
/// with `parsanol_mask_free`. Usable from any thread: the session
/// oracle (which owns the artifact) sits behind a mutex, so concurrent
/// steps serialize — the runtimes call from one decode thread. The
/// oracle is STATEFUL (rs#743): the session memo cache is built once
/// here and shared across every candidate parse of every step, so a
/// mask no longer rebuilds the vocabulary and re-runs the recovery
/// pipeline per token.
pub struct ParsanolMask {
    oracle: std::sync::Mutex<crate::constrain::SessionOracle>,
}

/// Open a mask-emitter handle over a checksum-verified artifact entry and
/// a tokenizer vocabulary. `entry` may be NULL for the artifact's default
/// entry. `vocab_json` may be NULL to derive the vocabulary from the
/// artifact's terminal vocabulary (ids 1..n by sorted terminal order);
/// otherwise it is `[{"id": u64, "text": str}, ...]`. Returns NULL with
/// `parsanol_c_last_error` set on any failure (bad JSON, checksum
/// rejection, unknown entry, bad vocabulary, or an invalid regex terminal
/// in the entry's grammar — rs#1237: an invalid `Re` pattern is refused
/// here with a named error instead of opening a silently-dead session).
/// Free with `parsanol_mask_free`.
///
/// # Safety
/// artifact_json (and entry/vocab_json when non-NULL) must be valid
/// UTF-8 NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_open(
    artifact_json: *const c_char,
    entry: *const c_char,
    vocab_json: *const c_char,
) -> *mut ParsanolMask {
    let result = (|| -> Result<ParsanolMask, String> {
        if artifact_json.is_null() {
            return Err("artifact must be non-NULL".into());
        }
        let text = CStr::from_ptr(artifact_json)
            .to_str()
            .map_err(|_| "artifact is not valid UTF-8".to_string())?;
        let entry = if entry.is_null() {
            None
        } else {
            Some(
                CStr::from_ptr(entry)
                    .to_str()
                    .map_err(|_| "entry is not valid UTF-8".to_string())?,
            )
        };
        let vocab = if vocab_json.is_null() {
            None
        } else {
            Some(
                CStr::from_ptr(vocab_json)
                    .to_str()
                    .map_err(|_| "vocabulary is not valid UTF-8".to_string())?,
            )
        };
        let oracle = crate::constrain::SessionOracle::open_wire(text, entry, vocab)?;
        Ok(ParsanolMask {
            oracle: std::sync::Mutex::new(oracle),
        })
    })();
    match result {
        Ok(mask) => {
            c_set_error("");
            Box::into_raw(Box::new(mask))
        }
        Err(error) => {
            c_set_error(&error);
            std::ptr::null_mut()
        }
    }
}

/// Decode the `(text, len)` prefix argument shared by the mask step
/// entries: NULL or 0 is the empty prefix; invalid UTF-8 fails the call.
unsafe fn mask_prefix<'a>(text: *const c_char, len: usize) -> Result<&'a str, c_int> {
    if text.is_null() || len == 0 {
        return Ok("");
    }
    std::str::from_utf8(std::slice::from_raw_parts(text.cast::<u8>(), len)).map_err(|_| {
        c_set_error("prefix text is not valid UTF-8");
        PARSANOL_ERROR_PARSE_FAILED
    })
}

/// The next-step bitmask at `text` (the consumed text so far): the
/// llguidance wire exactly as `TokenBitmask::to_wire` emits it —
/// `ceil(vocab_size / 32)` little-endian u32 words, bit i of word i/32 =
/// token i allowed. Writes the buffer pointer and its byte length
/// (the wire length, without the terminator) through `out_mask` /
/// `out_len`. An empty or drained mask is a valid all-zero buffer.
///
/// The buffer is a true CString allocation (NUL-terminated) but packed
/// bit words legitimately contain interior NUL bytes: always read
/// exactly `*out_len` bytes and never treat the pointer as a C string.
/// Free it exactly once with `parsanol_parg_free`.
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
/// - `text` must be valid for reads of `len` bytes (NULL or 0 = the
///   empty prefix)
/// - `out_mask`/`out_len` must be valid writable pointers
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_step(
    mask: *const ParsanolMask,
    text: *const c_char,
    len: usize,
    out_mask: *mut *mut c_char,
    out_len: *mut usize,
) -> c_int {
    if mask.is_null() || out_mask.is_null() || out_len.is_null() {
        c_set_error("null mask handle or out pointer");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    let prefix = match mask_prefix(text, len) {
        Ok(p) => p,
        Err(rc) => return rc,
    };
    let handle = &*mask;
    // The session oracle serializes across threads (the mutex); a
    // poisoned lock means a step panicked mid-parse — report the
    // failure rather than reuse a possibly-inconsistent cache.
    let mut oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let mut buffer = oracle.mask_for_wire(prefix);
    *out_len = buffer.len();
    buffer.push(0); // the NUL terminator the shared free fn expects
    *out_mask = CString::from_vec_unchecked(buffer).into_raw();
    c_set_error("");
    PARSANOL_OK
}

/// The per-step mask into a CALLER buffer (rs#1079): the same bytes
/// `parsanol_mask_step` returns (little-endian u32 words, interior NULs
/// are wire content, no terminator), written directly to `out_buf` —
/// no allocation per step, nothing to free.
///
/// Writes at most `out_cap` bytes and reports the wire's full byte
/// length (a multiple of 4) through `out_len`. When `out_cap` is
/// smaller than the wire nothing is written and the call returns
/// `PARSANOL_ERROR_BUFFER_TOO_SMALL`; retry with `out_cap >= *out_len`.
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
/// - `text` must be valid for reads of `len` bytes (NULL or 0 = the
///   empty prefix)
/// - `out_buf` must be valid for writes of `out_cap` bytes (when
///   `out_cap` > 0)
/// - `out_len` must be a valid writable pointer
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_step_into(
    mask: *const ParsanolMask,
    text: *const c_char,
    len: usize,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    if mask.is_null() || out_len.is_null() || (out_cap > 0 && out_buf.is_null()) {
        c_set_error("null mask handle or out pointer");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    let prefix = match mask_prefix(text, len) {
        Ok(p) => p,
        Err(rc) => return rc,
    };
    let handle = &*mask;
    let mut oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let out: &mut [u8] = if out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_buf, out_cap)
    };
    let needed = oracle.mask_for_wire_into(prefix, out);
    *out_len = needed;
    if out_cap < needed {
        c_set_error("mask buffer too small");
        return PARSANOL_ERROR_BUFFER_TOO_SMALL;
    }
    c_set_error("");
    PARSANOL_OK
}

/// The incremental token step (rs#1168): append the chosen token's text to
/// the session's own prefix and write the next-step mask for the extended
/// prefix into `out_buf` — the same bytes `parsanol_mask_step_into` returns
/// for `previous_prefix + token` (little-endian u32 words, no terminator).
/// Only the token is read: the session's prefix is extended in place, so
/// the step is flat in the prefix length.
///
/// `out_buf`/`out_cap`/`out_len` behave exactly as in
/// `parsanol_mask_step_into` (the full wire length is always reported; a
/// short buffer is refused with `PARSANOL_ERROR_BUFFER_TOO_SMALL` and — for
/// this entry only — the prefix is NOT advanced, so a sizing call with
/// `out_cap == 0` can be retried).
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
/// - `text` must be valid for reads of `len` bytes (NULL or 0 = the empty
///   token: the mask at the current prefix)
/// - `out_buf` must be valid for writes of `out_cap` bytes (when
///   `out_cap` > 0)
/// - `out_len` must be a valid writable pointer
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_advance_into(
    mask: *const ParsanolMask,
    text: *const c_char,
    len: usize,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    if mask.is_null() || out_len.is_null() || (out_cap > 0 && out_buf.is_null()) {
        c_set_error("null mask handle or out pointer");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    let token = match mask_prefix(text, len) {
        Ok(t) => t,
        Err(rc) => return rc,
    };
    let handle = &*mask;
    let mut oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let out: &mut [u8] = if out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_buf, out_cap)
    };
    let needed = oracle.mask_advance_into(token, out);
    *out_len = needed;
    if out_cap < needed {
        c_set_error("mask buffer too small");
        return PARSANOL_ERROR_BUFFER_TOO_SMALL;
    }
    c_set_error("");
    PARSANOL_OK
}

/// Re-target a live mask session to a new artifact entry over its
/// committed prefix (rs#1231): the runtime grammar-evolution door an
/// agentic tool-schema change takes mid-generation.
///
/// The committed prefix is the text the session last stepped
/// (`parsanol_mask_step[_into]`) or advanced past
/// (`parsanol_mask_advance_into`). The new entry is decoded with the
/// session's own vocabulary (no vocabulary argument) and the committed
/// prefix is re-validated against it. On success the session is
/// re-targeted and the next-step mask at the committed prefix is written
/// to `out_buf` — the same window `parsanol_mask_step_into` writes, with
/// the same buffer rule: `out_len` reports the wire's full byte length
/// (unchanged by an update: the vocabulary is fixed) and a short
/// `out_cap` returns `PARSANOL_ERROR_BUFFER_TOO_SMALL` with the session
/// NOT updated.
///
/// On any failure the session stays on its old grammar, unchanged, and
/// nothing is written to `out_buf`: `PARSANOL_ERROR_PARSE_FAILED` for a
/// committed prefix the new grammar rejects — `parsanol_c_last_error()`
/// then names the byte position in the committed prefix where the new
/// grammar's parse fails — or `PARSANOL_ERROR_INVALID_JSON` for an
/// artifact or entry that does not open, with the error text naming the
/// reason.
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
/// - `artifact_json` (and `entry` when non-NULL) must be valid UTF-8
///   NUL-terminated C strings
/// - `out_buf` must be valid for writes of `out_cap` bytes (when
///   `out_cap` > 0)
/// - `out_len` must be a valid writable pointer
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_update(
    mask: *mut ParsanolMask,
    artifact_json: *const c_char,
    entry: *const c_char,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    if mask.is_null()
        || artifact_json.is_null()
        || out_len.is_null()
        || (out_cap > 0 && out_buf.is_null())
    {
        c_set_error("null mask handle, artifact or out pointer");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    let artifact = match CStr::from_ptr(artifact_json).to_str() {
        Ok(text) => text,
        Err(_) => {
            c_set_error("artifact is not valid UTF-8");
            return PARSANOL_ERROR_INVALID_JSON;
        }
    };
    let entry = if entry.is_null() {
        None
    } else {
        match CStr::from_ptr(entry).to_str() {
            Ok(name) => Some(name),
            Err(_) => {
                c_set_error("entry is not valid UTF-8");
                return PARSANOL_ERROR_INVALID_JSON;
            }
        }
    };
    let handle = &*mask;
    let mut oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let out: &mut [u8] = if out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_buf, out_cap)
    };
    match oracle.update_wire_into(artifact, entry, out) {
        Ok(needed) => {
            *out_len = needed;
            if out_cap < needed {
                c_set_error("mask buffer too small");
                return PARSANOL_ERROR_BUFFER_TOO_SMALL;
            }
            c_set_error("");
            PARSANOL_OK
        }
        Err(error) => {
            *out_len = oracle.wire_len();
            c_set_error(&error.to_string());
            match error {
                crate::constrain::SessionUpdateError::Open(_) => PARSANOL_ERROR_INVALID_JSON,
                crate::constrain::SessionUpdateError::PrefixRejected { .. }
                | crate::constrain::SessionUpdateError::PrefixAborted => {
                    PARSANOL_ERROR_PARSE_FAILED
                }
            }
        }
    }
}

/// The forced-token advance step (rs#1229): append `text` to the session's
/// own prefix (`len == 0` is the state at the current prefix), then append
/// the tokens the grammar forces — the vocabulary tokens spelling the
/// allowed set's longest common prefix (the forced byte/char prefix) —
/// until the next branching state or `max_forced` forced tokens. Writes the
/// mask at the final state into `out_buf` (the same bytes
/// `parsanol_mask_advance_into` returns at that prefix) and reports the
/// forced run through `out_result`: a JSON object `{"tokens":[id,...],
/// "text":"...","count":N,"truncated":bool}` in a fresh C-string (free it
/// with `parsanol_parg_free`; NULL on failure).
///
/// `out_buf`/`out_cap`/`out_len` behave as in `parsanol_mask_advance_into`:
/// a short buffer is refused with `PARSANOL_ERROR_BUFFER_TOO_SMALL` and the
/// prefix is NOT advanced, so a sizing call with `out_cap == 0` can be
/// retried.
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
/// - `text` must be valid for reads of `len` bytes (NULL or 0 = the empty
///   token: the state at the current prefix)
/// - `out_buf` must be valid for writes of `out_cap` bytes (when
///   `out_cap` > 0)
/// - `out_len` and `out_result` must be valid writable pointers
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_advance_forced_into(
    mask: *const ParsanolMask,
    text: *const c_char,
    len: usize,
    max_forced: usize,
    out_buf: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
    out_result: *mut *mut c_char,
) -> c_int {
    if mask.is_null()
        || out_len.is_null()
        || out_result.is_null()
        || (out_cap > 0 && out_buf.is_null())
    {
        c_set_error("null mask handle or out pointer");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    *out_result = std::ptr::null_mut();
    let token = match mask_prefix(text, len) {
        Ok(t) => t,
        Err(rc) => return rc,
    };
    let handle = &*mask;
    let mut oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let out: &mut [u8] = if out_cap == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(out_buf, out_cap)
    };
    let needed = oracle.wire_len();
    match oracle.mask_advance_forced_into(token, max_forced, out) {
        Ok(run) => {
            *out_len = needed;
            let json = serde_json::json!({
                "tokens": run.tokens,
                "text": run.text,
                "count": run.count,
                "truncated": run.truncated,
            });
            *out_result = to_c(json.to_string());
            if (*out_result).is_null() {
                c_set_error("forced result serialization failed");
                return PARSANOL_ERROR_PARSE_FAILED;
            }
            c_set_error("");
            PARSANOL_OK
        }
        Err(needed) => {
            *out_len = needed;
            c_set_error("mask buffer too small");
            PARSANOL_ERROR_BUFFER_TOO_SMALL
        }
    }
}

/// Whether the session's current prefix parses completely (rs#1237):
/// the accepting state the stop-token policy needs. Returns `1` when the
/// prefix of the session's latest step (`parsanol_mask_step[_into]`,
/// `parsanol_mask_advance_into`, `parsanol_mask_advance_forced_into` or
/// `parsanol_mask_update`) parses fully, `0` otherwise; a null handle is
/// refused with `PARSANOL_ERROR_NULL_POINTER` (and the error set). The
/// step's own prefix parse already produced the verdict, so the query
/// runs no parse and costs nothing per step.
///
/// # Safety
/// - `mask` must come from `parsanol_mask_open` and not be freed
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_accepting(mask: *const ParsanolMask) -> c_int {
    if mask.is_null() {
        c_set_error("null mask handle");
        return PARSANOL_ERROR_NULL_POINTER;
    }
    let handle = &*mask;
    let oracle = match handle.oracle.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    c_set_error("");
    if oracle.prefix_accepting() {
        1
    } else {
        0
    }
}

/// Release a mask handle from `parsanol_mask_open`. Safe with NULL
/// (no-op). The handle is not the mask buffers: those belong to the
/// caller after `parsanol_mask_step` and free with `parsanol_parg_free`.
///
/// # Safety
/// `mask` must be a pointer returned by `parsanol_mask_open` that has
/// not been freed already.
#[no_mangle]
pub unsafe extern "C" fn parsanol_mask_free(mask: *mut ParsanolMask) {
    if !mask.is_null() {
        drop(Box::from_raw(mask));
    }
}

/// Shut down the calling thread's reusable parser worker and join it
/// (parsanol-rs#1106, parsanol-ruby#790).
///
/// The portable parse entries dispatch on a per-thread reusable worker;
/// at process teardown its thread-local destructor can only detach it,
/// which on Windows races the DLL unload. Hosts call this at a safe
/// point before exit (a Ruby end proc) so the worker is joined while the
/// loader lock is free; the next dispatch on the thread spawns a fresh
/// worker. A thread with no worker, or a second call, is a no-op.
///
/// # Safety
/// Takes no pointers; safe to call from any thread at any time.
#[no_mangle]
pub unsafe extern "C" fn parsanol_c_shutdown_parser_worker() {
    crate::portable::parser::shutdown_parser_worker();
}

// ============================================================================
// JSON Schema / regex lowering ABI (rs#1227): JSON Schema (JSON text) in,
// a checksummed PARG artifact (JSON text) out — the `mask_open` /
// `parg_artifact_load` front door for the JSON Schema-native serving
// stacks. Same ownership and error protocol as the export ABI above.
// ============================================================================

fn json_schema_to_parg_run(schema_json: *const c_char) -> Result<String, String> {
    if schema_json.is_null() {
        return Err("schema must be non-NULL".into());
    }
    let text = unsafe { CStr::from_ptr(schema_json) }
        .to_str()
        .map_err(|e| e.to_string())?;
    // A lowering bug must surface as an error string, never unwind across
    // the C ABI (which aborts the host).
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::jsonschema::lower_to_json(text)
    }))
    .map_err(|_| "internal JSON Schema lowering error".to_string())?
    .map_err(|e| e.to_string())
}

/// Lower a JSON Schema (JSON text) to a checksummed PARG artifact (JSON
/// text): the artifact loads with `parsanol_mask_open` (NULL entry/vocab)
/// or `parsanol_parg_artifact_load`, and parses in every runtime. A
/// construct outside the exact subset fails loudly: NULL with
/// `parsanol_c_last_error` set, naming the construct and schema path.
/// Returns the owned artifact text (free with `parsanol_parg_free`).
///
/// # Safety
/// `schema_json` must be a non-NULL valid UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn parsanol_jsonschema_to_parg(schema_json: *const c_char) -> *mut c_char {
    finish_string(json_schema_to_parg_run(schema_json))
}

fn regex_to_parg_run(pattern: *const c_char) -> Result<String, String> {
    if pattern.is_null() {
        return Err("pattern must be non-NULL".into());
    }
    let text = unsafe { CStr::from_ptr(pattern) }
        .to_str()
        .map_err(|e| e.to_string())?;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::jsonschema::lower_regex_to_json(text)
    }))
    .map_err(|_| "internal regex lowering error".to_string())?
    .map_err(|e| e.to_string())
}

/// Lower a regex to a checksummed PARG artifact (JSON text) whose
/// `main` entry matches the strings the pattern matches in their
/// entirety (full-match semantics; `$` is end of text). Returns the
/// owned artifact text (free with `parsanol_parg_free`), or NULL with
/// `parsanol_c_last_error` set (look-around, back-references and
/// byte-mode classes are named).
///
/// # Safety
/// `pattern` must be a non-NULL valid UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn parsanol_regex_to_parg(pattern: *const c_char) -> *mut c_char {
    finish_string(regex_to_parg_run(pattern))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn test_jsonschema_and_regex_to_parg() {
        let schema = CString::new(
            r#"{"type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"]}"#,
        )
        .unwrap();
        let artifact = unsafe { parsanol_jsonschema_to_parg(schema.as_ptr()) };
        assert!(!artifact.is_null(), "lowering failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let text = unsafe { CStr::from_ptr(artifact) }
            .to_str()
            .unwrap()
            .to_string();
        let loaded = crate::parg::PargArtifact::from_json(&text).expect("artifact loads");
        assert!(loaded.parse_shape("main", r#"{"a": 1}"#).is_ok());
        assert!(loaded.parse_shape("main", r#"{"a": "x"}"#).is_err());
        unsafe { parsanol_parg_free(artifact) };

        let bad = CString::new(r#"{"type": "array", "uniqueItems": true}"#).unwrap();
        let artifact = unsafe { parsanol_jsonschema_to_parg(bad.as_ptr()) };
        assert!(artifact.is_null());
        let error = unsafe { CStr::from_ptr(parsanol_c_last_error()) }
            .to_str()
            .unwrap()
            .to_string();
        assert!(error.contains("uniqueItems"), "{error}");

        let pattern = CString::new("(ab|cd)+").unwrap();
        let artifact = unsafe { parsanol_regex_to_parg(pattern.as_ptr()) };
        assert!(!artifact.is_null());
        let text = unsafe { CStr::from_ptr(artifact) }
            .to_str()
            .unwrap()
            .to_string();
        let loaded = crate::parg::PargArtifact::from_json(&text).expect("artifact loads");
        assert!(loaded.parse_shape("main", "abcdab").is_ok());
        assert!(loaded.parse_shape("main", "ac").is_err());
        unsafe { parsanol_parg_free(artifact) };
    }

    #[test]
    fn test_version() {
        let version = parsanol_version();
        let version_str = unsafe { CStr::from_ptr(version) }.to_str().unwrap();
        assert!(!version_str.is_empty());
    }

    /// A minimal checksum-valid envelope around one Str grammar.
    fn minimal_envelope() -> String {
        let envelope = serde_json::json!({
            "shape": "parsanol-tree/v2",
            "grammar": "Demo",
            "version": "1.0.0",
            "default_entry": "main",
            "entries": {
                "main": {
                    "root": "main",
                    "grammar": {"root": 0, "atoms": [{"Str": {"pattern": "ab"}}]}
                }
            }
        });
        let checksum = crate::parg::checksum_hex(&envelope).expect("checksum");
        let mut payload = envelope;
        payload["checksum"] = serde_json::Value::String(checksum);
        payload.to_string()
    }

    #[test]
    fn test_parg_parse_recovering_roundtrip() {
        let envelope = CString::new(minimal_envelope()).unwrap();
        let entry = CString::new("main").unwrap();

        let input = CString::new("ab").unwrap();
        let ok = unsafe {
            parsanol_parg_parse_recovering(envelope.as_ptr(), entry.as_ptr(), input.as_ptr())
        };
        assert!(!ok.is_null());
        let ok_str = unsafe { CStr::from_ptr(ok) }.to_string_lossy().into_owned();
        assert!(ok_str.contains(r#""ok":true"#), "ok wire: {ok_str}");
        unsafe { parsanol_parg_free(ok) };

        // A NULL entry selects the default entry.
        let ok_default = unsafe {
            parsanol_parg_parse_recovering(envelope.as_ptr(), std::ptr::null(), input.as_ptr())
        };
        assert!(!ok_default.is_null());
        unsafe { parsanol_parg_free(ok_default) };

        let bad = CString::new("zz").unwrap();
        let failed = unsafe {
            parsanol_parg_parse_recovering(envelope.as_ptr(), entry.as_ptr(), bad.as_ptr())
        };
        assert!(!failed.is_null(), "recovery never fails hard");
        let failed_str = unsafe { CStr::from_ptr(failed) }
            .to_string_lossy()
            .into_owned();
        assert!(failed_str.contains(r#""ok":false"#), "wire: {failed_str}");
        unsafe { parsanol_parg_free(failed) };

        // A tampered envelope is rejected by the checksum gate.
        let tampered =
            CString::new(minimal_envelope().replace("parsanol-tree/v2", "parsanol-tree/v3"))
                .unwrap();
        assert!(unsafe {
            parsanol_parg_parse_recovering(tampered.as_ptr(), entry.as_ptr(), input.as_ptr())
        }
        .is_null());
    }

    #[test]
    fn test_grammar_new_and_free() {
        let json =
            CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "hello"}}]}"#).unwrap();
        let grammar = unsafe { parsanol_grammar_new(json.as_ptr()) };
        assert!(!grammar.is_null());
        unsafe { parsanol_grammar_free(grammar) };
    }

    #[test]
    fn test_grammar_new_null() {
        let grammar = unsafe { parsanol_grammar_new(ptr::null()) };
        assert!(grammar.is_null());
    }

    #[test]
    fn test_parse_simple() {
        let json =
            CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "hello"}}]}"#).unwrap();
        let grammar = unsafe { parsanol_grammar_new(json.as_ptr()) };
        assert!(!grammar.is_null());

        // Parse succeeds only if the entire input is consumed
        let input = CString::new("hello").unwrap();
        let result = unsafe { parsanol_parse_simple(grammar, input.as_ptr()) };
        assert_eq!(result, PARSANOL_OK);

        // This fails because " world" is not consumed
        let partial_input = CString::new("hello world").unwrap();
        let result = unsafe { parsanol_parse_simple(grammar, partial_input.as_ptr()) };
        assert_eq!(result, PARSANOL_ERROR_PARSE_FAILED);

        let bad_input = CString::new("goodbye").unwrap();
        let result = unsafe { parsanol_parse_simple(grammar, bad_input.as_ptr()) };
        assert_eq!(result, PARSANOL_ERROR_PARSE_FAILED);

        unsafe { parsanol_grammar_free(grammar) };
    }

    #[test]
    fn test_c_parse_len_handles_interior_nul() {
        let json =
            CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "a\u0000b"}}]}"#).unwrap();
        let handle = unsafe { parsanol_c_register(json.as_ptr()) };
        assert_ne!(handle, 0);

        // "a\0b" with an explicit terminator: the length API must see all
        // three bytes, while the NUL-terminated API truncates at "a".
        let mut buf: [u8; 4] = *b"a\0b\0";
        let input = buf.as_mut_ptr().cast::<c_char>();

        let mut out = [0u64; 64];
        let n = unsafe { parsanol_c_parse_len(handle, input, 3, out.as_mut_ptr(), out.len()) };
        assert!(
            n > 0,
            "len-parse of interior-NUL input failed: {:?}",
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_str()
                .unwrap()
        );

        let n_old = unsafe { parsanol_c_parse(handle, input, out.as_mut_ptr(), out.len()) };
        assert_eq!(n_old, 0, "NUL-terminated parse should see only \"a\"");

        parsanol_c_release(handle);
    }

    #[test]
    fn test_last_failure_carries_deepest_diagnostics() {
        // root = Sequence(Str "a", Alternative(Str "b", Str "c")): "ax"
        // matches "a" then fails at offset 1 with expected 'b' | 'c' — the
        // deepest failure, not the root sequence the plain error Display
        // reports (ruby#752).
        let json = CString::new(
            r#"{"root": 3, "atoms": [{"Str": {"pattern": "a"}}, {"Str": {"pattern": "b"}}, {"Str": {"pattern": "c"}}, {"Sequence": {"atoms": [0, 4]}}, {"Alternative": {"atoms": [1, 2]}}]}"#,
        )
        .unwrap();
        let handle = unsafe { parsanol_c_register(json.as_ptr()) };
        assert_ne!(handle, 0);

        let input = CString::new("ax").unwrap();
        let mut out = [0u64; 64];
        let n = unsafe { parsanol_c_parse(handle, input.as_ptr(), out.as_mut_ptr(), out.len()) };
        assert_eq!(n, 0);
        let failure = unsafe { CStr::from_ptr(parsanol_c_last_failure()) }
            .to_str()
            .unwrap();
        assert!(
            failure.contains("@@parsanol_pos:1"),
            "expected the deepest position marker at 1, got: {failure}"
        );
        assert!(
            failure.contains("@@parsanol_diag:"),
            "no diagnostic marker: {failure}"
        );
        assert!(
            failure.starts_with("Failed to match: expected one of ['b', 'c']"),
            "{failure}"
        );

        // A successful parse clears it.
        let ok = CString::new("ab").unwrap();
        let n = unsafe { parsanol_c_parse(handle, ok.as_ptr(), out.as_mut_ptr(), out.len()) };
        assert!(n > 0);
        let cleared = unsafe { CStr::from_ptr(parsanol_c_last_failure()) }
            .to_str()
            .unwrap();
        assert!(cleared.is_empty(), "failure message not cleared: {cleared}");

        parsanol_c_release(handle);
    }

    #[test]
    fn test_parse_with_result() {
        let json =
            CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "hello"}}]}"#).unwrap();
        let grammar = unsafe { parsanol_grammar_new(json.as_ptr()) };
        assert!(!grammar.is_null());

        let input = CString::new("hello world").unwrap();
        let mut result_ptr: *mut ParsanolResult = ptr::null_mut();

        let rc = unsafe { parsanol_parse(grammar, input.as_ptr(), &mut result_ptr) };
        assert_eq!(rc, PARSANOL_OK);
        assert!(!result_ptr.is_null());

        let success = unsafe { parsanol_result_success(result_ptr) };
        assert_eq!(success, 1);

        let end_pos = unsafe { parsanol_result_end_pos(result_ptr) };
        assert_eq!(end_pos, 5);

        let ast_json = unsafe { parsanol_result_ast_json(result_ptr) };
        assert!(!ast_json.is_null());

        unsafe { parsanol_result_free(result_ptr) };
        unsafe { parsanol_grammar_free(grammar) };
    }

    #[test]
    fn test_grammar_atom_count() {
        let json = CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "hello"}}, {"Re": {"pattern": "[0-9]+"}}]}"#).unwrap();
        let grammar = unsafe { parsanol_grammar_new(json.as_ptr()) };
        assert!(!grammar.is_null());

        // After optimize(), unreferenced atoms are compacted away.
        // With root=0, only the Str at index 0 is reachable; Re at index 1 is dropped.
        let count = unsafe { parsanol_grammar_atom_count(grammar) };
        assert_eq!(count, 1);

        unsafe { parsanol_grammar_free(grammar) };
    }

    /// rs#1103: with the TLS slots unreachable the C-ABI error/failure
    /// channels degrade to the empty string (a valid static pointer)
    /// and the setters are no-ops; the normal path still records.
    #[test]
    fn last_error_and_failure_degrade_without_a_slot() {
        {
            let _deny = crate::portable::tls_slot::deny_for_test();
            c_set_error("boom");
            c_set_failure(Some("details"));
            assert_eq!(
                unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                    .to_str()
                    .unwrap(),
                ""
            );
            assert_eq!(
                unsafe { CStr::from_ptr(parsanol_c_last_failure()) }
                    .to_str()
                    .unwrap(),
                ""
            );
            c_set_failure(None);
            c_set_error("");
        }

        // The normal path still records and clears.
        c_set_error("boom");
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_str()
                .unwrap(),
            "boom"
        );
        c_set_failure(Some("details"));
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_failure()) }
                .to_str()
                .unwrap(),
            "details"
        );
        c_set_failure(None);
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_failure()) }
                .to_str()
                .unwrap(),
            ""
        );
        c_set_error("");
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_str()
                .unwrap(),
            ""
        );
    }

    /// The KV wire the Ruby `IncrementalSession` spec serializes: Entity
    /// rule references (`doc`, `pair`, `key`, `value`) over Sequence /
    /// Repetition / Re / Str, so the VM compiles Call/Return rule
    /// boundaries the session memo can carry across edits.
    const KV_GRAMMAR: &str = r#"{
        "atoms": [
            {"Entity": {"atom": 11}},
            {"Entity": {"atom": 10}},
            {"Entity": {"atom": 4}},
            {"Re": {"pattern": "[a-z][a-z0-9]*"}},
            {"Repetition": {"atom": 3, "min": 1, "max": null, "tag": "Repetition"}},
            {"Str": {"pattern": "="}},
            {"Entity": {"atom": 8}},
            {"Re": {"pattern": "[0-9]"}},
            {"Repetition": {"atom": 7, "min": 1, "max": null, "tag": "Repetition"}},
            {"Str": {"pattern": "\n"}},
            {"Sequence": {"atoms": [2, 5, 6, 9]}},
            {"Repetition": {"atom": 1, "min": 0, "max": null, "tag": "Repetition"}}
        ],
        "root": 0
    }"#;

    /// Parse through a `parsanol_c_register` handle (the walker tier),
    /// returning the flat-u64 batch encoding.
    fn fresh_flat(grammar_json: &str, input: &str) -> Vec<u64> {
        let json = CString::new(grammar_json).unwrap();
        let handle = unsafe { parsanol_c_register(json.as_ptr()) };
        assert_ne!(handle, 0);
        let mut buf = vec![0u64; 4096];
        let n = unsafe {
            parsanol_c_parse_len(
                handle,
                input.as_ptr().cast::<c_char>(),
                input.len(),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0, "fresh parse failed");
        parsanol_c_release(handle);
        buf.truncate(n as usize);
        buf
    }

    #[test]
    fn vm_session_c_abi_reuses_the_memo_and_matches_a_fresh_parse() {
        let json = CString::new(KV_GRAMMAR).unwrap();
        let handle = unsafe { parsanol_c_vm_session_new(json.as_ptr()) };
        assert_ne!(handle, 0, "session new failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });

        let doc: String = (0..200).map(|i| format!("key{i}={}\n", i * 3)).collect();
        let mut buf = vec![0u64; 65536];
        let n = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                doc.as_ptr().cast::<c_char>(),
                doc.len(),
                -1,
                0,
                0,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0, "cold session parse failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let cold = buf[..n as usize].to_vec();
        assert_eq!(
            cold,
            fresh_flat(KV_GRAMMAR, &doc),
            "the VM session's cold parse must equal a fresh walker parse"
        );

        // Edit `key50=150\n` -> `zed=9\n`: offset, old length, new length.
        let old = "key50=150\n";
        let new = "zed=9\n";
        let offset = doc.find(old).unwrap();
        let edited = doc.replacen(old, new, 1);
        let n = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                edited.as_ptr().cast::<c_char>(),
                edited.len(),
                offset as i64,
                old.len() as i64,
                new.len() as i64,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0, "edit session parse failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let edited_flat = buf[..n as usize].to_vec();
        assert_eq!(
            edited_flat,
            fresh_flat(KV_GRAMMAR, &edited),
            "the edited tree must equal a fresh parse"
        );

        // The edit reused the carried memo: it was not a cold parse.
        let mut stats = [0u64; PARSANOL_VM_SESSION_STATS_CELLS];
        let written =
            unsafe { parsanol_c_vm_session_stats(handle, stats.as_mut_ptr(), stats.len()) };
        assert_eq!(written, PARSANOL_VM_SESSION_STATS_CELLS as isize);
        let [hits, _misses, _stores, entries, kept_prefix, shifted_suffix, _dropped, cold_flag, _compacted, reusable, ..] =
            stats;
        assert_eq!(cold_flag, 0, "the edit must not be a cold parse");
        assert_eq!(reusable, 1, "the KV program must be reusable");
        assert!(entries > 0, "the carried memo must hold entries");
        assert!(hits > 0, "the edit must answer from the carried memo");
        assert!(
            kept_prefix > 0 || shifted_suffix > 0,
            "the edit must keep or shift carried entries: {stats:?}"
        );

        assert_eq!(parsanol_c_vm_session_release(handle), 1);
        assert_eq!(parsanol_c_vm_session_release(handle), 0);
        // A released handle is unknown.
        assert_eq!(
            unsafe { parsanol_c_vm_session_stats(handle, stats.as_mut_ptr(), stats.len()) },
            0
        );
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_str()
                .unwrap(),
            PARSANOL_VM_SESSION_UNKNOWN
        );
    }

    #[test]
    fn vm_session_c_abi_two_call_buffer_protocol_is_idempotent() {
        let json = CString::new(KV_GRAMMAR).unwrap();
        let handle = unsafe { parsanol_c_vm_session_new(json.as_ptr()) };
        assert_ne!(handle, 0);

        let doc = "ab=1\ncd=2\n";
        let edited = "ab=1\ncd=2222\n";
        let offset = doc.find("cd").unwrap();
        let old_length = doc.len() - offset;
        let new_length = edited.len() - offset;

        // First call with cap 0 asks for the needed size; the session
        // holds the batch.
        let needed = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                edited.as_ptr().cast::<c_char>(),
                edited.len(),
                offset as i64,
                old_length as i64,
                new_length as i64,
                std::ptr::null_mut(),
                0,
            )
        };
        assert!(needed < 0, "expected -needed, got {needed}");
        let cap = (-needed) as usize;
        let mut buf = vec![0u64; cap];
        let written = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                edited.as_ptr().cast::<c_char>(),
                edited.len(),
                offset as i64,
                old_length as i64,
                new_length as i64,
                buf.as_mut_ptr(),
                cap,
            )
        };
        assert_eq!(written, cap as isize);
        assert_eq!(
            &buf[..cap],
            fresh_flat(KV_GRAMMAR, edited).as_slice(),
            "the held batch must be the edited tree"
        );

        // The session's state is the edited document's (the retry did
        // not re-apply the edit): a second edit from `edited` reuses the
        // memo instead of falling back to a cold parse.
        let edited2 = "ab=1\ncd=2222\nzz=0\n";
        let replacement2 = "zz=0\n";
        let offset2 = edited.len();
        let mut buf2 = vec![0u64; 4096];
        let n = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                edited2.as_ptr().cast::<c_char>(),
                edited2.len(),
                offset2 as i64,
                0,
                replacement2.len() as i64,
                buf2.as_mut_ptr(),
                buf2.len(),
            )
        };
        assert!(n > 0, "second edit failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        let mut stats = [0u64; PARSANOL_VM_SESSION_STATS_CELLS];
        unsafe { parsanol_c_vm_session_stats(handle, stats.as_mut_ptr(), stats.len()) };
        assert_eq!(stats[7], 0, "the second edit must not be a cold parse");
        assert!(stats[0] > 0, "the second edit must answer from the memo");
        assert_eq!(
            &buf2[..n as usize],
            fresh_flat(KV_GRAMMAR, edited2).as_slice()
        );

        parsanol_c_vm_session_release(handle);
    }

    #[test]
    fn vm_session_c_abi_refuses_grammars_without_a_static_vm_program() {
        // A Dynamic atom compiles to InvokeDynamic (a host callback):
        // the derivation cannot release the host lock / reuse across
        // edits, so `new` answers 0 with the documented message.
        let dynamic =
            CString::new(r#"{"root":0,"atoms":[{"Dynamic":{"callback_id":7}}]}"#).unwrap();
        assert_eq!(unsafe { parsanol_c_vm_session_new(dynamic.as_ptr()) }, 0);
        assert_eq!(
            unsafe { CStr::from_ptr(parsanol_c_last_error()) }
                .to_str()
                .unwrap(),
            PARSANOL_VM_SESSION_NO_PROGRAM
        );

        // Malformed grammar JSON is an error too.
        let bad = CString::new("{not json").unwrap();
        assert_eq!(unsafe { parsanol_c_vm_session_new(bad.as_ptr()) }, 0);
        assert!(unsafe { CStr::from_ptr(parsanol_c_last_error()) }
            .to_str()
            .unwrap()
            .starts_with("grammar json error"),);
    }

    /// The KV grammar with named captures: its Named rule bodies lower
    /// through the LR lane (`LrRun`), so the program is outside the
    /// reusable class — the session still opens and parses, with a cold
    /// parse per edit (the engine's documented fallback).
    const NAMED_KV_GRAMMAR: &str = r#"{"atoms":[{"Entity":{"atom":12}},{"Entity":{"atom":10}},{"Re":{"pattern":"[a-z][a-z0-9]*"}},{"Repetition":{"atom":2,"min":1,"max":null,"tag":"Repetition"}},{"Named":{"name":"key","atom":3}},{"Str":{"pattern":"="}},{"Re":{"pattern":"[0-9]"}},{"Repetition":{"atom":6,"min":1,"max":null,"tag":"Repetition"}},{"Named":{"name":"value","atom":7}},{"Str":{"pattern":"\n"}},{"Sequence":{"atoms":[4,5,8,9]}},{"Repetition":{"atom":1,"min":1,"max":null,"tag":"Repetition"}},{"Named":{"name":"pairs","atom":11}}],"root":0}"#;

    #[test]
    fn vm_session_c_abi_non_reusable_program_sessions_with_cold_edits() {
        let json = CString::new(NAMED_KV_GRAMMAR).unwrap();
        let handle = unsafe { parsanol_c_vm_session_new(json.as_ptr()) };
        assert_ne!(
            handle,
            0,
            "a named grammar must still open a session: {:?}",
            unsafe { CStr::from_ptr(parsanol_c_last_error()).to_string_lossy() }
        );

        let doc = "ab=1\ncd=2\n";
        let edited = "ab=1\ncd=2222\n";
        let offset = doc.find("cd").unwrap();
        let old_length = doc.len() - offset;
        let new_length = edited.len() - offset;
        let mut buf = vec![0u64; 4096];
        let n = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                doc.as_ptr().cast::<c_char>(),
                doc.len(),
                -1,
                0,
                0,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0, "cold parse failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        assert_eq!(
            &buf[..n as usize],
            fresh_flat(NAMED_KV_GRAMMAR, doc).as_slice()
        );

        let n = unsafe {
            parsanol_c_vm_session_parse(
                handle,
                edited.as_ptr().cast::<c_char>(),
                edited.len(),
                offset as i64,
                old_length as i64,
                new_length as i64,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0, "edit parse failed: {:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });
        assert_eq!(
            &buf[..n as usize],
            fresh_flat(NAMED_KV_GRAMMAR, edited).as_slice()
        );

        let mut stats = [0u64; PARSANOL_VM_SESSION_STATS_CELLS];
        unsafe { parsanol_c_vm_session_stats(handle, stats.as_mut_ptr(), stats.len()) };
        assert_eq!(stats[7], 1, "a non-reusable program cold-parses each edit");
        assert_eq!(
            stats[9], 0,
            "the Named KV program is outside the reusable class"
        );

        parsanol_c_vm_session_release(handle);
    }
}
