//! The mask FFI acceptance (rs#530's runtime slice): the `parsanol_mask_*`
//! exports return the SAME llguidance wire the rust-level `MaskEmitter`
//! emits, and the C-driven generation loop reaches 100% grammar-valid
//! output on both acceptance grammars (isbn, json) — the validity scorer
//! is the artifact oracle itself, the deterministic lowest-allowed-id
//! walk the mask receipt ran.

use parsanol::constrain::{MaskEmitter, Token, TokenOracle};
use parsanol::ffi::c::{
    parsanol_c_last_error, parsanol_mask_accepting, parsanol_mask_advance_into, parsanol_mask_free,
    parsanol_mask_open, parsanol_mask_step, parsanol_mask_step_into, parsanol_mask_update,
    parsanol_parg_free, ParsanolMask, PARSANOL_ERROR_BUFFER_TOO_SMALL, PARSANOL_ERROR_PARSE_FAILED,
    PARSANOL_OK,
};
use parsanol::parg::PargArtifact;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

/// The acceptance fixtures: the same bytes the in-crate constrain tests
/// and the mask receipt used.
fn fixture(name: &str) -> &'static str {
    match name {
        "isbn" => include_str!("constrain_fixtures/isbn.json"),
        "json" => include_str!("constrain_fixtures/json.json"),
        _ => unreachable!(),
    }
}

/// The receipt's isbn vocabulary: the tokens of an ISBN-shaped generation.
fn isbn_vocab() -> Vec<(u64, &'static str)> {
    vec![
        (1, "ISBN"),
        (2, " "),
        (3, ":"),
        (4, "0"),
        (5, "9"),
        (6, "7"),
        (7, "8"),
        (8, "-"),
        (9, "X"),
        (10, "978"),
        (11, "-0"),
    ]
}

/// The receipt's json vocabulary.
fn json_vocab() -> Vec<(u64, &'static str)> {
    vec![
        (1, "{"),
        (2, "}"),
        (3, "\""),
        (4, "a"),
        (5, ":"),
        (6, ","),
        (7, "1"),
        (8, " "),
        (9, "["),
        (10, "]"),
    ]
}

fn vocab_wire(vocab: &[(u64, &str)]) -> CString {
    let items: Vec<serde_json::Value> = vocab
        .iter()
        .map(|(id, text)| serde_json::json!({"id": id, "text": text}))
        .collect();
    CString::new(serde_json::Value::Array(items).to_string()).expect("vocab wire has no NUL")
}

fn last_error() -> String {
    unsafe { CStr::from_ptr(parsanol_c_last_error()) }
        .to_string_lossy()
        .into_owned()
}

/// One C step: the next-token bitmask bytes at `prefix` (freed here).
fn c_step(handle: *mut ParsanolMask, prefix: &str) -> Vec<u8> {
    let mut out: *mut c_char = std::ptr::null_mut();
    let mut len: usize = 0;
    let rc = unsafe {
        parsanol_mask_step(
            handle,
            prefix.as_ptr().cast::<c_char>(),
            prefix.len(),
            &mut out,
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_OK, "step failed: {}", last_error());
    assert!(len % 4 == 0, "the wire is whole u32 words: {len}");
    let bytes = unsafe { std::slice::from_raw_parts(out.cast::<u8>(), len) }.to_vec();
    unsafe { parsanol_parg_free(out) };
    bytes
}

/// The deterministic lowest-allowed-id walk through the C ABI: the same
/// sampler the mask receipt ran. Returns (text, picked ids, parsed?).
fn c_generate(
    fixture_name: &str,
    entry: &str,
    vocab: &[(u64, &str)],
    cap: usize,
) -> (String, Vec<u64>) {
    let artifact_raw = CString::new(fixture(fixture_name)).expect("fixture has no NUL");
    let entry_c = CString::new(entry).expect("entry has no NUL");
    let vocab_c = vocab_wire(vocab);
    let handle =
        unsafe { parsanol_mask_open(artifact_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!handle.is_null(), "open failed: {}", last_error());

    let mut prefix = String::new();
    let mut picked: Vec<u64> = Vec::new();
    let artifact = PargArtifact::from_json(fixture(fixture_name)).expect("artifact loads");
    for _ in 0..cap {
        let bytes = c_step(handle, &prefix);
        let id = (0..bytes.len() * 8)
            .find(|&bit| bytes[bit / 8] & (1 << (bit % 8)) != 0)
            .expect("the mask is non-empty") as u64;
        let text = vocab
            .iter()
            .find(|(vid, _)| *vid == id)
            .expect("the picked id is in the vocab")
            .1;
        prefix.push_str(text);
        picked.push(id);
        if artifact.parse_shape(entry, &prefix).is_ok() {
            break;
        }
    }
    unsafe { parsanol_mask_free(handle) };
    (prefix, picked)
}

#[test]
fn c_mask_wire_matches_the_rust_emitter() {
    for (name, entry, vocab, prefixes) in [
        (
            "isbn",
            "identifier",
            isbn_vocab(),
            vec!["", "978", "978-", "ISBN 0", "978-0-306-40615-", "X"],
        ),
        (
            "json",
            "main",
            json_vocab(),
            vec!["", "{", "{\"", "{\"a\"", "{\"a\":1}", "{\"a\"}"],
        ),
    ] {
        let artifact = PargArtifact::from_json(fixture(name)).expect("artifact loads");
        let oracle = TokenOracle::new(
            &artifact,
            entry,
            vocab
                .iter()
                .map(|(id, text)| Token {
                    id: *id,
                    text: (*text).to_string(),
                })
                .collect(),
        );
        let emitter = MaskEmitter::new(oracle);

        let raw = CString::new(fixture(name)).expect("no NUL");
        let entry_c = CString::new(entry).expect("no NUL");
        let vocab_c = vocab_wire(&vocab);
        let handle =
            unsafe { parsanol_mask_open(raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
        assert!(!handle.is_null(), "{name}: open failed: {}", last_error());

        for prefix in &prefixes {
            let wire = c_step(handle, prefix);
            let expected = emitter.mask_for(prefix).to_wire();
            assert_eq!(
                wire, expected,
                "{name}: the C wire diverges from MaskEmitter at {prefix:?}"
            );
        }

        // The drained prefix: an all-zero buffer of the same shape.
        let drained = c_step(handle, if name == "isbn" { "X" } else { "{\"a\"}" });
        assert!(
            drained.iter().all(|&b| b == 0),
            "{name}: the drained prefix must mask everything out"
        );
        assert_eq!(drained.len(), emitter.mask_for("").to_wire().len());

        unsafe { parsanol_mask_free(handle) };
    }
}

#[test]
fn c_mask_open_defaults_and_terminal_vocabulary() {
    let raw = CString::new(fixture("isbn")).expect("no NUL");

    // NULL entry + NULL vocabulary: the artifact's default entry and its
    // terminal vocabulary with ids 1..n. The ISBN literal is a terminal,
    // so the start mask is non-empty and sized by the terminal count.
    let handle = unsafe { parsanol_mask_open(raw.as_ptr(), std::ptr::null(), std::ptr::null()) };
    assert!(!handle.is_null(), "default open failed: {}", last_error());
    let artifact = PargArtifact::from_json(fixture("isbn")).expect("artifact loads");
    let terminals = artifact.terminal_vocabulary().len();
    assert!(terminals > 0, "the isbn artifact has terminals");
    let wire = c_step(handle, "");
    assert_eq!(wire.len(), terminals.div_ceil(32) * 4);
    assert!(
        wire.iter().any(|&b| b != 0),
        "the ISBN literal starts the identifier"
    );
    unsafe { parsanol_mask_free(handle) };

    // NULL entry on an envelope without a default would fall back to the
    // first entry; this fixture HAS a default, so both spellings agree.
    let entry_c = CString::new("identifier").expect("no NUL");
    let explicit = unsafe { parsanol_mask_open(raw.as_ptr(), entry_c.as_ptr(), std::ptr::null()) };
    assert!(!explicit.is_null());
    unsafe { parsanol_mask_free(explicit) };
}

#[test]
fn c_mask_open_rejects_bad_input_with_last_error() {
    let raw = CString::new(fixture("isbn")).expect("no NUL");
    let entry_c = CString::new("identifier").expect("no NUL");
    let vocab_c = vocab_wire(&isbn_vocab());

    // NULL artifact.
    assert!(
        unsafe { parsanol_mask_open(std::ptr::null(), entry_c.as_ptr(), vocab_c.as_ptr()) }
            .is_null()
    );
    assert!(!last_error().is_empty());

    // A tampered envelope is rejected by the checksum gate.
    let tampered =
        CString::new(fixture("isbn").replace("parsanol-tree/v2", "parsanol-tree/v3")).unwrap();
    assert!(
        unsafe { parsanol_mask_open(tampered.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) }
            .is_null(),
        "checksum rejection"
    );

    // An unknown entry.
    let wrong = CString::new("nope").expect("no NUL");
    assert!(
        unsafe { parsanol_mask_open(raw.as_ptr(), wrong.as_ptr(), vocab_c.as_ptr()) }.is_null()
    );
    assert!(last_error().contains("unknown entry"));

    // Vocabulary wiring bugs surface, never silently mask-drain.
    for bad in [
        r#"[]"#,
        r#"[{"id": 1}]"#,
        r#"[{"text": "ISBN"}]"#,
        r#"[{"id": 1, "text": "a"}, {"id": 1, "text": "b"}]"#,
        r#"not json"#,
    ] {
        let bad_c = CString::new(bad).expect("no NUL");
        assert!(
            unsafe { parsanol_mask_open(raw.as_ptr(), entry_c.as_ptr(), bad_c.as_ptr()) }.is_null(),
            "vocabulary {bad:?} must be rejected"
        );
    }

    // Freeing NULL is a no-op.
    unsafe { parsanol_mask_free(std::ptr::null_mut()) };
}

/// The validity loop: `generations` deterministic walks per grammar, every
/// output parse-checked by the artifact oracle — the receipt's scorer.
fn assert_receipt_validity(name: &str, entry: &str, vocab: &[(u64, &str)], generations: usize) {
    let artifact = PargArtifact::from_json(fixture(name)).expect("artifact loads");
    let oracle = TokenOracle::new(
        &artifact,
        entry,
        vocab
            .iter()
            .map(|(id, text)| Token {
                id: *id,
                text: (*text).to_string(),
            })
            .collect(),
    );
    let emitter = MaskEmitter::new(oracle);
    let lowest = |mask: &parsanol::constrain::TokenBitmask| -> u64 {
        (0..mask.vocab_size as u64)
            .find(|&id| mask.is_allowed(id))
            .expect("the mask is non-empty")
    };

    let (reference_text, reference_picked, complete) = emitter
        .generate(40, lowest)
        .expect("the rust loop does not dead-end");

    let mut valid = 0usize;
    let mut tokens = 0usize;
    for _ in 0..generations {
        let (text, picked) = c_generate(name, entry, vocab, 40);
        assert!(
            artifact.parse_shape(entry, &text).is_ok(),
            "{name}: the C-driven output must parse: {text:?}"
        );
        assert_eq!(picked, reference_picked, "{name}: same walk as the receipt");
        let replay: String = picked
            .iter()
            .filter_map(|id| {
                vocab
                    .iter()
                    .find(|(vid, _)| vid == id)
                    .map(|(_, text)| (*text).to_string())
            })
            .collect();
        assert_eq!(replay, text, "{name}: the picks concatenate to the output");
        assert!(complete, "{name}: the loop reached a full parse");
        valid += 1;
        tokens += picked.len();
    }
    println!("{name}: validity {valid}/{generations} ({tokens} tokens, {reference_text:?})");
    assert_eq!(valid, generations, "{name}: validity must be 100%");
}

#[test]
fn c_mask_loop_generates_valid_isbn() {
    assert_receipt_validity("isbn", "identifier", &isbn_vocab(), 200);
}

#[test]
fn c_mask_loop_generates_valid_json() {
    assert_receipt_validity("json", "main", &json_vocab(), 200);
}

/// rs#1079: `parsanol_mask_step_into` writes the same wire into a caller
/// buffer with no per-step allocation; a short buffer writes nothing and
/// reports the needed length.
#[test]
fn c_mask_step_into_matches_step_and_reports_short_buffers() {
    let artifact_raw = CString::new(fixture("json")).expect("no NUL");
    let entry_c = CString::new("main").expect("no NUL");
    let vocab = json_vocab();
    let vocab_c = vocab_wire(&vocab);
    let handle =
        unsafe { parsanol_mask_open(artifact_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!handle.is_null(), "mask_open failed: {}", last_error());
    for prefix in ["", "{", "{\"", "{\"a\"", "{\"a\":1}", "{\"a\"}"] {
        let wire = c_step(handle, prefix);
        let mut buf = vec![0u8; wire.len()];
        let mut len = 0usize;
        let rc = unsafe {
            parsanol_mask_step_into(
                handle,
                prefix.as_ptr().cast::<c_char>(),
                prefix.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut len,
            )
        };
        assert_eq!(rc, PARSANOL_OK, "step_into failed: {}", last_error());
        assert_eq!(len, wire.len());
        assert_eq!(
            buf, wire,
            "the into wire must equal the step wire at {prefix:?}"
        );

        let mut len2 = 0usize;
        let rc2 = unsafe {
            parsanol_mask_step_into(
                handle,
                prefix.as_ptr().cast::<c_char>(),
                prefix.len(),
                std::ptr::null_mut(),
                0,
                &mut len2,
            )
        };
        assert_eq!(rc2, PARSANOL_ERROR_BUFFER_TOO_SMALL);
        assert_eq!(
            len2,
            wire.len(),
            "the short call reports the required length"
        );

        let mut short = vec![0xAAu8; wire.len().saturating_sub(1)];
        let mut len3 = 0usize;
        let rc3 = unsafe {
            parsanol_mask_step_into(
                handle,
                prefix.as_ptr().cast::<c_char>(),
                prefix.len(),
                short.as_mut_ptr(),
                short.len(),
                &mut len3,
            )
        };
        assert_eq!(rc3, PARSANOL_ERROR_BUFFER_TOO_SMALL);
        assert_eq!(len3, wire.len());
        assert!(
            short.iter().all(|&b| b == 0xAA),
            "a short buffer is not touched"
        );
    }
    unsafe { parsanol_mask_free(handle) };
}

/// rs#1168: `parsanol_mask_advance_into` appends the chosen token to the
/// session's own prefix — the wire equals `parsanol_mask_step_into` on the
/// accumulated prefix at every step. A short or zero-length buffer is
/// refused WITHOUT advancing the prefix (the retry with the full buffer is
/// the mask at prefix + token), and a rewind through `step_into` followed by
/// advancing agrees again.
#[test]
fn c_mask_advance_into_matches_step_into_and_refuses_short_buffers_atomically() {
    let artifact_raw = CString::new(fixture("json")).expect("no NUL");
    let entry_c = CString::new("main").expect("no NUL");
    let vocab = json_vocab();
    let vocab_c = vocab_wire(&vocab);
    // The reference handle steps whole prefixes; the advance handle only
    // ever sees the chosen tokens (its own prefix is the session's).
    let ref_handle =
        unsafe { parsanol_mask_open(artifact_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!ref_handle.is_null(), "mask_open failed: {}", last_error());
    let handle =
        unsafe { parsanol_mask_open(artifact_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!handle.is_null(), "mask_open failed: {}", last_error());

    // c_step allocates and frees its own wire; the prefix is the whole
    // accumulated text.
    let mut prefix = String::new();
    for token in ["{", "\"", "a", "\"", ":", "1", "}"] {
        let mut next = prefix.clone();
        next.push_str(token);
        let want = c_step(ref_handle, &next);
        let n = want.len();

        // A zero-length sizing call reports the wire length and does not
        // advance.
        let mut len = 0usize;
        let rc = unsafe {
            parsanol_mask_advance_into(
                handle,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                std::ptr::null_mut(),
                0,
                &mut len,
            )
        };
        assert_eq!(rc, PARSANOL_ERROR_BUFFER_TOO_SMALL);
        assert_eq!(len, n, "the sizing call reports the wire length");

        // A short buffer is refused, untouched, and does not advance.
        let mut short = vec![0xAAu8; n - 1];
        let mut len = 0usize;
        let rc = unsafe {
            parsanol_mask_advance_into(
                handle,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                short.as_mut_ptr(),
                short.len(),
                &mut len,
            )
        };
        assert_eq!(rc, PARSANOL_ERROR_BUFFER_TOO_SMALL);
        assert_eq!(len, n);
        assert!(
            short.iter().all(|&b| b == 0xAA),
            "a short buffer is not touched"
        );

        // The retry with the full buffer is the mask at prefix + token (the
        // two refused calls above must not have moved the prefix).
        let mut buf = vec![0u8; n];
        let mut len = 0usize;
        let rc = unsafe {
            parsanol_mask_advance_into(
                handle,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut len,
            )
        };
        assert_eq!(rc, PARSANOL_OK, "advance failed: {}", last_error());
        assert_eq!(len, n);
        assert_eq!(buf, want, "advance wire diverged at {next:?}");
        prefix = next;
    }

    // Rewind through the whole-prefix step, then advance from the rewound
    // prefix: the session's own prefix is the rewound text again.
    let rewind = "{\"key\": ";
    let want = c_step(ref_handle, rewind);
    let n = want.len();
    let mut buf = vec![0u8; n];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_step_into(
            handle,
            rewind.as_ptr().cast::<c_char>(),
            rewind.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_OK, "rewind step failed: {}", last_error());
    assert_eq!(buf, want);
    let token = "1";
    let next = format!("{rewind}{token}");
    let want = c_step(ref_handle, &next);
    let mut buf = vec![0u8; want.len()];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_advance_into(
            handle,
            token.as_ptr().cast::<c_char>(),
            token.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(
        rc,
        PARSANOL_OK,
        "advance after rewind failed: {}",
        last_error()
    );
    assert_eq!(buf, want, "the wire after a rewind + advance diverged");

    unsafe {
        parsanol_mask_free(handle);
        parsanol_mask_free(ref_handle);
    }
}

/// The runtime-grammar-update scenario's schema versions (rs#1231): the
/// same committed artifacts the benchmark drives.
fn tool_fixture(version: usize) -> &'static str {
    match version {
        0 => include_str!("../../benchmarks/published/schema-update/tool_v00.json"),
        1 => include_str!("../../benchmarks/published/schema-update/tool_v01.json"),
        _ => unreachable!("the C ABI specs use v00 and v01"),
    }
}

/// The tool-schema vocabulary: the 256 single-character head plus
/// multi-character tokens spanning the trie edges and tool names.
fn tool_vocab() -> Vec<(u64, String)> {
    let mut vocab: Vec<(u64, String)> = (0..256u32)
        .map(|b| (b as u64, char::from_u32(b).expect("a scalar").to_string()))
        .collect();
    let extras = [
        "\"search\"",
        "\"weather\"",
        "\"calc\"",
        "\"alpha\"",
        "\"beta\"",
        "\"query\"",
        "\"limit\"",
        "\"opt01\"",
        "\"tool\"",
        "\"args\"",
        "\"alpha",
        "lpha\"",
        "\"beta",
        "eta\"",
        "\"sea",
        "rch\"",
        "\": ",
        "\", ",
        "123",
        // The literal completions that cross the committed boundary at the
        // tool-value prefix (the opening quote is already consumed: the
        // tool name plus its closing quote is what the grammar matches).
        "search\"",
        "weather\"",
        "calc\"",
        "alpha\"",
        "query\"",
        "limit\"",
        "city\"",
    ];
    for (index, text) in extras.iter().enumerate() {
        vocab.push((100_000 + index as u64 * 7, text.to_string()));
    }
    vocab
}

fn vocab_wire_strings(vocab: &[(u64, String)]) -> CString {
    let items: Vec<serde_json::Value> = vocab
        .iter()
        .map(|(id, text)| serde_json::json!({"id": id, "text": text}))
        .collect();
    CString::new(serde_json::Value::Array(items).to_string()).expect("vocab wire has no NUL")
}

/// rs#1231: `parsanol_mask_update` re-targets a live handle to a new
/// artifact entry over its committed prefix. The mask it writes is
/// byte-identical to a fresh `parsanol_mask_open(new)` stepped at the
/// committed prefix; the updated handle keeps stepping identically, and
/// the mask shows the new schema (the added `alpha` tool).
#[test]
fn c_mask_update_matches_a_fresh_open_over_the_committed_prefix() {
    let old_raw = CString::new(tool_fixture(0)).expect("no NUL");
    let new_raw = CString::new(tool_fixture(1)).expect("no NUL");
    let entry_c = CString::new("main").expect("no NUL");
    let vocab = tool_vocab();
    let vocab_c = vocab_wire_strings(&vocab);

    let live = unsafe { parsanol_mask_open(old_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!live.is_null(), "mask_open(v00) failed: {}", last_error());
    let fresh = unsafe { parsanol_mask_open(new_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!fresh.is_null(), "mask_open(v01) failed: {}", last_error());

    let prefix = "{\"tool\": \"";
    let old_mask = c_step(live, prefix);
    let want = c_step(fresh, prefix);
    let alpha_id = vocab
        .iter()
        .find(|(_, text)| text == "alpha\"")
        .expect("the vocab has the alpha literal completion")
        .0 as usize;
    let allows = |wire: &[u8], id: usize| wire[id / 8] & (1 << (id % 8)) != 0;
    assert!(
        !allows(&old_mask, alpha_id),
        "v00 has no alpha tool: the mask must not allow the alpha\" completion"
    );
    assert!(
        allows(&want, alpha_id),
        "v01 adds alpha: the mask allows the alpha\" completion"
    );
    assert_ne!(old_mask, want, "the two schema versions' masks differ");

    let mut buf = vec![0u8; want.len()];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_update(
            live,
            new_raw.as_ptr(),
            entry_c.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_OK, "mask_update failed: {}", last_error());
    assert_eq!(len, want.len());
    assert_eq!(
        buf, want,
        "the update mask must equal the fresh open's at {prefix:?}"
    );

    // Both handles advance identically past the committed prefix.
    let mut live_wire = vec![0u8; want.len()];
    let mut fresh_wire = vec![0u8; want.len()];
    for token in ["a", "l", "p", "h", "a", "\""] {
        let mut live_len = 0usize;
        let mut fresh_len = 0usize;
        let live_rc = unsafe {
            parsanol_mask_advance_into(
                live,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                live_wire.as_mut_ptr(),
                live_wire.len(),
                &mut live_len,
            )
        };
        let fresh_rc = unsafe {
            parsanol_mask_advance_into(
                fresh,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                fresh_wire.as_mut_ptr(),
                fresh_wire.len(),
                &mut fresh_len,
            )
        };
        assert_eq!(live_rc, PARSANOL_OK, "advance failed: {}", last_error());
        assert_eq!(fresh_rc, PARSANOL_OK, "advance failed: {}", last_error());
        assert_eq!(live_len, fresh_len);
        assert_eq!(
            live_wire, fresh_wire,
            "the updated handle diverged after advancing {token:?}"
        );
    }

    unsafe {
        parsanol_mask_free(live);
        parsanol_mask_free(fresh);
    }
}

/// rs#1231: a committed prefix the new grammar rejects fails loudly
/// (`PARSANOL_ERROR_PARSE_FAILED`, the error naming the byte position),
/// writes no mask, and leaves the handle on its old grammar; a short
/// buffer is refused without updating; a compatible prefix updates.
#[test]
fn c_mask_update_refuses_a_rejected_prefix_loudly_and_transactionally() {
    let v00_raw = CString::new(tool_fixture(0)).expect("no NUL");
    let v01_raw = CString::new(tool_fixture(1)).expect("no NUL");
    let entry_c = CString::new("main").expect("no NUL");
    let vocab = tool_vocab();
    let vocab_c = vocab_wire_strings(&vocab);
    let live = unsafe { parsanol_mask_open(v01_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!live.is_null(), "mask_open(v01) failed: {}", last_error());

    // Accepted by v01, rejected by v00: `alpha` is a v01 tool.
    let prefix = "{\"tool\": \"alpha";
    let old_mask = c_step(live, prefix);
    assert!(
        old_mask.iter().any(|&byte| byte != 0),
        "v01 accepts the prefix"
    );

    let mut buf = vec![0xAAu8; old_mask.len()];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_update(
            live,
            v00_raw.as_ptr(),
            entry_c.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_ERROR_PARSE_FAILED);
    let message = last_error();
    assert!(
        message.contains("byte 10"),
        "the error names the byte position: {message}"
    );
    assert!(
        buf.iter().all(|&byte| byte == 0xAA),
        "the refused update writes no mask"
    );

    // Transactional: the handle stays on v01's grammar.
    assert_eq!(c_step(live, prefix), old_mask);

    // A short buffer is refused without updating either.
    let mut short = vec![0xAAu8; old_mask.len() - 1];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_update(
            live,
            v00_raw.as_ptr(),
            entry_c.as_ptr(),
            short.as_mut_ptr(),
            short.len(),
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_ERROR_BUFFER_TOO_SMALL);
    assert_eq!(len, old_mask.len());
    assert!(short.iter().all(|&byte| byte == 0xAA));
    assert_eq!(c_step(live, prefix), old_mask);

    // Rewound to a prefix both grammars accept, the same handle updates
    // (NULL entry = the artifact's default entry).
    let compatible = "{\"tool\": \"";
    let _ = c_step(live, compatible);
    let fresh = unsafe { parsanol_mask_open(v00_raw.as_ptr(), entry_c.as_ptr(), vocab_c.as_ptr()) };
    assert!(!fresh.is_null(), "mask_open(v00) failed: {}", last_error());
    let want = c_step(fresh, compatible);
    let mut buf = vec![0u8; want.len()];
    let mut len = 0usize;
    let rc = unsafe {
        parsanol_mask_update(
            live,
            v00_raw.as_ptr(),
            std::ptr::null(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len,
        )
    };
    assert_eq!(rc, PARSANOL_OK, "mask_update failed: {}", last_error());
    assert_eq!(len, want.len());
    assert_eq!(buf, want, "the default-entry update mask diverged");

    unsafe {
        parsanol_mask_free(live);
        parsanol_mask_free(fresh);
    }
}
/// rs#1229: `parsanol_mask_advance_forced_into` reports the forced run —
/// the forced token ids, their text (the forced byte/char prefix) and the
/// count — writes the mask at the reached branching state into the caller
/// buffer (the same bytes `parsanol_mask_step_into` returns at that
/// prefix), and refuses a short buffer WITHOUT advancing the prefix.
#[test]
fn c_mask_advance_forced_reports_the_run_and_matches_the_plain_wire() {
    use parsanol::ffi::c::parsanol_mask_advance_forced_into;

    let source = "grammar ForcedFfi version \"1.0.0\" edition 2 {\n\
                  main = \"{\" %x22 \"n\" \"a\" \"m\" \"e\" %x22 \":\" \" \" value \"}\"\n\
                  value = %x22 \"h\" \"i\" %x22 / %x30-39\n\
                  entry main: main\n\
                  }\n";
    let envelope =
        parsanol::parg::frontend::envelope::compile_source(source).expect("grammar compiles");
    let artifact_raw = CString::new(serde_json::to_string(&envelope).unwrap()).expect("no NUL");
    let vocab = [
        (1u64, "{"),
        (2, "\""),
        (3, "name"),
        (4, ":"),
        (5, " "),
        (6, "h"),
        (7, "i"),
        (8, "0"),
        (9, "}"),
    ];
    let vocab_c = vocab_wire(&vocab);
    let open =
        || unsafe { parsanol_mask_open(artifact_raw.as_ptr(), std::ptr::null(), vocab_c.as_ptr()) };
    let ref_handle = open();
    assert!(!ref_handle.is_null(), "mask_open failed: {}", last_error());
    let handle = open();
    assert!(!handle.is_null(), "mask_open failed: {}", last_error());

    let call_forced = |h: *mut ParsanolMask, token: &str, max_forced: usize, cap: usize| {
        let mut buf = vec![0u8; cap];
        let mut len = 0usize;
        let mut result: *mut c_char = std::ptr::null_mut();
        let rc = unsafe {
            parsanol_mask_advance_forced_into(
                h,
                token.as_ptr().cast::<c_char>(),
                token.len(),
                max_forced,
                buf.as_mut_ptr(),
                cap,
                &mut len,
                &mut result,
            )
        };
        let json = if result.is_null() {
            None
        } else {
            let text = unsafe { CStr::from_ptr(result) }
                .to_string_lossy()
                .into_owned();
            unsafe { parsanol_parg_free(result) };
            Some(serde_json::from_str::<serde_json::Value>(&text).expect("result json"))
        };
        (rc, buf, len, json)
    };

    // A zero-length buffer is a sizing call: refused, the prefix does not
    // advance, and the reported wire length is the fixed wire length.
    let (rc, _, len, json) = call_forced(handle, "", 64, 0);
    assert_eq!(rc, PARSANOL_ERROR_BUFFER_TOO_SMALL);
    assert!(json.is_none());
    let wire = len;
    assert_eq!(wire % 4, 0);

    // From the empty prefix the grammar forces `{"name": ` in six tokens,
    // stopping at the value branch with that state's plain mask wire.
    let (rc, buf, len, json) = call_forced(handle, "", 64, wire);
    assert_eq!(rc, PARSANOL_OK, "advance_forced failed: {}", last_error());
    assert_eq!(len, wire);
    let json = json.expect("forced result json");
    assert_eq!(json["tokens"], serde_json::json!([1, 2, 3, 2, 4, 5]));
    assert_eq!(json["text"], serde_json::json!("{\"name\": "));
    assert_eq!(json["count"], 6);
    assert_eq!(json["truncated"], false);
    let want = c_step(ref_handle, "{\"name\": ");
    assert_eq!(buf, want, "the forced step's wire must be the plain wire");

    // The model samples a digit: the closing brace is then forced and the
    // returned wire is the accepting state's mask.
    let (rc, buf, _, json) = call_forced(handle, "0", 64, wire);
    assert_eq!(rc, PARSANOL_OK, "advance_forced failed: {}", last_error());
    let json = json.expect("forced result json");
    assert_eq!(json["tokens"], serde_json::json!([9]));
    assert_eq!(json["text"], serde_json::json!("}"));
    assert_eq!(json["count"], 1);
    let want = c_step(ref_handle, "{\"name\": 0}");
    assert_eq!(buf, want, "the accepting state's wire");

    // The cap truncates the run: with max_forced 3 the prefix stops at
    // `{"name`, the wire is that state's plain mask, and a zero-length
    // token call resumes the run.
    let capped = open();
    assert!(!capped.is_null());
    let (rc, buf, _, json) = call_forced(capped, "", 3, wire);
    assert_eq!(rc, PARSANOL_OK);
    let json = json.expect("forced result json");
    assert_eq!(json["tokens"], serde_json::json!([1, 2, 3]));
    assert_eq!(json["text"], serde_json::json!("{\"name"));
    assert_eq!(json["truncated"], true);
    let want = c_step(ref_handle, "{\"name");
    assert_eq!(buf, want, "the truncated state's wire");
    let (rc, buf, _, json) = call_forced(capped, "", 64, wire);
    assert_eq!(rc, PARSANOL_OK);
    let json = json.expect("forced result json");
    assert_eq!(json["tokens"], serde_json::json!([2, 4, 5]));
    assert_eq!(json["text"], serde_json::json!("\": "));
    assert_eq!(json["truncated"], false);
    let want = c_step(ref_handle, "{\"name\": ");
    assert_eq!(buf, want);

    unsafe {
        parsanol_mask_free(handle);
        parsanol_mask_free(ref_handle);
        parsanol_mask_free(capped);
    }
}

/// The json fixture with one `Re` atom's pattern replaced by `pattern`
/// and a valid checksum re-baked (rs#1237 invalid-regex fixtures).
fn json_fixture_with_regex(pattern: &str) -> String {
    let mut value: serde_json::Value =
        serde_json::from_str(fixture("json")).expect("the json fixture parses");
    let target = value["entries"]["main"]["grammar"]["atoms"]
        .as_array_mut()
        .expect("atoms")
        .iter_mut()
        .find_map(|atom| atom.get_mut("Re").and_then(|re| re.get_mut("pattern")))
        .expect("the json fixture has a Re atom");
    *target = serde_json::Value::String(pattern.to_string());
    let mut envelope = value.as_object().expect("object").clone();
    envelope.remove("checksum");
    envelope.remove("byte_checksum");
    let checksum = parsanol::parg::checksum_hex(&serde_json::Value::Object(envelope.clone()))
        .expect("checksum");
    envelope.insert("checksum".to_string(), serde_json::Value::String(checksum));
    serde_json::Value::Object(envelope).to_string()
}

/// Regression (rs#1237): `parsanol_mask_open` rejects an artifact whose
/// `Re` terminal pattern does not compile with a named error (never a
/// silently-dead session that opens fine and drains its mask on the
/// first step). The valid control opens and masks.
#[test]
fn c_mask_open_rejects_an_invalid_regex_terminal_rs1237() {
    let vocab_c = vocab_wire(&json_vocab());

    // Control: the unmodified fixture opens and its root mask is non-empty.
    let valid = CString::new(fixture("json")).expect("no NUL");
    let control = unsafe { parsanol_mask_open(valid.as_ptr(), std::ptr::null(), vocab_c.as_ptr()) };
    assert!(!control.is_null(), "control open failed: {}", last_error());
    let wire = c_step(control, "");
    assert!(
        wire.iter().any(|&b| b != 0),
        "the control mask is not empty"
    );
    unsafe { parsanol_mask_free(control) };

    // An invalid `Re` pattern: open returns NULL and the last error names
    // the invalid regex terminal (with the offending pattern).
    let invalid_json = json_fixture_with_regex("(");
    let invalid = CString::new(invalid_json.as_str()).expect("no NUL");
    let handle =
        unsafe { parsanol_mask_open(invalid.as_ptr(), std::ptr::null(), vocab_c.as_ptr()) };
    assert!(
        handle.is_null(),
        "mask_open must reject the invalid regex terminal at open"
    );
    let reason = last_error();
    assert!(
        reason.contains("invalid regex") && reason.contains("pattern \"(\""),
        "the refusal is the named InvalidRegex error: {reason}"
    );

    // The same underlying error through the Rust open doors.
    assert!(
        parsanol::constrain::SessionOracle::open_wire(&invalid_json, None, None)
            .err()
            .is_some_and(|e| e.contains("invalid regex")),
        "open_wire carries the named error"
    );
}

/// Regression (rs#1237): `parsanol_mask_accepting` reports whether the
/// session's current prefix parses completely, matching a full-prefix
/// parse at every stepped prefix (the stop-token policy's query). A
/// fresh session reports 0, a null handle is a named rejection, and the
/// mask wire is unchanged (it still steps byte-identically).
#[test]
fn c_mask_accepting_matches_a_full_prefix_parse_rs1237() {
    let raw = CString::new(fixture("json")).expect("no NUL");
    let vocab_c = vocab_wire(&json_vocab());
    let handle = unsafe { parsanol_mask_open(raw.as_ptr(), std::ptr::null(), vocab_c.as_ptr()) };
    assert!(!handle.is_null(), "open failed: {}", last_error());
    let artifact = PargArtifact::from_json(fixture("json")).expect("artifact loads");
    let entry = artifact.default_entry().unwrap_or("main").to_string();
    let accepts = |prefix: &str| artifact.parse_shape(&entry, prefix).is_ok();

    // Null handle: a named rejection, not an implicit "not accepting".
    assert_eq!(
        unsafe { parsanol_mask_accepting(std::ptr::null()) },
        -1,
        "a null handle is refused"
    );
    assert!(!last_error().is_empty());

    // Fresh session: no step yet, reports 0.
    assert_eq!(unsafe { parsanol_mask_accepting(handle) }, 0);

    // Step the prefixes: the accepting bit agrees with the full-prefix
    // parse (`parse_shape`), and the mask stays a valid non-empty/empty
    // wire as the grammar dictates.
    for prefix in [
        "",
        "{",
        "{}",
        "{\"a\"",
        "{\"a\":1}",
        "{\"a\":1,",
        "[]",
        "\"a\"",
        "1",
        "x",
    ] {
        let _ = c_step(handle, prefix);
        let got = unsafe { parsanol_mask_accepting(handle) };
        let want = c_int::from(accepts(prefix));
        assert_eq!(
            got, want,
            "parsanol_mask_accepting at {prefix:?} (full-prefix parse says {want})"
        );
    }

    // The accepting bit is stable across a repeated step at the same
    // prefix and flips correctly on a rewind.
    assert_eq!(unsafe { parsanol_mask_accepting(handle) }, 0);
    let _ = c_step(handle, "{}");
    assert_eq!(unsafe { parsanol_mask_accepting(handle) }, 1);
    let _ = c_step(handle, "{}");
    assert_eq!(unsafe { parsanol_mask_accepting(handle) }, 1);
    let _ = c_step(handle, "");
    assert_eq!(unsafe { parsanol_mask_accepting(handle) }, 0);

    unsafe { parsanol_mask_free(handle) };
}
