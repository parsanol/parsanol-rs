//! Edit-aware bytecode-VM parse sessions exposed to Ruby (parsanol-ruby#809).
//!
//! [`VmSession`] (parsanol-rs#1155) carries the bytecode VM's rule-call
//! memo and arena across edits: an edit re-parses only the changed
//! region and returns the tree a fresh parse produces.
//!
//! The walker [`crate::portable::incremental::IncrementalParser`] stays
//! the session for grammars that do not compile to the bytecode VM or
//! that invoke host callbacks during parsing (`Dynamic` / `Custom`
//! atoms): [`vm_session_new`] answers `nil` for those, and the Ruby
//! side falls back. A compiled program outside the reusable class
//! (lookbehind, LR-table runs) still gets a VM session; the engine
//! cold-parses each edit for those.
//!
//! # GVL release
//!
//! Only a program that makes no host calls gets a session
//! (`invokes_host` rejects `Custom` / `InvokeDynamic`). The derivation
//! therefore runs with the Ruby GVL released (`without_gvl`), the same
//! contract as `parse_handle` (ruby#773); the Ruby objects are built
//! afterwards on the GVL side.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use magnus::{value::ReprValue, Error, RHash, RString, Ruby, Value};

use super::parser::{compile_program_on_big_stack, load_grammar, without_gvl};
use super::transform::transform_ast;

use crate::portable::bytecode::{artifact_cache, VmSession};
use crate::portable::incremental::Edit;

/// One Ruby-visible VM session: the engine session plus the wall-clock
/// microseconds of its most recent derivation (the parse phase of
/// `vm_session_parse`, GVL released; excludes the Ruby object transform).
struct RubyVmSession {
    session: VmSession,
    last_derive_us: u64,
}

fn vm_sessions() -> &'static Mutex<HashMap<u64, RubyVmSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<u64, RubyVmSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_VM_SESSION: AtomicU64 = AtomicU64::new(1);

/// A session lifted out of the handle map for the duration of a parse:
/// the handle map lock must not be held while the GVL is released, and
/// the session returns to the map on every exit — including a panic.
struct SessionSlot {
    handle: u64,
    session: Option<RubyVmSession>,
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            if let Ok(mut map) = vm_sessions().lock() {
                map.insert(self.handle, session);
            }
        }
    }
}

/// Open an edit-aware VM session over a grammar JSON. Returns the
/// session handle, or `nil` when the grammar has no static VM program:
/// it does not compile to the bytecode VM (state / token / trivia
/// capture / custom-ref atoms) or it invokes host callbacks during
/// parsing (`Dynamic` / `Custom` atoms, which must keep the Ruby GVL,
/// so the caller keeps the walker incremental session for those).
///
/// A compiled program outside the reusable class (lookbehind,
/// LR-table runs) still gets a session: the engine's contract is a
/// cold parse per edit for those (correct, no reuse).
///
/// Raises `ArgumentError` on a malformed grammar wire.
pub fn vm_session_new(grammar_json: String) -> Result<Option<u64>, Error> {
    let ruby = Ruby::get().unwrap();
    let grammar = load_grammar(&grammar_json)
        .map_err(|e| Error::new(ruby.exception_arg_error(), e.to_string()))?;
    // Compile through the same artifact cache `register_grammar` fills,
    // so a grammar registered before opens a session without recompiling.
    let key = artifact_cache::grammar_key(&grammar_json);
    let Some(program) = artifact_cache::load(key).or_else(|| {
        let compiled = compile_program_on_big_stack(&grammar)?;
        artifact_cache::store(key, &compiled);
        Some(compiled)
    }) else {
        return Ok(None);
    };
    let session = VmSession::new(program);
    if session.invokes_host() {
        return Ok(None);
    }
    let handle = NEXT_VM_SESSION.fetch_add(1, Ordering::Relaxed);
    vm_sessions().lock().unwrap().insert(
        handle,
        RubyVmSession {
            session,
            last_derive_us: 0,
        },
    );
    Ok(Some(handle))
}

/// Parse within a VM session. A negative `edit_offset` runs a cold
/// parse (the session's first call) and keeps the memo and arena;
/// otherwise `(edit_offset, old_length, new_length)` describes the
/// edit that produced `input` since the previous call.
///
/// The derivation runs with the GVL released: only a static program
/// that makes no host calls gets a session (a non-reusable program
/// cold-parses each edit; the GVL is still released).
///
/// Raises `ArgumentError` for an unknown handle and `RuntimeError` when
/// the parse fails (the session stays registered with its memo for the
/// next edit).
pub fn vm_session_parse(
    handle: u64,
    input: RString,
    edit_offset: i64,
    old_length: i64,
    new_length: i64,
) -> Result<Value, Error> {
    let ruby = Ruby::get().unwrap();
    let session = vm_sessions().lock().unwrap().remove(&handle);
    let Some(session) = session else {
        return Err(Error::new(
            ruby.exception_arg_error(),
            format!("unknown vm session: {}", handle),
        ));
    };

    // Own the input on the GVL side: the derivation releases the GVL
    // and another thread could move or mutate a borrowed Ruby string.
    let input_str: String = input.to_string()?;
    let edit = (edit_offset >= 0).then(|| {
        Edit::replace(
            edit_offset.max(0) as usize,
            old_length.max(0) as usize,
            new_length.max(0) as usize,
        )
    });

    let mut slot = SessionSlot {
        handle,
        session: Some(session),
    };
    let entry = slot.session.as_mut().expect("session slot set");
    let started = std::time::Instant::now();
    let outcome = without_gvl(|| match edit {
        Some(edit) => entry.session.parse_with_edit(&input_str, edit),
        None => entry.session.parse(&input_str),
    });
    entry.last_derive_us = started.elapsed().as_micros() as u64;
    let value = match outcome {
        Ok(result) => {
            let collapsed =
                crate::ffi::shared::collapse_ast(&result.value, entry.session.arena_mut());
            transform_ast(&collapsed, entry.session.arena(), &input_str, &ruby)
        }
        Err(e) => Err(Error::new(ruby.exception_runtime_error(), format!("{}", e))),
    };
    // Return the session (its memo and arena) to the map before the
    // Ruby error, if any, leaves the frame.
    drop(slot);
    value
}

/// Release a VM session. Returns true when a handle was removed.
pub fn vm_session_release(handle: u64) -> bool {
    vm_sessions().lock().unwrap().remove(&handle).is_some()
}

/// Counters of a VM session's most recent parse, as a Ruby Hash:
/// `hits`, `misses`, `stores`, `entries`, `kept_prefix`,
/// `shifted_suffix`, `dropped`, `cold`, `compacted`, plus the
/// session-level `reusable`, `memo_len`, `input_len`, `compactions`
/// and `last_derive_us` (wall-clock microseconds of the derivations
/// inside the last call, GVL released).
///
/// Raises `ArgumentError` for an unknown handle.
pub fn vm_session_stats(handle: u64) -> Result<Value, Error> {
    let ruby = Ruby::get().unwrap();
    let (stats, reusable, memo_len, input_len, compactions, last_derive_us) = {
        let sessions = vm_sessions().lock().unwrap();
        let Some(entry) = sessions.get(&handle) else {
            return Err(Error::new(
                ruby.exception_arg_error(),
                format!("unknown vm session: {}", handle),
            ));
        };
        (
            entry.session.last_stats(),
            entry.session.is_reusable(),
            entry.session.memo_len(),
            entry.session.input_len(),
            entry.session.compactions(),
            entry.last_derive_us,
        )
    };
    let hash: RHash = ruby.hash_new();
    hash.aset(ruby.to_symbol("hits"), stats.hits as i64)?;
    hash.aset(ruby.to_symbol("misses"), stats.misses as i64)?;
    hash.aset(ruby.to_symbol("stores"), stats.stores as i64)?;
    hash.aset(ruby.to_symbol("entries"), stats.entries as i64)?;
    hash.aset(ruby.to_symbol("kept_prefix"), stats.kept_prefix as i64)?;
    hash.aset(
        ruby.to_symbol("shifted_suffix"),
        stats.shifted_suffix as i64,
    )?;
    hash.aset(ruby.to_symbol("dropped"), stats.dropped as i64)?;
    hash.aset(ruby.to_symbol("cold"), stats.cold)?;
    hash.aset(ruby.to_symbol("compacted"), stats.compacted)?;
    hash.aset(ruby.to_symbol("reusable"), reusable)?;
    hash.aset(ruby.to_symbol("memo_len"), memo_len as i64)?;
    hash.aset(ruby.to_symbol("input_len"), input_len as i64)?;
    hash.aset(ruby.to_symbol("compactions"), compactions as i64)?;
    hash.aset(ruby.to_symbol("last_derive_us"), last_derive_us as i64)?;
    Ok(hash.as_value())
}
