# The keystroke-step diet: sorted shift index, in-place input patch, deferred bounds (2026-12-21, #1052)

The 2026-12-16 boundary-edit fast path put all 200/200 trace steps on the
fast path, but the dominant single-leaf step was still at tree-sitter's
band: a fixed set of O(document) maintenance passes sat inside every
keystroke. This round cuts four of them, leaving the arena's span shift
as the measured remainder.

## 1. What changed

- **Sorted leaf-index prefix + binary-searched span shift (`arena.rs`).**
  `AstArena::input_ref_index` (4,400 leaves on doc0, 47,141 on doc3) is
  sorted by offset once at priming
  (`prime_leaf_pos` -> `sort_input_ref_index`) and after a compaction's
  rebuild. Monotone suffix shifts preserve the order; an ordered append
  extends the sorted prefix; an in-place offset change, a swap-removal,
  or a deletion shift that lands the moving suffix's first offset below
  the prefix's last one demotes the claim to 0 (the full-scan fallback).
  `shift_input_refs` now binary-searches its cutoff in the sorted prefix
  and walks only the suffix that actually moves — the old loop scanned
  all 47,141 index entries every step (~377 KB of index on doc3).
- **In-place input patch (`arena.rs`, `incremental.rs`).**
  `AstArena::patch_input` rewrites only the edit's span on the stored
  input buffer (`replace_range`, moving the tail; the buffer is the
  pre-edit document by invariant), with `update_input` reusing the
  allocation on fallback. Replaces the per-step `set_input(input.to_owned())`
  clone of the whole 152 KB document in both fast-path patch sites and
  the incumbent entry.
- **Deferred bound edits (`incremental.rs`).**
  A fast-path step moved every spine item bound at/above the edit and
  dropped the straddling item's frame (`shift_item_bounds`, 2,551 items
  on doc3). The step now logs `(es, edit-end-old, delta)` in
  `pending_bound_edits` (bounded at 64); the log is flushed in edit order
  before any step that consults the recorded bounds/frames — the
  incumbent entry of `retained_parse`, the snapshot tier, and a
  fresh/cold reset clear it — and `leaf_run_stats` replays the log for
  its diagnostic view. The flush itself keeps a binary-search prefix
  skip (item ends are non-decreasing across sequential edits).
- **Leaf-table pending shifts 4 -> 8 (`token_leaf.rs`).** The leaf
  table's row-shift batch now materializes half as often (every 8
  shifts instead of 4; `MAX_PIECES` follows the constant).
- **`plan_row` (`token_fastpath.rs`).** The step resolves the edited row
  once (needed for the lazy producer pairing anyway) and the predicate
  runs on that row instead of binary-searching the leaf table again;
  the N-check reuses the same row.

## 2. Interleaved A/B (process CPU, release `run_parsanol incremental`)

Base = origin/main `9fcfb88`; new = this branch. Both arms built once
with the same flags (release, `opt-level = 3`, `codegen-units = 16`, no
debug info — the runner profile's defaults are CGU 1 + debug info;
overridden via `CARGO_PROFILE_RELEASE_*` for build time on the heavily
loaded host). Host load average during the legs was ~50-110. Every leg
runs the whole 200-edit trace and asserts tree identity per step;
**identity_failures 0 in all 12 runs** (2,400 steps). Values: CPU per
step p50/p95 in microseconds, all-step CPU sum in milliseconds.

### doc0 (13,290 B — 4 rotated legs, 8 runs, 1,600 steps)

| leg | arm | cpu p50 | cpu p95 | cpu sum | wall p50 |
|---|---|---|---|---|---|
| 1 | base | 18 | 62 | 4.597 ms | 17.7 |
| 1 | new | 15 | 71 | 4.326 ms | 15.0 |
| 2 | new | 14 | 67 | 4.409 ms | 14.4 |
| 2 | base | 16 | 65 | 4.288 ms | 15.5 |
| 3 | base | 18 | 71 | 5.163 ms | 17.7 |
| 3 | new | 15 | 61 | 4.007 ms | 14.5 |
| 4 | new | 14 | 64 | 3.922 ms | 13.7 |
| 4 | base | 16 | 70 | 4.498 ms | 16.4 |
| **med** | **base** | **17.0** | **67.5** | **4.55 ms** | **17.1** |
| **med** | **new** | **14.5** | **65.5** | **4.17 ms** | **14.5** |

### doc3 (151,823 B — 2 rotated legs, 4 runs, 800 steps)

| leg | arm | cpu p50 | cpu p95 | cpu sum | wall p50 |
|---|---|---|---|---|---|
| 1 | base | 101 | 393 | 30.094 ms | 102.5 |
| 1 | new | 75 | 426 | 25.787 ms | 80.8 |
| 2 | new | 79 | 404 | 25.408 ms | 79.8 |
| 2 | base | 111 | 422 | 32.483 ms | 118.4 |
| **med** | **base** | **106** | **407.5** | **31.29 ms** | **110.5** |
| **med** | **new** | **77** | **415** | **25.60 ms** | **80.3** |

### Result summary (medians)

| doc | metric | base | new | change |
|---|---|---|---|---|
| doc0 | cpu p50 / wall p50 | 17.0 / 17.1 us | 14.5 / 14.5 us | **-14.7% / -15.2%** |
| doc0 | all-step CPU sum | 4.55 ms | 4.17 ms | **-8.3%** |
| doc0 | cpu p95 | 67.5 us | 65.5 us | -3.0% |
| doc3 | cpu p50 / wall p50 | 106 / 110.5 us | 77 / 80.3 us | **-27.4% / -27.3%** |
| doc3 | all-step CPU sum | 31.29 ms | 25.60 ms | **-18.2%** |
| doc3 | cpu p95 | 407.5 us | 415 us | +1.8% (noise) |

## 3. Residual profile (doc3, final build, `PARG_FASTPATH_DIAG=2`)

Medians per fast-path step (microseconds; the diag adds per-step timers
and two stderr lines, so compare shares, not absolute totals):

| phase | p50 | p90 |
|---|---|---|
| timed total | 49 | 134 |
| shift (arena + leaf-table + marks) | 39 | 103 |
| — arena span shift (`ashift`) | 33 | 65 |
| — marks splice | 1 | 3 |
| try (lookup/predicate/N/patch/bounds) | 4 | 11 |
| — patch | 1 | 3 |
| — bounds (deferred: medians 0; flush spikes) | 0 | 0 |

doc0: timed total p50 6 us, shift p50 3 (arena shift 3), try p50 2.

The dominant remaining cost is the arena span shift: every leaf above
the edit holds an absolute `InputRef` offset in a pool slot, and the
arena exposes pool nodes to callers by reference (`array_item`,
`hash_item`) and by value through value-returning accessors, so the
shift cannot be left behind a lazy map the way `LeafTable` rows are —
~half the document's ~47k leaves are rewritten per step (doc3) and ~2.2k
on doc0. The next lever is shrinking that write: a side leaf-offset
table with offset-merging accessors, or a relative-offset leaf node —
both require changing the pool-node reference contract (`array_item`,
`hash_item`) that today returns `&AstNode` directly.

## 4. Position against tree-sitter (same host, same protocol)

Tree-sitter 0.25 (Rust binding) + tree-sitter-json 0.24, `run_ts
incremental` (`parser.parse(next, Some(&old_tree))`, the edit's
`old_tree.edit` bookkeeping outside the timed call), two runs each:

| doc | tree-sitter p50 (wall) | new parsanol p50 (wall, 4 legs) | ratio |
|---|---|---|---|
| doc0 | 13.9 / 15.4 us | 13.7-15.0 us (median 14.5) | ~1.0x (at parity) |
| doc3 | 110.8 / 113.5 us | 79.8-80.8 us (median 80.3) | **1.38-1.41x below ts** |

Identity failures: 0 (tree-sitter and parsanol). On this loaded host
tree-sitter's doc3 p50 moved from the 84.4 us receipted median (quiet
host, [the fast-path band](2026-12-14-deferred-frame-band.md)) to
~111 us; the parsanol base moved from ~84-96 us to ~110 us. The prior
quiet-host band was 12.3 us parsanol vs 12.5 us tree-sitter on doc0;
doc3 is now clearly below tree-sitter, doc0 sits at parity after this
round.

## 5. Identity and gates

- Identity: `identity_failures 0` in every leg (12 runs, doc0 + doc3)
  and all runs report `fastpath 200`, `spliced 0` on both traces.
- Lib suite: `limited-cargo test -p parsanol --lib` — **780 passed, 0
  failed** (includes new
  `patch_input_rewrites_the_edit_span_in_place`,
  `the_sorted_index_shift_equals_the_full_scan_and_demotes_on_inversion`,
  and `the_fast_paths_bound_edits_defer_and_flush_in_order`).
- `incremental_retained` integration suite: **12 passed, 0 failed**.
- `clippy -D warnings`, `cargo fmt --check`, `typos`: clean.
- Public API: no public items changed; additive `pub(crate)` helpers
  only (`input_ref_index`'s sorted-prefix bookkeeping and the input
  patch helpers are `pub(crate)`).
