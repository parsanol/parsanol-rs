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
    parsanol_c_release, parsanol_c_shutdown_parser_worker, parsanol_c_vm_session_new,
    parsanol_c_vm_session_parse, parsanol_c_vm_session_release, parsanol_c_vm_session_stats,
    parsanol_jsonschema_to_parg, parsanol_mask_accepting, parsanol_mask_advance_forced_into,
    parsanol_mask_advance_into,
    parsanol_mask_free, parsanol_mask_open, parsanol_mask_step, parsanol_mask_step_into,
    parsanol_mask_update, parsanol_parg_apply_bindings, parsanol_parg_artifact_parse_and_bind,
    parsanol_parg_artifact_parse_recovering, parsanol_parg_artifact_parse_with_compatibility,
    parsanol_parg_binary_free, parsanol_parg_canonical_json, parsanol_parg_canonical_sha256,
    parsanol_parg_error, parsanol_parg_error_prepared, parsanol_parg_export_text,
    parsanol_parg_free, parsanol_parg_grammar_free, parsanol_parg_grammar_prepare,
    parsanol_parg_parse, parsanol_parg_parse_and_bind, parsanol_parg_parse_binary,
    parsanol_parg_parse_prepared, parsanol_parg_parse_prepared_binary,
    parsanol_parg_parse_recovering, parsanol_parg_render_templates, parsanol_regex_to_parg,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    /// The lutaml/lutaml#1577 INI parity fixture's canonical value map:
    /// the reference every runtime's canonical gate must reproduce.
    const INI_CANONICAL: &str = r#"{"sections":[{"name":"core"},{"name":"extra"}],"settings":[{"key":"name","value":"x"},{"key":"debug","value":"true"}]}"#;

    /// sha256 of [`INI_CANONICAL`], pinned by the Ruby lens spec.
    const INI_SHA256: &str = "1ae756ad64921bd8b26a7dbaa237bae4c8a6329b02bb6f86334830f90006b307";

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
        assert_eq!(
            unsafe { parsanol_mask_accepting(std::ptr::null()) },
            -1,
            "a null handle is a named rejection"
        );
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

    /// The two artifact-handle parse doors: each is CALLED here, or the
    /// linker strips it, and the NULL contracts hold — a NULL artifact is a
    /// named rejection, never a crash.
    #[test]
    fn artifact_parse_doors_link_and_reject_nulls() {
        let null = std::ptr::null();
        let null_artifact = std::ptr::null::<parsanol::PargArtifact>();
        assert!(
            unsafe { parsanol_parg_artifact_parse_recovering(null_artifact, null, null) }.is_null()
        );
        assert!(!take_last_error_string().is_empty());
        assert!(unsafe {
            parsanol_parg_artifact_parse_with_compatibility(null_artifact, null, null, null)
        }
        .is_null());
        assert!(
            take_last_error_string().contains("non-NULL"),
            "a NULL artifact names the contract"
        );
        unsafe { parsanol_parg_free(std::ptr::null_mut()) };
    }

    fn take_last_error_string() -> String {
        unsafe { CStr::from_ptr(parsanol_c_last_error()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Read an owned C ABI string and release it exactly once.
    fn take(ptr: *mut std::os::raw::c_char) -> String {
        assert!(
            !ptr.is_null(),
            "the call returned NULL: {}",
            take_last_error_string()
        );
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { parsanol_parg_free(ptr) };
        text
    }

    /// #906 legs 2 and 3: all three exports resolve from this cdylib
    /// crate — each is CALLED here, or the linker strips it — and the
    /// lutaml/lutaml#1577 INI identity holds through the C ABI alone.
    #[test]
    fn canonical_gate_and_writer_exports_link_and_carry_the_identity() {
        let values = CString::new(INI_CANONICAL).unwrap();
        let json = take(unsafe { parsanol_parg_canonical_json(values.as_ptr()) });
        assert_eq!(
            json, INI_CANONICAL,
            "an already-canonical map is a fixed point"
        );

        let digest = take(unsafe { parsanol_parg_canonical_sha256(values.as_ptr()) });
        assert_eq!(digest, INI_SHA256, "the pinned INI identity");

        let templates =
            CString::new(r#"{"sections":"[{name}]\n","settings":"{key} = {value}\n"}"#).unwrap();
        let rendered =
            take(unsafe { parsanol_parg_render_templates(values.as_ptr(), templates.as_ptr()) });
        assert_eq!(rendered, "[core]\n[extra]\nname = x\ndebug = true\n");

        // The NULL contracts: every rejection returns NULL and names itself.
        let null = std::ptr::null();
        assert!(unsafe { parsanol_parg_canonical_json(null) }.is_null());
        assert!(unsafe { parsanol_parg_canonical_sha256(null) }.is_null());
        assert!(unsafe { parsanol_parg_render_templates(null, null) }.is_null());
        assert!(
            !take_last_error_string().is_empty(),
            "every NULL rejection names itself"
        );

        // A value with no template is refused, never dropped.
        let orphan = CString::new(r#"{"orphan": 1}"#).unwrap();
        let empty = CString::new("{}").unwrap();
        assert!(
            unsafe { parsanol_parg_render_templates(orphan.as_ptr(), empty.as_ptr()) }.is_null()
        );
        let reason = take_last_error_string();
        assert!(
            reason.contains("orphan"),
            "the refusal names the attribute: {reason}"
        );
    }

    /// The golden export fixture of parsanol-rs#902, verbatim: docs,
    /// classes, a fold, bounded and open repetitions, an optional, a
    /// choice, and a skip declaration -- the grammar every runtime's door
    /// pins the same bytes for.
    const GOLDEN: &str = r##"## The golden export fixture: docs, classes, fold, bounded and
## open repetitions, an optional, a choice, and a skip declaration.
grammar GoldenExport version "2.3.1" edition "v2" {
  ## ws = whitespace between tokens.
  ws = 1*( %x20 / %x09 )
  ## word = lowercase letters and digits, at least two.
  word = 2*( %x61-7A / %x30-39 )
  ## item = a word or a quoted span.
  item = word / %x22 *%x20-21 %x22
  ## mode = the case-insensitive keyword, one of off/on.
  mode = %i"on" / %i"off"
  ## row = items joined by commas, optionally followed by a bang.
  row = item *( "," item ) [ "!" ] mode

  skip = ws

  entry row: row
}
"##;

    fn envelope_text(source: &str) -> CString {
        CString::new(
            parsanol::parg::frontend::envelope::compile_source(source)
                .expect("the grammar compiles")
                .to_string(),
        )
        .unwrap()
    }

    /// The normative text export (parsanol-rs#902): the export resolves from
    /// this cdylib crate -- it is CALLED here, or the linker strips it -- and
    /// renders the Rust tier's own bytes in both dialects.
    #[test]
    fn text_export_links_and_renders_the_rust_tiers_bytes() {
        let envelope = envelope_text(GOLDEN);
        let abnf = CString::new("abnf").unwrap();
        let ebnf = CString::new("ebnf").unwrap();
        let artifact = parsanol::PargArtifact::from_json(envelope.to_str().unwrap())
            .expect("the artifact loads");

        let text = take(unsafe { parsanol_parg_export_text(envelope.as_ptr(), abnf.as_ptr()) });
        assert_eq!(
            text,
            artifact
                .export_text(parsanol::parg::export_text::TextFormat::Abnf)
                .unwrap(),
            "the C ABI renders the Rust tier's ABNF"
        );
        assert!(
            text.contains("; grammar: GoldenExport\n; version: 2.3.1\n")
                && text.contains("mode = %i\"on\" / %i\"off\"\n"),
            "the header and the fold ride the ABNF: {text}"
        );

        let text = take(unsafe { parsanol_parg_export_text(envelope.as_ptr(), ebnf.as_ptr()) });
        assert_eq!(
            text,
            artifact
                .export_text(parsanol::parg::export_text::TextFormat::Ebnf)
                .unwrap(),
            "the C ABI renders the Rust tier's EBNF"
        );

        // The NULL contracts: every rejection returns NULL and names itself.
        let null = std::ptr::null();
        assert!(unsafe { parsanol_parg_export_text(null, abnf.as_ptr()) }.is_null());
        assert!(unsafe { parsanol_parg_export_text(envelope.as_ptr(), null) }.is_null());
        assert!(!take_last_error_string().is_empty());

        // A dialect nobody renders.
        let unknown = CString::new("gbnf").unwrap();
        assert!(
            unsafe { parsanol_parg_export_text(envelope.as_ptr(), unknown.as_ptr()) }.is_null()
        );
        assert_eq!(
            take_last_error_string(),
            "unknown text format \"gbnf\" (supported: abnf, ebnf)"
        );

        // An envelope that is not JSON never reaches the renderer.
        let malformed = CString::new("{").unwrap();
        assert!(unsafe { parsanol_parg_export_text(malformed.as_ptr(), ebnf.as_ptr()) }.is_null());
        assert!(
            take_last_error_string().starts_with("envelope is not valid JSON: "),
            "a malformed envelope names itself"
        );

        // A construct no dialect spells: NULL, the construct named -- the
        // engine's own refusal, not a runtime's paraphrase.
        let lookahead = envelope_text(
            "grammar P version \"1.0.0\" edition \"v2\" {\n  x = &\"ab\" \"cd\"\n  entry main: x\n}\n",
        );
        assert!(unsafe { parsanol_parg_export_text(lookahead.as_ptr(), ebnf.as_ptr()) }.is_null());
        let reason = take_last_error_string();
        assert!(
            reason.starts_with("ebnf text export:") && reason.contains("a positive lookahead"),
            "the rejection names the construct under the dialect prefix: {reason}"
        );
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

    #[test]
    fn shutdown_parser_worker_symbol_is_exported_and_a_noop_without_a_worker() {
        // parsanol-ruby#790, parsanol-rs#1106: the ffi tier's Ruby end
        // proc (at_exit) calls this at exit. A test thread that never
        // dispatched a parse has no worker, so the call is a no-op.
        unsafe { parsanol_c_shutdown_parser_worker() };
    }
}
