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

## 7. The region shapes (FP-REGION, load-independent)

Every incumbent step on both traces is a DEEP-tier step whose re-derived
level-0 item IS the whole document:

| | steps | item leaves (min/med/max) | prefix | suffix | tails |
|---|---|---|---|---|---|
| doc0 | 16 | 4361 / 4365 / 4367 | 24 | 0 | 1,0,1 |
| doc3 | 30 | 47107 / 47111 / 47113 | 24 | 0 | 1,0,1 |

So an item-scoped repair CANNOT walk the item: the walk must be
fresh-only, keyed on the step's pool watermark (a child's pool slot is
at or above its container's, so container freshness decides subtree
freshness). The structures that hide fresh slots under old containers,
each found by the FP-REPAIR cross-check refusing:

1. the deep surgery patches a member into a MEMO-HIT old list IN
   PLACE (set_array_slot) -- the fresh member needs its own walk root
   (`deep_patch`'s deepest);
2. the splice's own wrapper rebuild (`:sequence`/`:repetition`/hash,
   every step) re-copies its direct leaf members -- leading siblings
   at offset 0 change slots every step -- so the walk root is the
   final `inner`;
3. the two roots overlap, so the walk lists dedupe by slot (a
   twice-restored slot would find its row already consumed).

## 8. The repair (2026-12-08, PARG_FASTPATH_DIAG runs)

Phase 1 walks the roots' fresh containers only, collecting the fresh
leaves; each fresh leaf's own span (+1 past the end) is a drop span --
no region-span drops, so a rebuilt member far from the edit cannot
enlarge them. Phase 2 repeats the walk: a memo-hit old container
descends only when its span intersects a drop (its rows are dropped
and restored BY SLOT), everything else keeps its row. Fresh leaves
pair from the step's own records (the bridge path's capture, the deep
path's probe frame made absolute); a leaf with no exact record stays
Unsafe exactly like the seed and pairs lazily at the consult. The
cross-check (`FP-REPAIR`) seeds a shadow table and refuses on any
stale/missing/extra row; producer drift counts but is benign (the
consult lazily upgrades an Unsafe row with the kernel producer).

| | repairs ok | refused by the cross-check | identity failures |
|---|---|---|---|
| doc0 | 15 / 16 | 1 (a kept row the new tree lacks -- a dead-row leak) | 0 |
| doc3 | 29 / 30 | 1 | 0 |

The refusing steps re-seed (the whole-tree path, always exact), so a
refusal costs only the old price on that step. The incumbent p50 with
the diag instruments ON (which include the shadow seed!): doc0 ~51 us,
doc3 ~152 us -- the repair itself is the small remainder on top of the
step's own parse.

## 9. The quiet bake with the repair (rs#894 merged, load ~9, three reps)

| all-step p50 per edit | fast path on (opt-in) | switch off | identity |
|---|---|---|---|
| doc0 (184 FP steps, 16 repaired incumbents) | **12.6 / 13.8 / 14.7 us** | 27.6 / 30.2 / 33.3 us | 0 |
| doc3 (170 FP steps, 30 repaired incumbents) | **88.1 / 89.3 / 90.1 us** | 133.2 / 134.0 / 135.3 us | 0 |

The switch now WINS on both traces: ~2.2x on doc0 (the criterion's
document; the FP step's own p50 11.3-14.1 us at load 9, 10.0-13.2 at
load 4.5 in section 6 -- the 14.3 us criterion) and ~1.5x on doc3
(the repaired incumbent steps brought the total under the control's).
The p95: doc0 on 30-36 us vs off 92 us; doc3 on 266-297 us vs off
301 us -- parity or better at the tail. Twelve runs, identity 0.

Reproduce: `cd benchmarks/sota && PARG_TOKEN_FASTPATH=1
runners/parsanol/target/release/run_parsanol incremental
json-artifact.json corpora/traces/doc0-trace.json corpora/json/doc0.json`
(no diagnostics) -- the SUMMARY line carries `incr_p50`.
