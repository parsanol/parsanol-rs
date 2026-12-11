//! The engine's parser stack: where a derivation runs its
//! named-dispatch recursion (#905).
//!
//! [`super::PortableParser::try_atom_impl`] spends real stack per
//! simultaneous atom application: on an arm64 release build one level
//! of a right recursion costs ~6 KiB of it, so 1 MiB overflows between
//! 150 and 175 levels — and debug frames, like x86-64/MSVC frames, are
//! several times larger. The native rule-recursion budget is 1000
//! `Entity` evaluations ([`super::DEFAULT_MAX_RECURSION_DEPTH`]), so a
//! derivation that approaches it needs several MiB of stack. Linux and
//! macOS give the main thread 8 MiB and that fits; Windows gives its
//! main thread 1 MiB, and there a deep EXPRESS schema — the issue's
//! 3.2 KB `eval_gate.exp` derives ~130–160 applications deep — dies
//! with `STATUS_STACK_OVERFLOW` (`0xC00000FD`, empty stderr) before
//! any typed guard can fire. Rust's own default for a spawned thread
//! is 2 MiB everywhere, so the same overflow reaches any consumer that
//! parses on one.
//!
//! The derivation therefore runs on a scoped worker with an explicit
//! stack. The artifact tier (the PARG suite, the C FFI) already did
//! this; the plain portable entry points join it here. One
//! re-entrancy flag serves both: a parse that starts on the worker
//! (the failed-root label pass, a recovery re-parse, a suite parse
//! reaching back into the portable parser) never stacks a second
//! spawn per level.
//!
//! The engine cannot see how much stack its caller has, so
//! [`StackDispatch`] lets the caller say: [`StackDispatch::Auto`] is
//! the worker on Windows and the caller's stack elsewhere (the
//! platforms whose default main-thread stack already holds the
//! budget), and a consumer parsing on a small stack anywhere can
//! require the worker explicitly.
//!
//! Grammars carrying [`Atom::Dynamic`](super::super::Atom::Dynamic)
//! always stay on the caller's stack whatever the policy asks for: a
//! dynamic callback is host-affine — the Ruby bridge's resolves
//! through `Ruby::get()`, which fails off a Ruby thread — and an atom
//! that silently never matches is worse than a caller managing its
//! own stack.

use std::any::Any;

/// The worker stack, matching the artifact tier's: several MiB at the
/// native rule-recursion budget in release, several times that in
/// debug, so 64 MiB holds the budget in both profiles.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const PARSER_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Where a derivation runs its recursion, with the stack arithmetic
/// behind each choice in the parser stack module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StackDispatch {
    /// The worker stack where default thread stacks are too small for
    /// the engine's depth budget (Windows), the caller's own stack
    /// elsewhere. The default.
    #[default]
    Auto,
    /// Always the scoped worker stack (native targets; a plain call
    /// where no thread can be spawned). For callers that know their
    /// stack is small — any derivation on a default spawned thread.
    Worker,
    /// Always the caller's own stack, the pre-#905 behavior. For
    /// callers that provisioned a stack that holds the depth budget
    /// and want no worker at all.
    Caller,
}

impl StackDispatch {
    /// Whether this policy sends the next derivation to the worker,
    /// on the current target.
    #[inline]
    pub fn uses_worker_stack(self) -> bool {
        match self {
            Self::Worker => true,
            Self::Caller => false,
            // Windows main threads default to 1 MiB; every other
            // supported target's default main-thread stack (8 MiB)
            // holds the native depth budget.
            Self::Auto => cfg!(windows),
        }
    }
}

/// Why a scoped worker could not run an operation.
#[derive(Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum ParserStackFailure {
    /// The worker could not be spawned — resource exhaustion.
    Unavailable(String),
    /// The operation panicked on the worker; the payload is the
    /// original one, for the caller to re-raise or map.
    Panicked(Box<dyn Any + Send + 'static>),
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static ON_PARSER_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Clears the re-entrancy flag when the worker's operation unwinds,
/// however it returns.
#[cfg(not(target_arch = "wasm32"))]
struct ParserStackScope;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ParserStackScope {
    fn drop(&mut self) {
        ON_PARSER_STACK.with(|flag| flag.set(false));
    }
}

/// Whether this thread already runs a derivation on the parser stack.
#[inline]
pub(crate) fn on_parser_stack() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ON_PARSER_STACK.with(|flag| flag.get())
    }
    #[cfg(target_arch = "wasm32")]
    {
        true
    }
}

/// Run `operation` on the scoped parser stack.
///
/// Native targets get a joined worker thread with an explicit stack;
/// the borrow stays scoped, so borrowed grammars, inputs and arenas
/// remain valid for the whole call. A nested call — the flag is
/// already set — runs inline on the same worker. wasm32 has no
/// threads to spawn and runs the operation inline.
///
/// The operation is lent, not moved: when no worker can be spawned it
/// has not run, and the caller keeps it to run (or report) itself.
/// A panic is returned as its payload rather than dropped, for the
/// caller to re-raise or map to its own error wire.
pub(crate) fn run_on_parser_stack<T: Send>(
    operation: &mut (impl FnMut() -> T + Send),
) -> Result<T, ParserStackFailure> {
    #[cfg(target_arch = "wasm32")]
    {
        Ok(operation())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if on_parser_stack() {
            return Ok(operation());
        }
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("parsanol-parser".into())
                .stack_size(PARSER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    ON_PARSER_STACK.with(|flag| flag.set(true));
                    let _scope = ParserStackScope;
                    operation()
                })
                .map_err(|error| ParserStackFailure::Unavailable(error.to_string()))?
                .join()
                .map_err(ParserStackFailure::Panicked)
        })
    }
}
