# The boundary-edit fast path: the item-level splice for boundary deletions (2026-12-16, #973)

The token-width fast path covers strictly-inside single-leaf edits
(doc0 184/200, doc3 170/200). The remaining steps were boundary edits:
deletions of a whole 1-byte whitespace class leaf (offending `L:boundary`),
and insertions at a leaf boundary (previously a silent lookup miss at the
shifted gap). Both are now one item-level splice step: the repetition
array is rebuilt without/with the item, the parent array's slot is
rewritten in place, and the leaf table follows. 200/200 steps take the
fast path on doc0-3 with identity failures 0.

## 1. What changed

- **The item-level boundary splice (`incremental.rs`).**
  `try_fastpath_boundary` runs when the leaf plan refuses. A deletion
  whose old span is exactly one certified 1-byte leaf, or an insertion
  whose new bytes re-lex as one certified rigid leaf immediately before
  an existing leaf, is validated against the tree and grammar before any
  write: the leaf's direct parent block must be a `:repetition` array,
  the repetition body must be a single-leaf rigid shape (ordered
  alternatives simulated on the new input for insertions), the count
  bounds must admit the new item count, the read-marks provenance check
  must pass, and the arena slot / parent handle must be coherent and
  unshared. The repetition array is then rebuilt with
  `store_tagged_array_indexed` and the containing array's slot rewritten
  with `set_array_slot` (every handle above survives); `shift_item_bounds`
  keeps the spine bookkeeping exact.
- **Leaf-table maintenance (`token_leaf.rs`).** Deleted rows are
  tombstoned in place (O(1), skipped by every lookup and dropped by the
  next materialization); surviving items' rows are retargeted to their
  cloned slots (including freshly inserted rows); an inserted leaf's row
  is appended to a small `fresh` side list (offset plus pending-shift
  base) and merged on the next materialization -- no O(rows) force pass
  on the boundary step. Lookups, `effective_rows`, `locate_*` helpers
  and slot retargeting handle tombstones and fresh rows.
- **Read-marks provenance (`read_marks.rs`, `parser/mod.rs`).** A failed
  terminal that read the byte at the start of a repetition-body iteration
  records `body + 2` in that byte's mark; other marks stay 1
  (unexplained), packed into the existing byte array (no extra array or
  splice pass). The boundary splice accepts a marked edited byte only
  when every mark there is explained by the repetition body it just
  re-simulated (e.g. the `[ ]` branch failing on a newline before the
  newline branch matches); unexplained marks still refuse.
- **Re-lex class end fix (`token_fastpath.rs`).** `relex`'s decoded-class
  arm returned the match length instead of `pos + len`; `CharRanges`
  classes (`[ ]`, etc.) now return the absolute end like the other
  admitted classes.
- **Grammar body simulation (`token_fastpath.rs`).**
  `boundary_insert_producer` / `boundary_removal_ok` locate the
  single-leaf repetition bodies reaching the sibling/deleted producer,
  check count bounds, and simulate the ordered body alternatives on the
  new input (rigid leaves only; anything else refuses).

## 2. Interleaved A/B (process CPU, 3 rotated legs per doc)

Base = origin/main `f802c16`; after = this branch. Release runner
`run_parsanol incremental`; each leg runs the whole 200-edit trace and
asserts tree identity per step. Order: leg 1 base -> new, leg 2 new ->
base, leg 3 base -> new. Every leg reported `identity_failures 0`
(12/12 runs, 2,400 steps). All values are process-CPU per step: p50/p95/max
in microseconds, sum in milliseconds. The new arm takes all 200 steps on
the fast path (`incumbent n=0`); the **former-incumbent** column is the
16 (doc0) / 30 (doc3) steps that were `i` in the base run.

### doc0 (13,290 B — 184 base fast / 16 base incumbent)

| leg | arm | all p50 | all p95 | all max | all sum | inc p50 | inc p95 | inc max | inc sum | former p50 | former p95 | former max | former sum | fast-orig p50 | fast-orig p95 | fast-orig max | fast-orig sum |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | base | 18 | 118 | 255 | 6.22 ms | 132 | 191 | 255 | 2.15 ms | 132 | 191 | 255 | 2.15 ms | 17 | 63 | 139 | 4.08 ms |
| 1 | new | 18 | 71 | 90 | 4.64 ms | - | - | - | - | 33 | 70 | 90 | 0.55 ms | 17 | 71 | 87 | 4.10 ms |
| 2 | new | 15 | 59 | 87 | 3.92 ms | - | - | - | - | 24 | 55 | 61 | 0.43 ms | 14 | 59 | 87 | 3.50 ms |
| 2 | base | 13 | 76 | 181 | 4.62 ms | 98 | 175 | 181 | 1.61 ms | 98 | 175 | 181 | 1.61 ms | 12 | 51 | 99 | 3.01 ms |
| 3 | base | 15 | 93 | 180 | 5.00 ms | 99 | 179 | 180 | 1.70 ms | 99 | 179 | 180 | 1.70 ms | 14 | 48 | 98 | 3.30 ms |
| 3 | new | 18 | 69 | 91 | 4.59 ms | - | - | - | - | 25 | 90 | 91 | 0.51 ms | 17 | 65 | 86 | 4.07 ms |
| **med** | **base** | **15** | **93** | **181** | **5.00 ms** | **99** | **179** | **181** | **1.70 ms** | **99** | **179** | **181** | **1.70 ms** | **14** | **51** | **99** | **3.30 ms** |
| **med** | **new** | **18** | **69** | **90** | **4.59 ms** | **-** | **-** | **-** | **-** | **25** | **70** | **90** | **0.51 ms** | **17** | **65** | **87** | **4.07 ms** |

### doc3 (151,823 B — 170 base fast / 30 base incumbent)

| leg | arm | all p50 | all p95 | all max | all sum | inc p50 | inc p95 | inc max | inc sum | former p50 | former p95 | former max | former sum | fast-orig p50 | fast-orig p95 | fast-orig max | fast-orig sum |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | base | 97 | 445 | 1305 | 34.44 ms | 291 | 946 | 1305 | 11.86 ms | 291 | 946 | 1305 | 11.86 ms | 90 | 399 | 1130 | 22.58 ms |
| 1 | new | 91 | 408 | 808 | 27.02 ms | - | - | - | - | 91 | 563 | 700 | 5.59 ms | 90 | 359 | 808 | 21.43 ms |
| 2 | new | 96 | 377 | 865 | 27.57 ms | - | - | - | - | 107 | 469 | 854 | 5.57 ms | 94 | 345 | 865 | 21.99 ms |
| 2 | base | 90 | 413 | 1032 | 31.07 ms | 280 | 619 | 931 | 10.12 ms | 280 | 619 | 931 | 10.12 ms | 84 | 374 | 1032 | 20.94 ms |
| 3 | base | 89 | 419 | 988 | 30.81 ms | 294 | 725 | 916 | 10.40 ms | 294 | 725 | 916 | 10.40 ms | 83 | 353 | 988 | 20.41 ms |
| 3 | new | 98 | 408 | 931 | 28.28 ms | - | - | - | - | 104 | 468 | 690 | 5.56 ms | 97 | 355 | 931 | 22.72 ms |
| **med** | **base** | **90** | **419** | **1032** | **31.07 ms** | **291** | **725** | **931** | **10.40 ms** | **291** | **725** | **931** | **10.40 ms** | **84** | **374** | **1032** | **20.94 ms** |
| **med** | **new** | **96** | **408** | **865** | **27.57 ms** | **-** | **-** | **-** | **-** | **104** | **469** | **700** | **5.57 ms** | **94** | **355** | **865** | **21.99 ms** |

## 3. Result summary (medians)

| doc | metric | base | new | change |
|---|---|---|---|---|
| doc0 | all sum | 5.00 ms | 4.59 ms | **-8.2%** |
| doc0 | all p95 / max | 93 / 181 µs | 69 / 90 µs | -25.8% / -50% |
| doc0 | former-incumbent p50 / p95 / sum | 99 / 179 µs / 1.70 ms | **25 / 70 µs / 0.51 ms** | -74.7% / -60.9% / -69.8% |
| doc3 | all sum | 31.07 ms | 27.57 ms | **-11.3%** |
| doc3 | all p95 / max | 419 / 1,032 µs | 408 / 865 µs | -2.6% / -16.2% |
| doc3 | former-incumbent p50 / p95 / sum | 291 / 725 µs / 10.40 ms | **104 / 469 µs / 5.57 ms** | -64.3% / -35.3% / -46.4% |
| doc3 | former-incumbent max | 931 µs | 700 µs | -24.8% |

The former-incumbent band is 25 µs p50 on doc0 and 104 µs p50 on doc3,
against tree-sitter's ~84-100 µs band; the all-step sums fall on both
traces with no identity failures. A one-leg split on doc3 puts the former
boundary deletions at 82 µs p50 and the boundary insertions at 130 µs p50.

Residual: the unchanged fast-path steps (`fast-orig`) read p50 14 -> 17 µs
(doc0) and 84 -> 94 µs (doc3) on this host (sum +0.78 ms / +1.05 ms
across the trace), offset in the all-step totals by the former-incumbent
savings.

## 4. Identity and gates

- Identity: `identity_failures 0` in every leg (12 runs, doc0 + doc3) and
  in single runs of doc1 and doc2; doc0-doc3 all report `fastpath 200`,
  `spliced 0`.
- Lib suite: `limited-cargo test -p parsanol --lib` — **744 passed, 0
  failed** (includes new `the_boundary_fast_path_splices_whole_leaf_deletions_and_insertions`,
  `a_boundary_deletion_can_empty_the_repetition_array`,
  `a_tombstoned_row_is_skipped_and_purged_by_materialization`,
  `slot_lookup_disambiguates_tied_offsets_after_a_deletion_shift`,
  `a_sorted_insert_keeps_the_order_and_materializes`,
  `a_fresh_row_is_located_and_merged_by_materialization`, and
  `a_repetition_body_mark_carries_its_provenance`).
- `limited-cargo test -p parsanol --test incremental_retained` — **10
  passed, 0 failed**.
- `limited-cargo clippy -p parsanol --all-targets -- -D warnings`,
  `cargo fmt --check`, `typos`: clean.
- Public API: no public items changed; additive `pub(crate)` helpers only.

