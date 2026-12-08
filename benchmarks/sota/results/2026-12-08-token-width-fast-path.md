# The token-width fast path, measured (2026-12-08)

The step (rs#882) takes an edit strictly inside one certified leaf as one
pool write. Coverage on the typing traces (rs#883): **184 of doc0's 200
edits, 170 of doc3's, identity failures 0**; the refusals left are boundary
edits. This file is the first quiet-host measurement of what the step costs,
what it saves, and what still stands in the way of the default flip.

## 1. The quiet bake (load ~4, three repetitions, opt-in vs the switch off)

| | fast-path step (tier F) | incumbent steps in that run | control (switch off) |
|---|---|---|---|
| doc0 (13 KB) p50 | **33 us** (184 steps) | 680 us (16 steps) | 38 us |
| doc3 (152 KB) p50 | **153 us** (170 steps) | 10.4 ms (30 steps) | 143 us |

Identity 0 in all twelve runs. The fast-path step was no faster than the
incumbent's token-splice step it replaces -- the design had budgeted
~9 us of floor for it -- and the incumbent steps inside a fast-path session
paid a 20-70x penalty. Both had one cause each.

## 2. The step: a kernel detection per call

`FASTPATH-STEP` (the per-phase line, `PARG_FASTPATH_DIAG`): of the step's
49 us (load 11), `try_fastpath` was **35 us**, the arena + table shift 7 us,
everything else 7 us. The re-lex of a kernel leaf called
`string_shape::detect` on every call -- re-analyzing the kernel grammar per
keystroke -- where the session already holds the certified specs. The
predicate now reads the session's `span_specs` (one detection per session):

| phase | before | after |
|---|---|---|
| `try` | 35 us | **2 us** |
| shift (arena + table) | 7 us | 7 us |
| step total | 49 us | **15 us** |

15 us at load 11 is inside the design's band (<= 14.3 us quiet) before the
quiet re-bake; the shift is now the step's largest slice (the table's
O(rows) pass -- a lazy monotonic shift removes it).

## 3. The re-seed: a hash over every record

An incumbent step re-seeds the table at its end (a splice re-derives items,
a non-fresh full parse allocates a new tree): `RESEED` showed the tree walk
~100 us and `LeafTable::seed`'s hash map over ~22k records **~450 us** on
doc0 (doc3: 1.0 ms + 1.4 ms over 15k leaves and 60k records). The seed now
pairs dense over the input without a hash (`head[start]` + a `next` chain,
first-certified-wins, O(leaves + records)): doc0's seed ~116 us and doc3's
incumbent steps 10.4 -> 2.8 ms (load 16).

## 4. The verdict, and what remains

On **doc0** (criterion 1's document) the fast-path step is now the step the
trace mostly takes, at the design's cost; the 16 incumbent steps still pay
the re-seed (~0.2 ms quiet, estimated), about what the other 184 save in
total. On **doc3** the re-seed dominates: the switch is a net loss there.
**Incremental table maintenance** -- re-pair only the re-derived item's rows
(the adoption's `new_runs`/`new_leaves` and item nodes) -- is the
prerequisite for flipping `PARG_TOKEN_FASTPATH` to the design's opt-out;
until then the fast path ships opt-in. The lazy table shift (a monotonic
transform applied at lookup, materialized at the re-seed) is the second
lever for doc3, whose step is bounded by the arena shift.

## 5. The deferred shift (rs#887)

The step's largest slice after section 2 was the table's O(rows) shift
pass (7 of 15 us on doc0; ~15 us on doc3's 15k rows). The shift is
monotonic -- the rows below the edit stay, the rest move by one delta --
so the rows stay sorted under it: `LeafTable` now keeps up to four
pending shifts and applies them to a row's key at lookup (binary search
included), materializing in one pass only when they accumulate.

| step (internal, p50) | doc0 | doc3 |
|---|---|---|
| shift (arena + marks + table) | 7 -> **4 us** | 45 us (the arena's and the marks'; the table's pass is gone) |
| `try` | 2 us | 21 us (the 152 KB `set_input` copy; the incumbent pays it too) |
| total | 15 -> **12 us** | 128 us (tier F, external) |

Identity 0 on both traces. On doc0 the fast-path step's own cost now sits
at the design's band; the incumbent steps' re-seed (section 3) remains
the blocker for the default flip on larger documents.

## 6. The quiet bake (load 4.5-4.9, three repetitions, rs#885 + rs#887)

| p50 per step | fast path on (tier F) | control (switch off) | identity |
|---|---|---|---|
| doc0 (184 of 200 steps) | **10.0 / 12.5 / 13.2 us** | 28.7 / 30.3 / 33.3 us | 0 / 0 / 0 |
| doc3 (170 of 200 steps) | **83.0 / 79.4 / 85.5 us** | 132.0 / 129.4 / 131.7 us | 0 / 0 / 0 |

The fast-path step is **2.4-3.0x the incumbent's token step on doc0** and
below criterion 1's 14.3 us (tree-sitter's ~12 us band), and 1.6x on doc3.
The incumbent steps inside a fast-path session still pay the re-seed
(doc0 ~260 us x 16, doc3 ~2.5 ms x 30): in TOTAL per 200 edits doc0 is a
wash (6.4 vs 6.0 ms) and doc3 a net loss (89 vs 26 ms). So the stated p50
criterion is met with the switch on, and the switch stays opt-in until the
re-seed is incremental (section 4).

Reproduce: `cd benchmarks/sota && PARG_TOKEN_FASTPATH=1 PARG_FASTPATH_DIAG=1
runners/parsanol/target/release/run_parsanol incremental json-artifact.json
corpora/traces/doc0-trace.json corpora/json/doc0.json` -- the per-step line
carries its tier (`F` / `i`), the summary `fastpath {}`.
