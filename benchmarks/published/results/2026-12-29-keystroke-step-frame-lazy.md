# The keystroke step after the pending shift: the frame's lazy axis refill, the batch registration, the small-span marks query (2026-12-29, #1099 round 2)

The previous round (`2026-12-27-keystroke-bookkeeping.md`) left the
fast-path step at doc0 13.0 / doc3 23.0 µs cpu p50 on a loaded A/B host
(9.0 / 22.0 on the CI receipts runner) against the acceptance's
doc0 ≤ 6 µs / doc3 ≤ 20 µs, with the lever list in its §7. This round
bounds those levers against the acceptance BEFORE building, lands the
ones with a floor materially below the measured number, and re-measures
interleaved against the current main (origin/main `f833626`, the 1.8.32
release). The doc0 box is **still not met on this host** (8.0 → 7.0 µs
cpu p50 in the pooled A/B; the host's own interference dominates the
p50 at load 25-50 — see §5), doc3 **is met** (24.0 → 14.0 µs cpu p50).

## 1. The bounds (computed before building)

Acceptance: doc0 fast-path step wall p50 ≤ 6 µs (cpu ≤ 6), doc3 ≤ 20 µs
on the receipt host, interleaved A/B against main; identity 0 over the
200-step traces on all four documents; fast-path coverage ≥ 195/200
(or the remaining refusal class named).

Base (origin/main `f833626`): brief read doc0 incr_p50 11.5 µs (cpu 11),
doc3 27 µs (cpu 21); the interleaved legs this session read base doc0
10.4-12.5 µs wall / 10-12 cpu and doc3 26.1-34.8 / 22-24 cpu as the
host load moved 25-52. fastpath 200/200, identity 0.

Decomposition before building (temporary ns instrument, doc0 median of
200 steps, `PARG_FASTPATH_DIAG=2`; the diag timers add ~1 µs to the
step, so the runner reads ~1.5-2 µs above the phase sum):

| phase | median ns | note |
|---|---|---|
| lookup (`row_index_at` + `row_at_index`) | 791 | 256-byte buckets, ~80 rows |
| predicate (`plan_row`: marks query + relex) | 666 | the kernel scan is the bulk |
| nex (`effective_row_after` + 2 `leaf_offset`) | 375 | two pool reads |
| patch (`set_leaf_length` + `patch_input`) | 500 | the tail memmove |
| marks splice (`ReadMarks::splice`) | 250 | any_mark_current's 1 KB stack arrays |
| **frame drain** (`advance_frame_compaction_on_fastpath`) | **2,458** (159/200 steps; mean 7,505 incl. compaction slices) | one deferred registration per step: the from-records `rebuild` + two `PieceShift::refill`s (53 buckets doc0, 595 doc3) |
| cutoff / bounds / untimed | ~850 | incl. the unconditional `Instant::now` pairs |

doc3's: lookup 2.7 µs, patch 2.6 (76 KB tail memmove), pred 1.6, nex
0.7, frame drain 11.5-12.3 µs per drain step (595 buckets per axis).

| lever | floor | removes | verdict |
|---|---|---|---|
| **Lazy bucket refill of both `PieceShift` axes** (stage the breakpoint lists per registration; build the buckets at the consult entry points — `get_framed`, `insert`, the retention, the compaction's dense fill; a stale `at` binary-searches the list) | the from-records layout (~32 records, ~100 breakpoints per axis) ~1.0-1.5 µs per registration | the two bucket refills per registration (frame median 2.46 → 1.5 µs doc0; the 595-bucket refills on doc3) | **built** |
| **Batch registration at the deferred log's bound** (drop the per-step watermark drain: deferred edits register only when the log hits `DEFERRED_FRAME_EDITS_MAX` = 32 or a step consults; the frame's budget is still reached on a fast-path step, the compaction stays sliced) | 0 µs on the median step; every edit registers once, in order; the batch (≤32 × ~1.5 µs) + slices land on 1-in-32 steps | the remaining full registration on 159/200 doc0 steps and every doc3 drain step | **built** |
| **Small-span read-marks query** (byte-wise through the pending splices for spans ≤ 8 bytes instead of the interval decomposition's two 33-pair stack arrays ~1 KB zeroed + walk) | ~0.05-0.1 µs | ~0.15-0.25 µs of marks + the edit_read half of pred | **built** |
| **64-byte leaf-table index buckets** (`INDEX_SHIFT` 8 → 6: ~20 rows/bucket doc0, ~18 doc3 vs ~80/73) | ~0.4-0.5 µs | 1-2 cold probes (~0.15-0.3 µs) | **built** |
| **Folded own-slot coherence** (`set_leaf_length_at_offset`: check + rewrite in one pool read) and **end reuse** (`effective_row_after_end` with the resolved end) | the leaf read + write; no second key pass | ~0.15-0.3 µs (nex 0.38 → 0.10, patch 0.50 → 0.30) | **built** |
| **Diag clock gating** (the unconditional `Instant::now` pairs in `retained_parse` behind the diag switch) | 0 | ~0.2-0.4 µs | **built** |
| **Incremental composition of the two `PieceShift` axes from the previous breakpoint list** (edit the staged list in place by position: shift the tail, splice the new record's breakpoints) | ~0.2 µs/edit in theory | — | **sank** (§4: collapsed-deletion ties make any position-local rule diverge from the record-key layout) |
| boundary-insertion repetition-body list cache | ~0.3 µs on 7/200 doc0 steps | — | **not built**: boundary steps are not the median; named in §7 |
| `patch_input`'s tail memmove | 0.13-0.5 µs doc0, 2.6 doc3 | — | **not built**: the floor of `get_input() -> &str` (as last round) |

## 2. What landed

- **`parsanol/src/portable/cache/frame.rs`** — `PieceShift` keeps the
  staged breakpoint list `points` (the authority) and a `built` flag:
  `stage` takes the list and marks the buckets stale; `materialize`
  refills them once; `at` answers from the buckets when current and by
  binary search over `points` otherwise. `EditFrame::materialize`
  refills both axes; `fill_dense_to_cur` materializes `to_cur` first.
  `rebuild` keeps the exact from-records layout (the previous round's
  ordering rules untouched) and now only stages.
- **`parsanol/src/portable/cache/mod.rs`** — the consult entry points
  materialize: `get_framed`, `insert` (the frame-entry translation),
  `retain_adopt_marked`, and the compaction's dense fill. The
  watermark-drain-only helper `frame_compaction_active` is gone.
- **`parsanol/src/portable/incremental.rs`** —
  `advance_frame_compaction_on_fastpath` keeps only the sliced
  compaction advance: the per-step watermark drain is removed, so the
  deferred log registers at its bound (32, in `retain_suffix_shift` —
  the code that was already there) or at a consult. The unconditional
  `Instant::now` pairs of `retained_parse` are behind the diag switch.
  `try_fastpath` folds the own-slot N coherence into the pool write
  (`set_leaf_length_at_offset`) and passes the resolved end to
  `effective_row_after_end`. A new `frame` sub-phase joins the
  `PARG_FASTPATH_DIAG=2` line; `FpSub` accumulates nanoseconds and the
  line prints tenths of a microsecond (the phases are sub-µs now).
- **`parsanol/src/portable/read_marks.rs`** — `any_mark_current` resolves
  spans of ≤ 8 bytes byte-wise through the pending list
  (`raw_at`/`map_current`); the interval decomposition stays for longer
  queries.
- **`parsanol/src/portable/token_leaf.rs`** — `INDEX_SHIFT` 8 → 6
  (64-byte buckets); `effective_row_after_end` added (the public
  `effective_row_after` delegates to it).
- **`parsanol/src/portable/arena.rs`** —
  `set_leaf_length_at_offset(slot, expected_offset, length)` (the
  coherence compare and the write in one pool read).
- Public API: additive only (everything new is `pub(crate)`); no public
  signature changed.

## 3. The decomposition after

`PARG_FASTPATH_DIAG=2` on the final build (tenths of a µs, doc0 median
of 200 steps; the diag timers included):

| phase | median µs | p90 µs | mean µs |
|---|---|---|---|
| cutoff | 0.0 | 0.1 | 0.0 |
| marks | 0.3 | 1.0 | 1.7 (16-splice materialization) |
| ashift | 0.1 | 0.7 | 3.6 (the 1-in-8 materialization) |
| tshift | 0.1 | 11.8 | 3.6 (the 1-in-8 materialization) |
| lookup | 0.7 | 1.1 | 0.7 |
| pred | 0.8 | 1.5 | 0.8 |
| nex | 0.1 | 0.3 | 0.2 |
| patch | 0.5 | 0.9 | 1.2 |
| bounds | 0.1 | 0.3 | 8.3 (the 1-in-64 bound flush) |
| **frame** | **0.2** | **41.0** | 10.6 (the batch + compaction-slice cycles: steps 33-36, 65-68, …) |
| sum | 4.0 | | |
| sum, steps with frame < 0.2 (91) | **2.5** | | |

The drain cost is gone from the median step (frame median 0.2 µs vs
2.46 µs before; 24 steps carry the batch/compaction cycles: frame > 20
µs at steps 33-36, 65-68, 97-100, 129-132, 161-164, 193-196, one
742.9 µs outlier — the fill plus a slice under host contention). The
doc3 diag reads frame at a 0.1 µs median on its quiet steps too.

## 4. What sank

**The incremental composition of the `PieceShift` axes.** Editing the
staged breakpoint list in place by position (`tail += d`,
splice/drain the replaced span) matched the from-records layout on most
sequences but diverged on collapsed deletions: a deletion collapses its
old frame interval onto one current position, so a record whose frame
interval precedes the edit's can still sit at the edit's current
position and shift (or not shift) with it — the current-axis and
frame-axis point lists carry no record identity to tell the two apart.
Found by a randomized differential against the from-scratch rebuild
(case 141 after ~3,000 edits: a deletion at current 12 shifted a record
whose frame interval ended at 8). Reverted; the from-records layout
stays (it is O(edits) ≈ 32 records, ~1.5 µs including the rebuild's
two `sorted` copies), and the bucket refill was made lazy instead. The
differential test is gone with it; the unit tests (`insertion_only_…`,
`a_deletion_beside_a_deletion_…`, the frame differential suite) stay
green, and a new spec `the_staged_axes_answer_as_the_materialized_ones`
pins stale-vs-built equality over randomized sequences.

## 5. Interleaved A/B (process CPU + wall, release `run_parsanol incremental`)

Base = origin/main `f833626`; new = this branch; both built with the
same flags. Host: shared macOS, 10 cores, load average 25-52 during the
legs (a 5× oversubscription: the same 3 µs step reads 3-4 µs at the
tail of the distribution and 10-25 µs at the median — the p50 is
interference-dominated, which is why both arms read 2-3× the CI
receipts runner's numbers). Each pooled leg runs the whole 200-step
trace and the runner asserts tree identity per step.

### doc0 (13,290 B) — 6 interleaved legs pooled (1,200 steps per arm)

| arm | wall p10 / p25 / p50 / p75 / p95 µs | cpu p10 / p25 / p50 / p75 / p95 µs |
|---|---|---|
| base | 3.4 / 5.2 / **10.4** / 25.5 / 76.7 | 3.0 / 5.0 / **10.0** / 24.0 / 60.0 |
| new | 2.3 / 3.5 / **7.2** / 23.8 / 100.0 | 2.0 / 3.0 / **7.0** / 23.0 / 75.0 |
| change | | **−31% wall p50 / −30% cpu p50**; p25 5.2 → 3.5; fraction of steps ≤ 6 µs 30% → 43% (cpu 32% → 46%) |

(an earlier 4-leg pooled run at load ~40 read base 12.3 → new 8.4 wall;
at load ~25 a 4-leg run read base 9.2 → new 8.0 — the ratio is stable
at 0.70-0.78.) The doc0 **≤ 6 µs p50 is not met on this host**: the
quiet-step phase sum is 2.5 µs, the rest of the p50 is the host's
scheduling/memory interference (the same host read the base at 9.2
when briefly quiet and 12.3 an hour later with no code change). p95
stays within the 400 µs budget ceiling.

### doc3 (151,823 B) — 2 interleaved legs

| leg | arm | wall p50 | cpu p50 | cpu p95 |
|---|---|---|---|---|
| 1 | base | 32.75 | 24.0 | 381 |
| 1 | new | 14.33 | 14.0 | 448 |
| 2 | new | 14.00 | 14.0 | 477 |
| 2 | base | 26.13 | 22.0 | 518 |

doc3 cpu p50 **24/22 → 14/14 µs (−36% to −42%) — under the 20 µs
box**. The other documents (one run per arm): doc1 base 24.1/22 →
new 15.7/16 cpu p50; doc2 base 3.25/4 → new 2.21/3.

**Identity: 0 failures in every run** (2,400 doc0 steps + 800 doc3 +
400 doc1 + 400 doc2 steps per arm); **fast-path tier 200/200 on all
four documents** in both arms.

## 6. Gates

- `cargo fmt --all -- --check`: green.
- `cargo test -p parsanol --lib`: **819 passed, 0 failed, 1 ignored**
  (includes the new `the_staged_axes_answer_as_the_materialized_ones`;
  every existing frame/leaf/marks/differential spec stays green).
- `cargo test -p parsanol --test incremental_retained`: 12 passed;
  `--test incremental_arena_generation`: 2 passed.
- clippy (local stable): `--all-targets`, `--no-default-features`,
  `--no-default-features --features logging`,
  `--no-default-features --features wasm`, all with `-D warnings`:
  clean. `cargo check -p parsanol --no-default-features --features
  wasm`: green.
- identity 0 and fastpath 200/200 as in §5.

## 7. What remains, honestly

- **The doc0 median is host noise on this host now.** The quiet-step
  phase sum is 2.5 µs (lookup 0.7, pred 0.8, patch 0.5, marks 0.3, nex
  0.1) and the measured p50 is 7.0-8.0 µs on a host whose load average
  never fell below 25 with 96 users on 10 cores. On the CI receipts
  runner (which read the 1.8.26 build at 9.0 / 22.0 µs) the same
  30-40% cut would put doc0 at ~5.5-6 µs and doc3 at ~13-14 µs — an
  extrapolation, not a measurement. The doc3 box is met here as
  measured; the doc0 box is not.
- **The frame's from-records `rebuild` (~1.5 µs per registration) is
  still O(edits) per edit** — now paid in batches of 32 (one step in
  32) instead of per step. The slice of the batch-registration step's
  own cost (32 registrations ≈ 40-50 µs) plus the compaction slices are
  the p90 tail (24 steps > 20 µs, one 742.9 µs outlier under
  contention). If the p50 ever needs to go below the quiet-step sum,
  the remaining keys are the lookup's cold row probes and the relex
  scan (both demand a per-leaf working set 2-3× larger than the 64-byte
  buckets already cut).
- **The lookup (0.5-0.7 µs) and the predicate (0.5-0.8 µs) are the
  quiet step's largest phases now**: a ~20-row in-bucket binary search
  over cold rows, and the string-shape kernel's byte loop (`in_ranges`
  linear over 3 ranges per char). An ASCII membership table per span
  spec would need a field on the public `StringSpanSpec` (semver) —
  not done.
- **The periodic materializations are the p75**: the leaf table's
  1-in-8 pass (11.8 µs p90) and the arena shift's 1-in-8 pass, the
  marks' 1-in-16 pass, the bound flush at 64 entries (33 µs steps).
  Named, not changed this round.
- **The boundary-insertion repetition-body list cache** (~0.3 µs on
  7/200 doc0 steps) is still the named cheap next item; boundary steps
  are p75+, not the median.

Receipt path: `benchmarks/published/results/2026-12-29-keystroke-step-frame-lazy.md`.
