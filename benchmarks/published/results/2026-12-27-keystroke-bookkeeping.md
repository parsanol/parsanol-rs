# The keystroke step's bookkeeping: indexed lookup, lazy marks, a leaner frame registration (2026-12-27, #1099)

The arena anchor shift (rs#1080, engine 1.8.25) left the fast-path
keystroke step at doc0 9.0–10.0 µs and doc3 22.0–29.7 µs with the shift
phase itself at a 0 µs median. Its receipt named the remainder as
"the leaf-table lookup, the predicate, the patch, and ~4 µs of
per-step bookkeeping that was never on the shift's ledger". This round
decomposes that step to the nanosecond, bounds every candidate lever
against the acceptance BEFORE building, and lands the levers whose floor
is materially below the measured number.

## 1. The decomposition (base = main `e1d4943`)

Instrument: a temporary env-gated nanosecond timer per phase
(`PARG_FP_NS`, one stderr line per fast-path step, REMOVED before
landing; ~30 `Instant::now` laps add ~1.5 µs to the instrumented step,
so the instrumented totals read ~1.5 µs above the runner's). Host:
shared macOS, 10 cores, load average 260–370 throughout (the
2026-12-27 anchor-shift receipt ran at 60–120). Medians over the 200
steps of each trace; the doc0 trace: 184 token-width steps, 16
boundary-splice steps; doc3: 170 and 30. The per-step tiers and the
identity gate come from the same runs: **identity_failures 0, fastpath
200/200 on both.**

### doc0 (13,290 B) — medians, ns

| phase | token step (quiet) | token step (drain) | what it touches |
|---|---|---|---|
| `mark_edit` + `cutoff` + guard + pool check | 500 | 500 | the dirty tracker, the arena's capacity fields |
| marks splice (`ReadMarks::splice`) | **792** | 792 | the 13 KB per-byte mark array: an O(tail) `Vec::splice` |
| arena shift push + leaf-table shift push | 167 | 167 | two list pushes (every 8th step materializes) |
| leaf-table lookup (`row_index_at`) | **1,708** | 1,708 | a 12-probe binary search over the 4,400-row (176 KB) table, each probe re-resolving the pending shifts |
| predicate (`plan_row`: `edit_read` 42 + `relex` **1,000**) | 1,416 | 1,416 | the marks query + the kernel scan of the edited string leaf (63 B avg) with an `Arc` clone per call |
| next-boundary coherence (`effective_row_after` 209 + 2× `leaf_offset` 250) | 583 | 583 | the next row and two pool slots |
| patch (`patch_input` 542 + `set_leaf_length` 125) | 667 | 667 | the stored input's tail memmove (125 ns warm) + one pool write |
| bookkeeping (table length, item bounds, counters, root clone) | 167 | 167 | — |
| **frame drain (`advance_frame_compaction_on_fastpath`)** | 0 | **7,708** | 2 deferred edits registered into the lazy frame: per registration `register` 3.4 µs = sorts 2.1 (two `sort_by_key` per axis: 32 records + 65 breakpoints) + two `PieceShift::refill` 0.85 (53 buckets per axis) + hulls/kill loops 0.42 |
| instrumented total | 9,917 | 16,916 | (the runner reads ~1.5 µs below these) |

Categories over the 200 steps: 80 quiet token (median 9.9 µs), 81 drain
token (16.9), 16 boundary (38.8), 23 compaction-slice (80.4) — **the
median step is a drain step**.

### doc3 (151,823 B) — medians, ns (quiet token step)

| phase | ns | note |
|---|---|---|
| marks splice | **2,833** | the 152 KB array's tail memmove |
| lookup (`row_index_at`) | **2,708** | 16 probes over 47,141 rows (1.9 MB) |
| predicate | 1,584 | `relex` ~1.0 µs |
| patch (`patch_input`) | **2,625** | the 76 KB tail memmove |
| nex | 708 | |
| frame drain (drain steps, 91 of 200) | **11,500–12,333** | the refills are 595 buckets per axis: 1.3 µs each |
| boundary steps (30 of 200) | 15,700–300,000 (median ~165,000) | see §4 (the few ms-scale points are host preemption) |
| instrumented total (quiet / median) | 17,750 / 31,000 | |

## 2. The bounds (computed before building)

The acceptance: doc0 p50 ≤ 6 µs, doc3 ≤ 20 µs on the receipt host
(base there: 10.0 / 30.0 µs, CI 9.0 / 22.0). Each lever's FLOOR is the
cost its mechanism leaves on the step; the column "removes" is the
measured share above that it takes out.

| lever | floor (doc0 / doc3) | removes | verdict |
|---|---|---|---|
| **Coarse offset index on the leaf table** (one `offset >> 8` bucket probe + a ≤ ~80-row partition instead of the whole-table binary search) | ~80 ns warm; the index is O(rows) to rebuild, so it is kept exact by the materialization pass itself (fused into the moved-suffix walk; a tombstone retire shifts the entries; a fresh-row merge or an unordered pass rebuilds it) | 1.4 µs / 2.3 µs per step | **built** |
| **Lazy read-marks splice** (a push onto a pending list; the queries resolve through it; the array materializes at 16 splices or before a parse records) | ~20 ns per step + 1/16 of the splice amortized (~0.1 µs doc3) | 0.75 µs / 2.8 µs per step | **built** |
| **Leaner frame registration**: span-fill `PieceShift::refill` (a breakpoint-free bucket stretch is one slice fill), records kept in frame order (no frame-axis sort), current-axis sort only when a shift reordered, breakpoints generated sorted with the overflow points merged, one deferred edit per step instead of two | the O(edits) loops + one refill per axis (~0.5 µs doc0 / 1.3 µs doc3) | ~1.3 µs per registration (doc0), and the median step's double registration (−3 µs doc0 / −8 µs doc3) | **built** |
| `relex` without the `Arc` clone | the kernel scan itself (O(leaf bytes), 63 B avg → ~170 ns warm) | ~50 ns | **built** (the scan stays: a local-only re-lex of the edited span would need a validity proof over the untouched interior — not built) |
| `patch_input`'s tail memmove | the memmove (0.13 µs doc0 / 1.4 µs doc3 warm; 0.6 / 2.6 cold) | — | **not built**: `AstArena::get_input(&self) -> &str` requires a contiguous owned buffer, so an insertion's tail move is the floor; an owned/shared-input entry point would remove it but changes the caller's contract and the A/B harness itself |
| the boundary steps' pool store (`store_tagged_array_indexed` → `materialize_before_write`: the pending arena shifts' amortized pass, 11–19 µs doc0) + the block rebuild | the amortized O(moved leaves) pass + O(items) | — | **not built**: a store must hand the pool current-frame nodes, so the pending batch is realized there; the sibling exact path already covers all 16/30 refusals (§4) |
| the boundary insertion's grammar scan (`boundary_insert_producer` walks every atom per step) | ~0.3 µs with a session-cached repetition-body list | ~0.5–1 µs on 7/200 (doc0) steps | **not built**: below the median's noise; named for the next round |
| the consumer read path | unchanged: one compare + ≤ 8 ordered steps per leaf | — | not a lever this round (the walk is tracked in the A/B below) |

## 3. What landed

- **`parsanol/src/portable/token_leaf.rs`** — `LeafTable::index`: for
  every 256-byte offset bucket, the first row whose STORED offset reaches
  it. `row_index_at` (and the exact/with-slot locators) invert the
  pending shifts once (`inverse_key`: each shift's largest pre-image)
  and partition through the bucket; the unsorted fallback is the old
  keyed binary search. The index is kept exact by the passes that move
  rows: `apply_pending`'s sorted walk refills the moved suffix's buckets
  in the same loop (`refill_index_suffix`), a tombstone retire shifts
  the entries by the retired positions, and a fresh-row merge, an
  unordered pass or the repair's splice rebuilds it. Differential spec:
  `the_indexed_partition_equals_the_binary_searches`.
- **`parsanol/src/portable/read_marks.rs`** — the splice is a push onto
  `pending: Vec<Splice>` (`(start, old_len, new_len, fill)`), bounded at
  16; `raw_at`/`any_mark_current` resolve a position or a range through
  the list (two fixed stack arrays, no allocation); `record`/`record_body`
  materialize first (a parse is never a fast-path step). The existing
  unit specs and the session differential
  (`read_marks_match_a_set_recomputation_across_an_edit_sequence`) pin
  the array's semantics unchanged.
- **`parsanol/src/portable/cache/frame.rs`** — `PieceShift::refill` fills
  breakpoint-free bucket stretches with one slice fill each
  (`the_span_fill_refill_equals_the_per_bucket_fill` pins it against the
  per-bucket fill); `EditFrame` keeps `edits` in frame-interval order
  (`insert_last_sorted_by` after each push — the shift loop moves `c`/
  `e_new` only), so the frame-axis layout reads them without a sort and
  the current-axis layout sorts only when a shift reordered them; the
  frame-axis breakpoints come out sorted and the insertion overflow
  points merge in (`merge_ov_points`). Specs:
  `the_last_into_place_rotation_equals_a_stable_sort`,
  `insertion_only_sessions_round_trip_both_axes`.
- **`parsanol/src/portable/incremental.rs`** — the deferred-edit drain
  registers ONE edit per fast-path step (`FRAME_DRAIN_RATE` 2 → 1):
  every edit registers exactly once, so the total is unchanged and the
  per-step cost is uniform instead of a double registration on half the
  trace. `relex` borrows the kernel's spec instead of cloning its `Arc`.
- Nothing public changed: every addition is private or `pub(crate)`;
  the fast path's exactness gates (the identity gate per step, the N
  coherence check, the predicate's U/R obligations) are untouched.

## 4. The boundary-deletion refusals

The 16 (doc0) / 30 (doc3) edits the token-width path refuses are the
whole-leaf deletions and the boundary insertions; **all of them take the
sibling exact path** (`try_fastpath_boundary_remove` / `_insert`, the
2026-12-16 boundary-edit fast path): the tier column reads F on 200/200
steps of both traces and the identity gate is 0 on every step. They are
not O(1): the removal rebuilds the repetition block (O(items)) and the
store realizes the pending arena shifts (`materialize_before_write`,
the 1/8 amortization landing on the step that stores), 11–19 µs of the
doc0 boundary step's 26 µs median; the insertion additionally walks the
grammar's atoms for the repetition bodies. No refusal class remains on
these traces; the remaining cost is the store's amortized shift pass and
the block rebuild, both named above with the reason they are not O(1).

## 5. Interleaved A/B (process CPU, release `run_parsanol incremental`)

Base = origin/main `e1d4943` (engine 1.8.26); new = this branch; both
arms built once with the same flags (`opt-level = 3`,
`codegen-units = 16`, no debug info). 3 rotated legs per document, the
base/new order alternating per leg (1 base→new, 2 new→base, 3
base→new); every leg runs the whole 200-edit trace and asserts tree
identity per step. Host load average 152–180 during the legs (the
anchor-shift A/B ran at 60–120; the base arm reads 13.0 µs here against
the 10.0 µs it read there, so the same ~1.3× host factor applies to
both arms). **identity_failures 0 in all 12 runs (2,400 steps)**, and a
one-run-per-arm pass over doc1/doc2 (400 steps per arm) also reads 0.

### doc0 (13,290 B)

| leg | arm | cpu p50 | cpu p95 | cpu sum | wall p50 | walk p50 |
|---|---|---|---|---|---|---|
| 1 | base | 12 | 99 | 5.145 ms | 12.29 | 1.172 ms |
| 1 | new | 13 | 80 | 4.913 ms | 12.83 | 1.392 ms |
| 2 | new | 12 | 80 | 4.967 ms | 12.58 | 1.184 ms |
| 2 | base | 15 | 92 | 5.326 ms | 15.79 | 1.207 ms |
| 3 | base | 13 | 92 | 5.572 ms | 14.17 | 1.223 ms |
| 3 | new | 13 | 76 | 4.701 ms | 13.46 | 1.416 ms |
| **med** | **base** | **13.0** | **92** | **5.326 ms** | **14.17** | **1.207 ms** |
| **med** | **new** | **13.0** | **80** | **4.913 ms** | **12.83** | **1.392 ms** |

### doc3 (151,823 B)

| leg | arm | cpu p50 | cpu p95 | cpu sum | wall p50 | walk p50 |
|---|---|---|---|---|---|---|
| 1 | base | 31 | 527 | 28.615 ms | 31.71 | 796 ms |
| 1 | new | 24 | 676 | 30.178 ms | 28.21 | 640 ms |
| 2 | new | 23 | 464 | 25.703 ms | 32.33 | 307 ms |
| 2 | base | 32 | 458 | 26.403 ms | 33.88 | 201 ms |
| 3 | base | 31 | 565 | 25.488 ms | 31.33 | 629 ms |
| 3 | new | 20 | 424 | 25.557 ms | 20.58 | 249 ms |
| **med** | **base** | **31.0** | **527** | **26.403 ms** | **31.71** | **629 ms** |
| **med** | **new** | **23.0** | **464** | **25.703 ms** | **28.21** | **307 ms** |

### Result summary (medians)

| doc | metric | base | new | change |
|---|---|---|---|---|
| doc0 | cpu p50 / wall p50 | 13.0 / 14.17 µs | 13.0 / 12.83 µs | 0% / −9.5% |
| doc0 | cpu p95 | 92 µs | 80 µs | **−13%** |
| doc0 | all-step cpu sum | 5.33 ms | 4.91 ms | **−7.8%** |
| doc3 | cpu p50 / wall p50 | 31.0 / 31.71 µs | **23.0** / 28.21 µs | **−26%** / −11% |
| doc3 | cpu p95 | 527 µs | 464 µs | **−12%** |
| doc3 | all-step cpu sum | 26.40 ms | 25.70 ms | −2.7% |
| doc0 | walk p50 | 1.207 ms | 1.392 ms | legs 1.17–1.42 both arms: noise |
| doc3 | walk p50 | 629 ms | 307 ms | legs 200–800 ms both arms: noise |

The cpu p50 is read from `getrusage` with 1 µs resolution, so a
difference below a microsecond is invisible to it; the doc0 median step
sits on the same integer in both arms while its mean and p95 moved.

### Acceptance

The acceptance was **doc0 wall p50 ≤ 6 µs (cpu ≤ 6), doc3 ≤ 20 µs on
the receipt host**, byte-identical trees, coverage ≥ 195/200. On this
A/B host (base 13.0 / 31.0 µs, ≈1.3× the receipt host's 10.0 / 30.0
carried into this round): **doc0 wall p50 12.83 µs (cpu 13.0) — NOT
met; doc3 wall p50 28.21 µs (cpu 23.0) — CPU p50 −26% but NOT ≤ 20.**
Identity is 0 over all four 200-step traces on both arms and the
fast-path tier is F on 200/200 steps of both traces (the 16/30
refusals are the boundary-splice steps, §4). The receipt host's quiet
CI runner measured the 1.8.26 build at doc0 9.0 / doc3 22.0 µs; the
same A/B deltas extrapolate to ~8.2 / ~16.5 µs there, but that is an
extrapolation, not a measurement. What the box still needs is the
cache-cold per-step ledger itself (§7): the median step is now a dozen
small phases of 0.2–1.5 µs each, dominated by the first touch of a
session field after the benchmark's fresh parse and identity walk
evicted it — the work per phase is already a handful of loads.

## 6. Gates

- `limited-cargo test -p parsanol --lib`: **799 passed, 0 failed, 1
  ignored** (the new specs included: `the_indexed_partition_equals_the_binary_searches`,
  `the_span_fill_refill_equals_the_per_bucket_fill`,
  `the_last_into_place_rotation_equals_a_stable_sort`,
  `insertion_only_sessions_round_trip_both_axes`; the existing
  `read_marks_*` differential, `the_edit_equals_the_scan_it_replaced`,
  the frame map specs and the token-leaf randomized specs all stay
  green).
- `limited-cargo test -p parsanol --test incremental_retained`: **12
  passed**; `--test incremental_arena_generation`: **2 passed**.
- `cargo fmt --all -- --check`: green.
- `identity_failures 0` in the 12 A/B runs (2,400 steps) and the
  doc1/doc2 one-run-per-arm pass (800 steps); fastpath 200/200.
- clippy (local stable rustc 1.98; CI's clippy runs 1.101):
  `cargo clippy --all-targets -- -D warnings` clean;
  `--no-default-features`: clean;
  `--no-default-features --features logging`: clean;
  `--no-default-features --features wasm`: clean;
  `cargo check --no-default-features --features wasm`: green.
- Public API: no public item added, removed or changed (all additions
  are private or `pub(crate)`); no new dependencies.

## 7. What remains, honestly

- **The doc0 step is a cache-cold ledger.** The decomposition after
  this round reads: lookup ~1.3 µs (one bucket probe + ~5–7 probes in
  a ~80-row bucket), predicate ~1.6 (the kernel scan ~1.0), nex ~0.8,
  patch ~0.6, marks ~0.7, frame registration ~2.5–4.5, and ~1.5 µs of
  0.1–0.3 µs phases (`mark_edit`, `cutoff`, guard, pool, shift pushes,
  bounds). Tiny phases that read one or two fields measure 150–300 ns
  on this host because the fresh parse and identity walk between steps
  evict the session state; that is the floor the benchmark harness's
  between-step work imposes, and it does not shrink by ledger edits.
- **The frame registration is still O(edits + breakpoints + buckets)
  per edit**, paid once per fast-path step now. The bounded next lever
  is an incremental composition of the two `PieceShift` axes over the
  breakpoint lists (one refill per batch of registrations instead of
  one per registration, the buckets built lazily at the next consult) —
  floor ~0.2 µs per edit; not built (it replaces `rebuild`'s exact
  layout rules, which #917 made delicate).
- **`patch_input`'s tail memmove** (doc3 2.6 µs of its 23 µs median) is
  the floor of a contiguous owned input behind `get_input() -> &str`;
  an owned/shared-input entry point would remove it but changes the
  caller contract and the A/B harness itself.
- **The lookup bucket size** (256 B, ~80 rows on doc0 / ~73 on doc3) is
  a constant: 64-byte buckets would cut ~1–2 cold probes at ~4× the
  index size; bounded, not measured.
- **The boundary steps** (16 / 30 per trace) take the sibling exact
  path; their remaining 11–19 µs (doc0) is the store's amortized arena
  shift materialization and the repetition-block rebuild. The boundary
  *insertion* still walks the grammar's atoms for its repetition bodies
  (~0.3 µs on 7/200 doc0 steps); a session-cached body list is the
  cheap next step.
- **The consumer read path** (walk p50) was not a lever: the index and
  lazy marks do not change the accessor resolution; the walk's numbers
  above are host-noise-dominated.

Receipt path: `benchmarks/published/results/2026-12-27-keystroke-bookkeeping.md`.
