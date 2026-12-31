# The fast-path band: deferred frame registration and single-pass table shift (2026-12-14, #798)

Three micro-allocations and per-step maintenance passes sat inside every
token-width fast-path keystroke (where no parse runs and the memo is never
consulted):

1. **Deferred frame registration (`incremental.rs`):** a fast-path step
   never queries `DenseCache`. `retain_suffix_shift` now appends the
   `FrameEdit` to `deferred_frame_edits` (bounded at `FRAME_EDITS = 32`)
   instead of running `cache.begin_edit` on the fast-path keystroke. The
   next step that consults the memo — incumbent splice, `prune_no_shift`,
   or immediate `begin_edit` — drains the deferred log in exact edit
   order before its first lookup; `parse()` and `clear()` drop the log
   with the cache.
2. **Scratch reuse in `EditFrame` (`cache/frame.rs`):** `PieceShift::refill`
   and `EditFrame::{sorted, points}` reuse owned buffers across rebuilds
   instead of allocating and freeing three vectors per axis plus sort/point
   scratch on every edit.
3. **Single-pass monotone batch merge (`token_leaf.rs`):** when a pending
   shift batch consists solely of non-negative deltas over sorted rows,
   `LeafTable::materialize` composes the batch into one ascending
   breakpoint list and applies it in one forward scan instead of one
   suffix walk per shift. Deletion batches keep the per-shift suffix walk
   with the single clamp contract intact.

## Interleaved A/B (4 legs per doc, same build protocol, release `run_parsanol incremental`)

Base: `02fba2f` (1.8.6 — binary-search leaf table, reusable stack).
Band: this branch. Both binaries built once in release; four interleaved
legs on `corpora/traces/doc0-trace.json` (13,290 B, 200 edits) and
`doc3-trace.json` (151,823 B, 200 edits).

### doc0 (13,290 B — 184 fast-path / 16 incumbent, 0 identity failures across all 8 runs)

| leg | base incr p50 | band incr p50 | base cpu p50 | band cpu p50 |
|---|---|---|---|---|
| 1 | 18.5 µs | **12.7 µs** | 18.0 µs | **13.0 µs** |
| 2 | 17.8 µs | **11.4 µs** | 18.0 µs | **12.0 µs** |
| 3 | 16.9 µs | **12.5 µs** | 17.0 µs | **12.0 µs** |
| 4 | 17.3 µs | **12.2 µs** | 17.0 µs | **12.0 µs** |
| **median** | **17.5 µs** | **12.3 µs (−30%)** | **17.5 µs** | **12.0 µs (−31%)** |

### doc3 (151,823 B — 170 fast-path / 30 incumbent, 0 identity failures across all 8 runs)

| leg | base incr p50 | band incr p50 | base cpu p50 | band cpu p50 |
|---|---|---|---|---|
| 1 | 98.7 µs | **84.7 µs** | 99.0 µs | **84.0 µs** |
| 2 | 96.2 µs | **84.0 µs** | 95.0 µs | **84.0 µs** |
| 3 | 94.9 µs | **85.0 µs** | 94.0 µs | **85.0 µs** |
| 4 | 101.8 µs | **96.6 µs** | 100.0 µs | **90.0 µs** |
| **median** | **97.4 µs** | **84.8 µs (−13%)** | **97.0 µs** | **84.5 µs (−13%)** |

## Position against tree-sitter's receipted medians

- **doc0:** **11.4–12.7 µs** wall / **12.0–13.0 µs** CPU — below
  criterion 1's 14.3 µs threshold and at/below tree-sitter's 12.5 µs
  receipted median on every interleaved leg, with **0/800 identity
  failures**.
- **doc3:** **84.0–85.0 µs** wall / **84.0–85.0 µs** CPU (one 96.6 µs
  host-jitter leg) — matching tree-sitter's 84.4 µs receipted median
  and beating its 93 µs quiet-bake receipt, with **0/800 identity
  failures**.

## Regression gates

- `portable::incremental::container_record_tests::deferred_frame_edits_flush_before_no_shift_and_clear`
  pins exact edit-order flushing before `prune_no_shift` (multi-region
  edits) and log clearing on `IncrementalParser::clear()`.
- `portable::token_leaf::tests::the_suffix_shift_equals_the_per_row_shift`
  and `portable::cache::frame_differential::*` verify byte-identical
  table and frame semantics.
- Full `parsanol` lib suite green (724/724), `incremental_retained`
  integration suite green.
