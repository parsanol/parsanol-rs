# The failure note was quadratic in a position's labels (2026-12-06)

## The finding

A grammar-size sweep for #847's crossover question (a choice of N
keyword literals, the corpus's shape: every non-matching alternative
fails at the same position) found something else: the COLLECTING failure
note was **quadratic in the number of distinct labels at one position**.
`note_failure_ref` tracked the deepest position's labels in a hash-shadowed
set, but then rescanned the ranked entry's label list linearly for every
note (`labels.iter().any(same_label)`) -- N alternatives at one position
cost N²/2 comparisons, plus the `Arc::make_mut` on both stores per note.

| alternatives | succeeding parse | failing parse |
|---|---|---|
| 1,024 | 392 us (26x the deferred pass's 15 us) | 1.39 ms |
| 256 | 40 us | 117 us |
| 64 | 7.0 us | 15 us |

And because the collecting note IS the deferred mode's cold label pass
(rs#840), every FAILING parse on a keyword-heavy grammar paid it too.

## The repair

The deepest label set already decides which labels are new there. The
ranked entry for the deepest position **mirrors** that set -- the note,
`merge_legacy_failure`, restore and clear keep them paired (each extends
both stores with the same labels) -- so the note now returns before
touching the ranked list when the set already holds the label, and pushes
without the scan when it is new. Shallower positions keep their scan
(their label counts are small). `many_labels_at_one_position_reach_the_
set_and_its_ranked_mirror` pins the mirror for 8, 64 and 300
alternatives in both passes, in first-seen order, with no duplicates.

## Measurement

Process CPU p50 per parse, 3 rotated rounds per arm, M1 Max at load
11-19; "before" is v1.6.1, "after" this branch:

| alternatives | lane | collecting before | collecting after | | deferred-mode failure, before -> after |
|---|---|---|---|---|
| 1,024 | FAIL | 1,394,024 ns | **144,044 ns** | **-90%** | 1,409,913 -> **165,854 ns (8.5x)** |
| 1,024 | ok | 391,993 ns | **76,150 ns** | **-81%** | -- |
| 256 | FAIL | 116,750 ns | **36,194 ns** | **-69%** | 120,929 -> **42,002 ns (2.9x)** |
| 256 | ok | 40,058 ns | **20,016 ns** | **-50%** | -- |
| 64 | FAIL | 15,050 ns | **9,917 ns** | **-34%** | 17,109 -> **11,906 ns** |
| 16 | FAIL | 3,381 ns | 3,067 ns | -9% | 4,055 ns |
| 4 | either | within noise | | | |

What remains on the success path is the deferral's own ground: at 1,024
alternatives the deferred pass is 15.2 us against the linear collecting
pass's 76.2 us (5x, down from 26x) -- the per-new-label hashing and
allocation. The deferral stays the default; the opt-out (#847) is now
far less punishing for the consumers that need it.

**The incremental session** (its parsers always collect) reads doc0
29.5 -> 26.5 us CPU p50 with overlapping ranges (25-32 vs 24-31) and p95
120 -> 100 us, doc3 flat (130.5 -> 129 us); identity failures 0 on both
arms -- a modest change at a loaded host (load ~20), not an established
per-edit win; criterion 1 is untouched.

## Tests

`many_labels_at_one_position_reach_the_set_and_its_ranked_mirror`; the
existing pins hold -- the collecting pass's surface equals the deferred
pass's (`the_label_opt_out_keeps_the_single_pass_and_the_same_surface`),
the quoted-literal label spec, the recovery and compatibility suites,
the C-ABI differential. fmt, clippy `-D warnings`, the lib suite, the
incremental and artifact suites, the FFI suite, the wasm type-check.
