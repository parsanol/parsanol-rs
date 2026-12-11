//! C-ABI cdylib for parsanol.
//!
//! A separate crate so the MRI extension never links this artifact: the
//! `ffi`-gem tier (JRuby, TruffleRuby, MRI without a binary) dlopens the
//! produced libparsanol.{so,dylib,dll}. The `#[no_mangle] parsanol_c_*`
//! exports come from the parsanol rlib itself — linking it here is what
//! publishes them; no wrappers, no duplicated symbols. Grammars register
//! once into Rust-side handles; parses return the shared flat-u64 batch
//! encoding.

// Force the dependency into the link even under aggressive stripping.
#[allow(unused_imports)]
use parsanol::ffi::c::{
    parsanol_c_last_error, parsanol_c_parse, parsanol_c_parse_len, parsanol_c_register,
    parsanol_c_release, parsanol_mask_free, parsanol_mask_open, parsanol_mask_step,
    parsanol_parg_apply_bindings, parsanol_parg_artifact_parse_and_bind, parsanol_parg_error,
    parsanol_parg_error_prepared, parsanol_parg_free, parsanol_parg_grammar_free,
    parsanol_parg_grammar_prepare, parsanol_parg_parse, parsanol_parg_parse_and_bind,
    parsanol_parg_parse_prepared, parsanol_parg_parse_recovering,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn test_c_register_parse_batch() {
        // str("ab").as(:greeting): flat batch must decode to {greeting: "ab"}.
        let json = CString::new(
            r#"{"root": 1, "atoms": [{"Str": {"pattern": "ab"}}, {"Named": {"name": "greeting", "atom": 0}}]}"#,
        )
        .unwrap();
        let handle = unsafe { parsanol_c_register(json.as_ptr()) };
        assert_ne!(handle, 0, "register failed: last_error={:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });

        let input = CString::new("ab").unwrap();
        let mut buf = [0u64; 64];
        let written =
            unsafe { parsanol_c_parse(handle, input.as_ptr(), buf.as_mut_ptr(), buf.len()) };
        assert!(written > 0, "parse failed: last_error={:?}", unsafe {
            CStr::from_ptr(parsanol_c_last_error()).to_string_lossy()
        });

        // Buffer-too-small reports the needed size.
        let needed = unsafe { parsanol_c_parse(handle, input.as_ptr(), buf.as_mut_ptr(), 1) };
        assert_eq!(needed, -written);

        // A failing input reports 0 with a clean error.
        let bad = CString::new("zz").unwrap();
        let failed = unsafe { parsanol_c_parse(handle, bad.as_ptr(), buf.as_mut_ptr(), buf.len()) };
        assert_eq!(failed, 0);

        // Binary-safe entry point must be exported too (compile-time
        // link check): the same parse through the explicit-length call.
        let written_len = unsafe {
            parsanol_c_parse_len(
                handle,
                input.as_ptr(),
                input.as_bytes().len(),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert_eq!(
            written_len,
            written,
            "len-parse failed: last_error={:?}",
            unsafe { CStr::from_ptr(parsanol_c_last_error()).to_string_lossy() }
        );

        parsanol_c_release(handle);
    }

    #[test]
    fn last_error_is_always_readable() {
        assert!(!parsanol_c_last_error().is_null());
    }

    #[test]
    fn mask_exports_link_and_open() {
        // Compile-time link check for the mask ABI (rs#530): the exports
        // resolve from this cdylib crate and a NULL artifact is rejected.
        let mut out: *mut std::os::raw::c_char = std::ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            parsanol_mask_step(
                std::ptr::null(),
                std::ptr::null(),
                0,
                &mut out,
                &mut out_len,
            )
        };
        assert_eq!(rc, -1, "null handle is a NULL_POINTER rejection");
        unsafe { parsanol_mask_free(std::ptr::null_mut()) };
    }

    #[test]
    fn bindings_exports_link_and_reject_nulls() {
        // Compile-time link check for the #906 bindings ABI (leg 1): all
        // three exports resolve from this cdylib crate — each is CALLED
        // here, or the linker strips it — and the NULL contracts hold.
        let null = std::ptr::null();
        assert!(unsafe { parsanol_parg_parse_and_bind(null, null, null) }.is_null());
        assert!(unsafe { parsanol_parg_apply_bindings(null, null, null) }.is_null());
        let null_artifact = std::ptr::null::<parsanol::PargArtifact>();
        assert!(
            unsafe { parsanol_parg_artifact_parse_and_bind(null_artifact, null, null) }.is_null()
        );
        assert!(
            !take_last_error_string().is_empty(),
            "every NULL rejection names itself"
        );
        unsafe { parsanol_parg_free(std::ptr::null_mut()) };
    }

    fn take_last_error_string() -> String {
        unsafe { CStr::from_ptr(parsanol_c_last_error()) }
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn test_pg_parse_error_free_roundtrip() {
        // PARG artifact ABI: shaped tree on success, failure wire on error,
        // both owned and freed through parsanol_parg_free.
        let json = CString::new(r#"{"root": 0, "atoms": [{"Str": {"pattern": "ab"}}]}"#).unwrap();

        let input = CString::new("ab").unwrap();
        let shaped = unsafe { parsanol_parg_parse(json.as_ptr(), input.as_ptr()) };
        assert!(!shaped.is_null());
        let shaped_str = unsafe { CStr::from_ptr(shaped) }
            .to_string_lossy()
            .into_owned();
        assert!(
            shaped_str.contains(r#""value":"ab""#),
            "shaped: {}",
            shaped_str
        );
        unsafe { parsanol_parg_free(shaped) };

        let bad = CString::new("zz").unwrap();
        assert!(unsafe { parsanol_parg_parse(json.as_ptr(), bad.as_ptr()) }.is_null());
        let wire = unsafe { parsanol_parg_error(json.as_ptr(), bad.as_ptr()) };
        assert!(!wire.is_null());
        let wire_str = unsafe { CStr::from_ptr(wire) }
            .to_string_lossy()
            .into_owned();
        assert!(wire_str.contains("\"offset\""), "wire: {}", wire_str);
        unsafe { parsanol_parg_free(wire) };
    }
}
