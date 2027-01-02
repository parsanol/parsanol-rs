//! The wall clock for the engine's diagnostics and budget heuristics.
//!
//! `std::time::Instant::now()` is unsupported (and panics) on
//! `wasm32-unknown-unknown`: rs#1176 found it in the VM front door, and
//! the wasm retained incremental session now reaches this module's
//! timers as well. Native targets keep `std::time::Instant`; the wasm
//! build reads JavaScript's `Date.now()` when the `wasm` feature is on
//! and stays inert (elapsed 0) otherwise, matching the VM clock.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
pub(crate) struct Clock(std::time::Instant);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Clock {
    #[inline]
    pub(crate) fn now() -> Self {
        Self(std::time::Instant::now())
    }

    #[inline]
    pub(crate) fn elapsed(&self) -> std::time::Duration {
        self.0.elapsed()
    }

    #[inline]
    pub(crate) fn duration_since(&self, earlier: Self) -> std::time::Duration {
        self.0.duration_since(earlier.0)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[derive(Clone, Copy)]
pub(crate) struct Clock(f64);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
#[inline]
fn wasm_now_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "wasm")))]
#[inline]
fn wasm_now_ms() -> f64 {
    0.0
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl Clock {
    #[inline]
    pub(crate) fn now() -> Self {
        Self(wasm_now_ms())
    }

    #[inline]
    pub(crate) fn elapsed(&self) -> std::time::Duration {
        let ms = (wasm_now_ms() - self.0).max(0.0);
        std::time::Duration::from_secs_f64(ms / 1000.0)
    }

    #[inline]
    pub(crate) fn duration_since(&self, earlier: Self) -> std::time::Duration {
        let ms = (self.0 - earlier.0).max(0.0);
        std::time::Duration::from_secs_f64(ms / 1000.0)
    }
}
