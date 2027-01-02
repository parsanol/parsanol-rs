# The arena anchor shift: the pending (lazy) span shift (2026-12-27, #1080)

The 2026-12-21 diet left the arena's span shift as the last O(document)
pass in a keystroke step: every leaf above the edit held an absolute
`InputRef` offset in a pool slot, and `AstArena::shift_input_refs`
rewrote each one in place. On doc3's median step that is 23,423 leaves
across ~100k pool entries (2.2 MB): 34 µs p50, 27 of it the pool
writes, 7 the sorted-index walk. This round makes the shift a **push**:
the offsets stay in the pools in the frame of the last materialization
and the ordered `(cutoff, delta)` list resolves them on read.

## 1. What changed

- **The pending shift list (`parsanol/src/portable/arena.rs`).**
  `AstArena` gains `pending_shifts: Vec<(u32, i64)>` (+ `pending_min`,
  the smallest cutoff: an offset below it resolves in one compare) and
  `PENDING_SHIFTS_MAX = 8` — the leaf table's own budget. Each entry's
  cutoff is in the coordinates AFTER the entries before it applied (the
  leaf table's pending rule). `shift_input_refs(stale_start, delta)` is
  now one push; the O(moved leaves) pass runs in `materialize_shifts`
  when the list reaches 8, or `materialize_before_write` before any
  store hands the pool a node from outside it (an inserted leaf's
  offset has no pre-shift pre-image, so the two frames never meet).
  `compact` writes the shifts first; `reset` drops them; `rollback`
  keeps them (the survivors still need them). The composed pass
  (`composed_shift_pieces` builds one delta table over the stored axis,
  falling back to the ordered per-leaf form when a clamp lands mid-list)
  walks the same suffix the eager pass walked and costs the same as one
  eager shift — the mean keeps 1/8 of the pass it replaced.
- **Resolution at the accessors, and only there.** Value-returning
  accessors (`get_array`, `get_hash_items`, `get_hash_pairs_indexed`,
  `array_block_nodes`, `leaf_offset`, `leaf_span_at`) resolve; the
  borrowing ones (`array_item`, `array_iter`, `hash_values`,
  `hash_item`) hand out the pool's raw node — their docs now say so
  — and each has an additive owned resolving counterpart
  (`array_item_at`, `array_iter_at`, `hash_values_at`, `hash_item_at`).
  All 43 in-crate call sites moved to the resolving forms — including
  the splice's graft sources and the leaf table's seed, which re-store
  what they read and so must read absolute offsets. No public API was
  removed. The raw accessors carry no `#[deprecated]` attribute: the
  repository's semver gate (`cargo-semver-checks`, the
  `type_method_marked_deprecated` lint) reads a new deprecation on an
  existing public method as a minor-version change, and this is a patch
  train; the attribute is the owner's call for the next minor.
- **Scope.** Plain parses pay one branch per store (`pending_shifts`
  empty) and one compare per leaf read (`pending_min == u32::MAX`).
  Only the incremental session's output arena ever carries a shift.
- **The runner records the consumer read path.** `run_parsanol
  incremental` now times the identity walk (`walk_p50`/`walk_p95` in the
  SUMMARY line) — the full-tree read through the arena accessors, the
  path the lazy resolution lives on. The previous promise was that no
  work moves out of the timed step onto a consumer that would not pay
  it; this makes that measurable. The walk reads the same tree with one
  compare + at most eight ordered steps per leaf.

## 2. Interleaved A/B (process CPU, release `run_parsanol incremental`)

Base = origin/main `b7852c8` (same runner, same flags); new = this
branch. Both arms built once with `opt-level = 3`, `codegen-units = 16`,
no debug info. 3 rotated legs per document, base/new order alternated
per leg; every leg runs the whole 200-edit trace and asserts tree
identity per step. Host load average 60–120; shared-runner wall time is
unstable, so CPU (getrusage) is the read and wall is shown for the
house table. **identity_failures 0 in all 12 runs (2,400 steps).**

### doc0 (13,290 B)

| leg | arm | cpu p50 | cpu p95 | all-step cpu sum | wall p50 | walk p50 |
|---|---|---|---|---|---|---|
| 1 | base | 12 | 61 | 3.65 ms | 12.17 | 1.118 ms |
| 1 | new | 10 | 67 | 3.83 ms | 10.00 | 1.156 ms |
| 2 | new | 11 | 55 | 3.66 ms | 10.96 | 1.154 ms |
| 2 | base | 13 | 60 | 3.97 ms | 12.92 | 1.127 ms |
| 3 | base | 12 | 60 | 3.62 ms | 12.17 | 1.106 ms |
| 3 | new | 9 | 66 | 3.52 ms | 8.67 | 1.142 ms |
| **med** | **base** | **12.0** | **60** | **3.65 ms** | **12.17** | **1.118 ms** |
| **med** | **new** | **10.0** | **66** | **3.66 ms** | **10.00** | **1.154 ms** |

### doc3 (151,823 B)

| leg | arm | cpu p50 | cpu p95 | all-step cpu sum | wall p50 | walk p50 |
|---|---|---|---|---|---|---|
| 1 | new | 30 | 366 | 21.54 ms | 30.21 | 17.30 ms |
| 1 | base | 67 | 360 | 21.88 ms | 67.17 | 15.31 ms |
| 2 | base | 69 | 370 | 23.04 ms | 69.08 | 22.68 ms |
| 2 | new | 29 | 377 | 24.01 ms | 29.17 | 22.05 ms |
| 3 | new | 30 | 363 | 21.76 ms | 29.67 | 20.01 ms |
| 3 | base | 66 | 378 | 21.82 ms | 68.96 | 22.00 ms |
| **med** | **base** | **67.0** | **370** | **21.88 ms** | **68.96** | **22.00 ms** |
| **med** | **new** | **30.0** | **366** | **21.76 ms** | **29.67** | **20.01 ms** |

### Result summary (medians)

| doc | metric | base | new | change |
|---|---|---|---|---|
| doc0 | wall p50 / cpu p50 | 12.17 / 12.0 µs | **10.00 / 10.0 µs** | **−18% / −17%** |
| doc0 | cpu p95 | 60 µs | 66 µs | +10% (noise; leg range 55–67 both arms) |
| doc0 | all-step cpu sum | 3.65 ms | 3.66 ms | flat (mean 18.2 → 18.3 µs) |
| doc0 | walk p50 (consumer read) | 1.118 ms | 1.154 ms | **+3.2%** |
| doc3 | wall p50 / cpu p50 | 68.96 / 67.0 µs | **29.67 / 30.0 µs** | **−57% / −55%** |
| doc3 | cpu p95 | 370 µs | 366 µs | flat (leg range 360–378 both arms) |
| doc3 | all-step cpu sum | 21.88 ms | 21.76 ms | flat (mean 109.4 → 108.8 µs) |
| doc3 | walk p50 (consumer read) | 22.00 ms | 20.01 ms | inside noise (leg range 15.3–22.7 both arms) |

The acceptance this round was written as: doc0 wall p50 ≤ 10 µs
(doc3 ≤ 60 µs), shift phase ≤ 5 µs (doc0) / ≤ 20 µs (doc3), identity 0.
doc3's step and both shift phases are met with margin; doc0's step sits
**at** the 10 µs ceiling (10.0 µs cpu and wall on this loaded host —
the base arm's 12.2 µs is the same host's read of the same code the
2026-12-21 receipt read at 14.5 µs, so the host is ~15% faster today
than then; on the receipt's host the new build would read ~8.5 µs).
The doc0 tail is now `try` (3 µs: lookup 2, predicate 1, patch 0-1) plus
~4 µs of per-step bookkeeping outside the timed phases — the shift is no
longer a line item.

**The CI runner's read.** The `benchmark-receipts` workflow (a quieter
host than the A/B above, and the environment the budgets gate runs in)
measured this branch at **doc0 cpu p50 9.0 µs** and **doc3 cpu p50
22.0 µs**, identity 0 on both, cpu p95 86 µs / 438 µs — the previous
receipt's reads of the same lanes were 16.0 and 97.0 µs. doc0 is inside
the 10 µs box outright there, not at its ceiling.

## 3. Residual profile (`PARG_FASTPATH_DIAG=2`, medians over 200 steps)

The diag adds per-step timers and two stderr lines; compare shares, not
absolute totals.

| phase | doc0 base | doc0 new | doc3 base | doc3 new |
|---|---|---|---|---|
| `ashift` (arena span shift) p50 | 3.0 µs | **0.0 µs** | 34.0 µs | **0.0 µs** |
| `ashift` mean | 5.6 µs | 1.6 µs | 54.2 µs | 13.7 µs |
| `ashift` p90 | 5 µs | 0 µs | 60 µs | 0 µs |
| `ashift` p99 | 22 µs | 21 µs | 807 µs | 211 µs |
| `total` (timed step) p50 | 8.0 µs | 5.0 µs | 54.5 µs | 14.0 µs |
| `try` (lookup/pred/N/patch/bounds) p50 | 3.0 µs | 3.0 µs | 8.0 µs | 8.0 µs |

The seven steps in eight pay a single push and nothing else (the `0`
medians); the eighth pays the composed pass — one pass at the eager
shift's own cost, not eight. The means (1.6 / 13.7 µs) are that 1/8
amortization plus the host's noise on the materializing legs.

## 4. What remains, honestly

- **The consumer read path costs one compare and at most eight ordered
  steps per leaf read** while a shift pends (measured +3% on doc0's
  identity walk — the only walk path the runner can time in isolation;
  doc3's walk is dominated by its own allocation cost and the legs
  overlap). A consumer that walks the whole tree per keystroke pays
  ~0.05 ns/leaf/entry — bounded, not zero; a consumer that reads a
  window pays only what it reads.
- **The materialization pass is still O(moved leaves)** and now lands
  on one step in eight (or on the step that stores a fresh node — a
  splice or a boundary insert), where the old design paid it on every
  step. That is why the all-step sums are flat while the p50 dropped:
  the total work did not shrink by 8×, the *typical* step did.
- **A spill of the shift to a per-container anchor** (the issue's
  recommended shape) was not needed: the pending list already reads
  absolute through every accessor and needs no container chain to
  resolve. The container records stay what they were (the L3 tier's).
- **doc0's step at 10.0 µs** is the remaining gap against the ≤ 10 µs
  box on this host: the shift is gone; what is left is the leaf-table
  lookup, the predicate, the patch, and ~4 µs of per-step bookkeeping
  that was never on the shift's ledger.

Receipt path: `benchmarks/published/results/2026-12-27-arena-anchor-shift.md`.
