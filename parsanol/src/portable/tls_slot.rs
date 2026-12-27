//! Thread-local slots that degrade instead of aborting (rs#1103).
//!
//! Since Rust 1.101, `thread_local!` on `windows-gnu` lives in the
//! DLL's PE static-TLS block, which Windows initializes only for the
//! thread that loaded the DLL and for threads created afterwards. A
//! host thread that predates the extension's load gets `AccessError`
//! from `LocalKey::try_with`; `LocalKey::with` turns that `Err` into a
//! panic (`panic_access_error`), and a panic across a host `extern "C"`
//! boundary is an abort — the metanorma-pdfa / kaleidl symptom.
//!
//! Every slot reachable from a host binding or from a TLS destructor
//! therefore goes through [`slot`], which answers a caller-supplied
//! fallback (compile uncached, no state, a zero counter) when the slot
//! cannot be reached. When the slot is reachable the fast path is the
//! unchanged `LocalKey::try_with`.
//!
//! [`deny_for_test`] forces the unreachable arm on the calling thread,
//! so `cargo test` covers every fallback on every platform: the real
//! `Err` arm is otherwise only reachable on `windows-gnu` with native
//! TLS, on a thread that predates the DLL.

use std::thread::LocalKey;

/// Run `f` against the thread-local slot, or `absent()` when the slot
/// cannot be reached: `try_with` answered `AccessError` (a thread that
/// predates the DLL load, or a slot being torn down), or a test forced
/// the absent arm through [`deny_for_test`].
///
/// The fast path is exactly `LocalKey::try_with`; `absent` runs only
/// on the `Err` arm.
#[inline]
pub(crate) fn slot<T: 'static, R>(
    key: &'static LocalKey<T>,
    f: impl FnOnce(&T) -> R,
    absent: impl FnOnce() -> R,
) -> R {
    if forced_absent() {
        return absent();
    }
    key.try_with(f).unwrap_or_else(|_| absent())
}

#[cfg(test)]
thread_local! {
    /// Test-only: `slot` answers `absent()` on this thread while set.
    static FORCE_ABSENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test forced the absent arm on this thread.
#[inline]
fn forced_absent() -> bool {
    #[cfg(test)]
    {
        // `try_with`: the probe itself must not abort on a thread whose
        // slot is absent; a missing probe slot means "not forced".
        FORCE_ABSENT.try_with(|c| c.get()).unwrap_or(false)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Test handle: forces every [`slot`] call on this thread down its
/// absent arm until dropped (rs#1103). Other threads keep the real
/// slots.
#[cfg(test)]
pub(crate) struct DenyTls;

#[cfg(test)]
impl Drop for DenyTls {
    fn drop(&mut self) {
        let _ = FORCE_ABSENT.try_with(|c| c.set(false));
    }
}

/// Force [`slot`] to take its absent arm on this thread until the
/// returned handle drops: the no-Windows reproduction of a thread that
/// predates the DLL load (rs#1103).
#[cfg(test)]
pub(crate) fn deny_for_test() -> DenyTls {
    let _ = FORCE_ABSENT.try_with(|c| c.set(true));
    DenyTls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_arm_runs_when_denied_and_slot_is_restored_after() {
        thread_local! {
            static SLOT: std::cell::Cell<u32> = const { std::cell::Cell::new(7) };
        }
        assert_eq!(slot(&SLOT, |c| c.get(), || 0), 7);
        {
            let _deny = deny_for_test();
            assert_eq!(slot(&SLOT, |c| c.get(), || 0), 0);
            // The absent arm never runs the closure against the slot.
            assert_eq!(slot(&SLOT, |c| c.get(), || 99), 99);
        }
        // Dropping the handle restores the normal path.
        assert_eq!(slot(&SLOT, |c| c.get(), || 0), 7);
    }

    #[test]
    fn denial_is_per_thread() {
        thread_local! {
            static SLOT: std::cell::Cell<u32> = const { std::cell::Cell::new(7) };
        }
        let _deny = deny_for_test();
        let other = std::thread::spawn(|| slot(&SLOT, |c| c.get(), || 0))
            .join()
            .expect("the sibling thread answers");
        assert_eq!(other, 7);
    }
}
