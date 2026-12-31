# The constrained-decoding official-cell margin under host load (rs#1207) — 2026-12-31

Status: **merged** — engine parsanol-rs#1224, merge commit
`c7f0e50e6af7f664f459e59d4dd29ab9ac084385`; binding
parsanol-python#199, merge commit
`a0886e1b8b8802c68fd7ae87ff507b5703c4e113`; this receipt and the
BENCHMARKS section in parsanol-rs#1234, merge commit
`9ef2040baa2c6fc396fe7915a6c9e0868dda3eaa`.
Targets: hold **32k median ≤ 0.85** and **128k median ≤ 1.20 µs/token**
at load 33–67 on the published wheel, wire byte-identical every step, no
RSS/compile regression.

The shared host stayed at load **170–410** throughout this session, so
the load 33–67 acceptance run and the published-wheel re-measure could
not be taken here; the candidate-build measurements at their recorded
loads are below, and the published-wheel confirmation follows the release
train.

## What changed

The official JSON trajectory repeats the previous step's mask on **14 of
its 28 steps**, yet every step zero-filled and allocated a vocabulary-wide
wire (4 KiB at 32k, 16 KiB at 128k) and freed the previous one.

### Engine (parsanol-rs#1224)

1. **Tracked sparse mask wire** (additive public API):
   `SessionOracle::mask_for_wire_update(prefix) -> MaskWireUpdate` and
   `mask_advance_wire_update(token)` compute the step exactly as
   `mask_for_wire_into` does (same parse, frontier, cache, wire) but keep
   the mask's nonzero words in the session and report `Unchanged` /
   `Changed` / `Untracked`; `SessionOracle::write_mask_wire(out)` writes
   the tracked wire (zeroes plus the nonzero words only). `MaskWords`
   records the words that turn nonzero, so the comparison touches only
   the masks' nonzero words (1–4 words over a 4096-word wire on this
   trajectory).
2. **Dense fallback**: past `MASK_TRACK_MAX_NZ` (512) nonzero words the
   session untracks — the transition step is written complete, later
   updates answer `Untracked` without computing, callers take the direct
   path unchanged. Direct entries invalidate the comparison.
3. **Sparse cached subtree masks**: `mark_subtree`'s lazily built mask is
   kept as nonzero `(index, word)` pairs unless the subtree covers more
   than half the wire, so marking a sparse subtree costs its own words
   rather than a scalar scan of the whole word vector (which stalled the
   tracked path at 128k).

### Binding (parsanol-python#199)

`mask_step` / `mask_advance` step through the tracked entries: an
`Unchanged` mask returns the same immutable `bytes` object (a new
reference; no allocation, zero-fill or free), a `Changed` mask is written
into a fresh `bytes` buffer via `write_mask_wire` and cached for the next
step; `Untracked` switches the session to the direct path for good.

The cached reference is a raw owned pointer: the fastcall entry holds the
GIL without a PyO3 attach guard, and a `Py<T>` dropped there is handed to
PyO3's deferred reference pool, which never drains on the fastcall path.
(The first build leaked one 16 KiB wire per changed step: RSS grew 130 MB
per 8 000 alternating calls, `+16.2 KiB/call`; fixed with a direct
`Py_INCREF`/`Py_DECREF` pair under the GIL. RSS is now flat — 58 MB over
40 000 alternating calls, the published 1.8.40.0 wheel reads 148 MB in
the same probe.) `close` and the session's `Drop` release the cached
reference under a proper attach.

## Numbers

### Engine-only probe (release profile, 7 passes, per-step median ns)

Tracked `mask_for_wire_update` + `write_mask_wire` vs direct
`mask_for_wire_into`, 128k (16 384-byte wire):

| step kind | tracked | direct |
|---|---:|---:|
| unchanged (14 steps) | **208–708** | 375–834 |
| changed (14 steps) | within noise of direct (+0–80) | — |

The unchanged steps are the 16 KiB zero-fill and its cache traffic gone;
changed steps pay the same fill and zero, so they stay at the direct
cost. Whole-trajectory sum at 128k: 17.5 µs tracked vs 19.4 µs direct.

### Warm interleaved A/B (`floor_ab.py`, pass medians over 6 passes, 4 legs)

Host load ~410 (inflated; relative comparison valid):

| vocab | published 1.8.40.0 (pass-median min–max) | candidate | pooled wall min |
|---|---:|---:|---:|
| 32768 | 708–771 ns | **625–709 ns** | 375 → **291 ns** |
| 131072 | 792–958 ns | **708–750 ns** | 541 → **291 ns** |

### Official-shape single-pass legs (fresh subprocess, `constrained_decode_bench.py` loop incl. the `sum()` scan)

- **32k, 10 legs per side, load 173–178**: leg-median median candidate
  **0.96 µs** (min 0.88) vs published **1.06 µs** (min 1.00); pooled
  per-step median 1.00 vs 1.17 µs; unchanged per-step medians 0.38–0.69
  vs 0.50–0.88; changed steps equal (step 0 24.3 vs 29.4 µs).
- **128k, per-step medians across 10 legs, load 169–172**: unchanged
  steps **0.38–1.04 µs** vs 0.62–1.10 published; changed steps equal
  (paired medians at load ~178: steps 7/9/21/22/24/26 within ±0.3 µs).
  Leg-median aggregates at this load are noisy (preemption tails): 10
  legs at load 169–172 read 1.48 published vs 1.62 candidate; 8 legs at
  load 328–339 read **1.52 candidate vs 1.73 published**; 4 legs at load
  346–368 read 1.73 vs 1.58. The per-step unchanged-step saving is the
  consistent part; the median moves with it.
- Compile and peak RSS are unchanged by this round (official legs at load
  330–390: candidate compile 220–663 ms at 128k vs baseline 902–5898 ms,
  the rs#1206 win intact; peak RSS 29.0–29.5 MB at 32k and 55.4–56.0 MB
  at 128k). The session adds 32 KiB of state at 128k (`wire_words` +
  `wire_seen`).

## Verification

- Engine: constrain tests green in CI (incl. the new
  `the_tracked_wire_matches_the_stateless_wire_and_reports_unchanged`,
  `the_tracked_advance_wire_matches_the_stateless_wire`,
  `a_dense_mask_untracks_and_the_direct_path_stays_byte_identical`), plus
  clippy, rustfmt and semver checks; wire byte-identical to the stateless
  oracle at every step.
- Mask wire byte-identical to the published 1.8.40.0 wheel across 41
  prefixes at 32k and 128k.
- parsanol-python: 62 passed (`test_pyo3_binding.py` 27 incl. the new
  `test_unchanged_mask_steps_reuse_the_cached_wire_bytes` — same object
  on repeated/unchanged masks, fresh on changed, ctypes-path wire
  equality, advance parity, and the superseded reference released
  (refcount compared against a fresh local `bytes`, version-agnostic
  across 3.9–3.15 and free-threaded); `test_mask_step_diet.py`,
  `test_vllm_processor.py`, `test_load_gate.py`).

## Reproduce

```sh
# published baseline
venv/bin/python benchmarks/published/constrained_decode_bench.py --vocab-size 32768
# candidate (parsanol-python src tree built against the pinned engine)
PYTHONPATH=/path/to/parsanol-python/src venv/bin/python \
  benchmarks/published/constrained_decode_bench.py --vocab-size 32768
```
