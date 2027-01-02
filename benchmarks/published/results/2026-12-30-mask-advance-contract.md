# The incremental mask step: the token-delta contract and the flat advance (rs#1168) — 2026-12-30

Partial delivery of rs#1168. The **incremental mask contract**, the **flat
per-step advance** and the binding diet landed; the official-cell boxes
(≤ 1.0 µs/token at 32k, ≤ 1.3 at 128k) are **not met** — the residue is the
engine core (the `PortableParser` per-step lifecycle and the wire zero + trie
walk) and the remaining Python-call overhead, named at the end.

## What changed

Engine (`parsanol-rs`):

1. **`SessionOracle::mask_advance_into(token, out)`** and the C ABI
   **`parsanol_mask_advance_into(mask, text, len, out_buf, out_cap, out_len)`**
   (additive): the chosen token's text is appended to the session's own
   prefix; the returned wire is byte-identical to
   `parsanol_mask_step_into(previous_prefix + token)`. A short or
   zero-capacity buffer is refused with `PARSANOL_ERROR_BUFFER_TOO_SMALL`
   **without advancing the prefix** — a sizing call (`out_cap == 0`) is
   retried with the reported length. The session's prefix stays the whole
   prefix: `mask_step(handle, prefix)` still rewinds it, and advancing from
   the rewound prefix extends that one.
2. **`fill_mask_words_step(prefix, words, append_prev)`**: the advance path
   skips the `starts_with`/LCP scans and the `last_text` copy — the prefix
   buffer is moved out of the session, extended in place by the token, and
   restored without copying.
3. **Lazy probe-scratch seeding** (`walk_trie_node(root_level, seeded)`): a
   step whose probes the completion certificate resolves no longer copies
   the prefix into the probe scratch.
4. **O(delta) retention on the advance path**: `cache.rollback_tail(mark)`
   drops only the delta parse's provisional entries; the whole-prefix
   `retain_prefix_successes` scan over the retained prefix set was O(prefix)
   per step (it also made the advance step grow with the prefix). A cache
   that cannot roll back (recycled or resized during the parse) falls back
   to the full retain, byte-identical.
5. **Resumable named string span** (`StringSpanSpec::scan_tail` /
   `scan_checkpoint`, `parse_named_string_span_resumed`,
   `PendingCall.span_stop`): the frontier resume continues a long string
   span's scan from the previous step's clean interior EOF stop instead of
   re-scanning from the open quote, and the completeness certificate
   rescans the suffix from the same checkpoint. A stop inside an escape or
   a truncated character sequence is not a resume point and rescans as
   before.

Python binding (`parsanol-python`, `parsanol._native`):

- **`MaskSession.advance(token)`** / `_native.mask_advance` /
  `_ffi.mask_advance(handle, token, *, context=None)` — the incremental
  stepper, with the ctypes fallback driving `parsanol_mask_advance_into`
  (one closure per library/handle/thread, same shape as `mask_step`).
- **`mask_step_dispatch` / `mask_advance_dispatch`**: `_ffi.mask_step` and
  `_ffi.mask_advance` are the extension's module functions — one vectorcall
  into the extension for a `MaskSession` (no Python wrapper frame per step);
  any other handle (the ctypes path's pointer integer) is handed to
  `_ffi._mask_step_ctypes` / `_mask_advance_ctypes` unchanged.
- **One wire zero-fill**: the wire buffer is `PyBytes_FromStringAndSize(NULL,
  n)` (uninitialised per the C API) and the engine zeroes and fills it in
  place — no second zero-fill of 4 KiB (32k) / 16 KiB (128k).

## Per-step cost vs prefix length — the flat advance

`parsanol-python/benchmarks/pyo3_mask_flat.py --vocab-size 32768 --steps 4000`:
a JSON string document driven one single-byte token at a time (4,000 steps),
median wall per step by prefix-length quartile (µs):

| prefix-length quartile | advance median | whole-prefix `mask_step` median |
|---|---:|---:|
| 0–1000 | 0.67 | 0.88 |
| 1000–2000 | 0.71 | 0.96 |
| 2000–3000 | 0.71 | 1.08 |
| 3000–4000 | 0.71 | 1.29 |

- **Advance is flat**: 0.67 → 0.71 µs across a 4,000-step generation of a
  growing string (the whole-prefix API grows with the prefix: 0.88 → 1.29
  µs). Before the string-span resume the advance path grew 1.1 → 3.3 µs
  across the same quartiles (the named string-span call re-scanned from the
  open quote, and the completeness certificate with it).
- Array and object documents of the same 4,000-step size are flat too
  (quartiles 1.58 → 1.62 µs and 1.38 → 1.25 µs, same session).
- Wire identical to the whole-prefix step at 32 sampled steps (every 128th
  step), and the differential pins below hold at every step.
- Host: shared macOS (Darwin 23.1.0, Apple M1 Max, 10 cores), load averages
  74–180 across the session.

## The official cell

`benchmarks/published/constrained_decode_bench.py`, 28 steps, median of the 28
per-step wall times per leg (the official script, unchanged), candidate
source tree (`PYTHONPATH`), same host and venv as the 1.8.36.0 receipt:

| vocab | candidate legs | candidate min | xgrammar 0.2.9 legs | xgrammar min | llguidance 1.9.1 legs |
|---|---|---:|---|---:|---|
| 32k | 1.50 / 3.00 / 2.21 | **1.50** | 3.21 / 1.17 / 1.08 | 1.08 | 7.92 / 7.92 / 8.00 |
| 128k | 2.04 / 1.79 / 2.46 | **1.79** | 4.00 / 3.75 / 3.67 | 3.67 | 23.42 / 21.54 / 20.67 |

(load 159 during the legs; the 1.8.36.0 receipt's numbers on the same class
of host: 32k min 1.58 / median 1.62, 128k min 2.04 / median 2.08).

Calling-thread CPU (`time.thread_time_ns` around the official call
`mask_step(handle, prefix, context=ctx)`, 28-step walk × 30 passes per leg,
interleaved baseline = the installed 1.8.36.0 wheel vs candidate):

| vocab | baseline min-of-mins / med-of-meds | candidate min-of-mins / med-of-meds |
|---|---:|---:|
| 32k (5 legs) | 1041 / 1500 ns | **1000 / 1333 ns** |
| 128k (4 legs × 15 passes) | 1333 / 1708 ns | **1166 / 1480 ns** |

## Exactness gates

- `the_advance_step_matches_the_stateless_wire_across_tokens_and_rewinds`
  (constrain): byte-token and multi-character advances, the empty token,
  rewinds and branch switches, short-buffer refusal without advancing, the
  stateless oracle and the whole-prefix step agree at every step.
- `the_advance_step_through_a_long_string_run_matches_the_wire`: the
  opening quote, a 300-char interior run, a truncated `\u0` escape, a full
  `\u0041` escape, 40 more interior bytes and the closing quote, advanced
  token by token — the wire equals the whole-prefix step at every step and
  the stateless oracle at the checkpoints (the string-span resume path).
- `c_mask_advance_into_matches_step_into_and_refuses_short_buffers_atomically`
  (mask_ffi): the C ABI advance equals `mask_step_into` on the accumulating
  prefix, a short/zero buffer is refused untouched and does not advance,
  and a rewind through `step_into` followed by advancing agrees again.
- `tests/test_pyo3_binding.py` (parsanol-python): 24 passed (3 new advance
  tests: compiled function+method parity with `mask_step`, derived
  vocabulary sizing without consuming the token, ctypes path parity or the
  named missing-export error).
- `cargo test -p parsanol --lib`: **840 passed, 0 failed, 1 ignored**;
  `--test mask_ffi`: **7 passed**.

## Status against rs#1168

- Incremental mask contract (token delta; whole-prefix API unchanged):
  **delivered**.
- Per-step cost flat in the prefix length (4,000-step generation):
  **met** — 0.67 → 0.71 µs across the quartiles.
- Mask wire byte-identical at every step: **met** (differential pins).
- Official cell ≤ 1.0 µs (32k) / ≤ 1.3 µs (128k), a win over xgrammar on
  both: **not met** — 1.50 / 1.79 µs min on a loaded host (baseline
  1.58 / 2.04). The advance is flat and the binding diet took ~8–15% of the
  cell; what remains is the per-step engine core — the `PortableParser`
  lifecycle (ctor ~125 ns + `into_session_parts`/`last_text` ~167 ns in the
  class-leaf decomposition, blocked on the self-referential borrow) and the
  wire zero + trie walk (~125 ns at 32k) — plus the remaining Python call
  frame (~0.2 µs CPU at 32k: the cell CPU min is 1.00 µs against the
  0.83 µs in-crate core). Those are the follow-up levers on rs#1168.
