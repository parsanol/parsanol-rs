# The quiet-host bake at the frame build (2026-12-03, ~23:40 local): the load < 5 window

The host's 1-minute load fell to 4.6-5.1 (the 5-minute average 5.7-6.1,
the 15-minute 7.2-7.7 — the deeper history still loaded; the 1-minute
gate is the bake condition's letter, as in 2026-11-30-quiet-host-bake.md)
for about eight minutes, after a day at 118-583. The staged batch ran
inside it; the 1-minute line is recorded at each section.

## Criterion 1's next lever, measured: rs#820 is a WASH

The frame's per-edit buffer reuse (`PieceShift::relayout` over its own
storage; frame-owned scratch for the record copies, the point lists and
the stab vectors; ~16 allocations per edit -> 0 once warm; exact under
`cache::frame_differential`). Interleaved, eight legs per arm, doc0 and
doc3, 200 edits each, load 4.6-5.7:

| trace | base (main) p50, ns | reuse p50, ns | identity | reused / spliced |
|---|---|---|---|---|
| doc0 | 31416 34000 30750 30958 31917 30625 34459 31833 (median 31.6 us) | 30917 26791 32458 30000 34750 35917 35875 34209 (median 33.3 us) | 0 / 0 (16 runs) | 1,719,253 / 200 — identical both arms |
| doc3 | 176833 170583 183791 182209 193250 190542 202583 206167 (median 187 us) | 189625 183834 182667 186500 190250 206875 199125 202833 (median 190 us) | 0 / 0 | 13,782,420 / 200 — identical both arms |

A wash within the window's noise (doc0 -1.7 us, doc3 +3 us; the arms'
ranges overlap on both traces): the per-edit allocations were free —
the allocator's fast path — and the per-edit cost the step budget
attributes to `begin_edit` lives in the O(n^2) `rebuild_stabs`, not in
the tables. rs#820 closes unmerged (TODO.perf/9 records it); the next
cut is the hull-then-scan kill predicate.

## The incremental comparator (criterion 4), load 4.6-5.7

| trace | parsanol incr p50 | tree-sitter incr p50 | identity | splice |
|---|---|---|---|---|
| doc0 (13 KB, 200 edits) | **31.6 us** (the 05:27 window, load 3.9: 26.1) | 12.1 / 12.3 / 12.8 us | 0 failures | 200/200 |
| doc3 (152 KB, 200 edits) | **187 us** (05:27: 160) | 84.6 / 84.8 / 84.6 us | 0 failures | 200/200 |

parsanol's fresh-parse p50 on the same host: doc0 1.53-1.59 ms, doc3
18.8-19.8 ms (tree-sitter 0.42 ms / 4.8 ms). The gap to tree-sitter at
this window: 2.5x (doc0), 2.2x (doc3); at the deeper 05:27 window 2.2x
/ 2.0x (2026-12-03-lazy-frame.md). **Criterion 1's band (14.3 us) is
not met**: the step budget stands as TODO.perf/9 records it.

## The throughput absolute (criterion 4), min-of-5, 447,801 bytes, load 4.9-5.1

| engine | ns (min-of-5 total) | us/B |
|---|---|---|
| **parsanol VM (the artifact lane)** | 7,454,125 | **0.017** |
| parsanol interpreter | 55,022,708 | 0.123 |
| Lark LALR (python) | 152,264,709 | 0.340 |
| tree-sitter (rust) | 13,671,875 | 0.031 |
| ANTLR 4.13 (python3) | 818,315,208 | 1.827 |

The artifact lane reads **0.545x tree-sitter's cost per byte (1.83x
faster)** — the 11-30 window read 0.555x, the plan's letter says
<= 0.5x ("roughly half"): the level held, the letter is 9% short. The
DFA lane's standing (the DFA table backend at 1.05x of tree-sitter,
0.0372 us/B) is superseded with margin by the string-scan shape. The
interpreter lane reads 3.97x tree-sitter's cost.

## P3(a)'s wide flavor bake (criterion 4), load 4.8

`bake_flavor <pg-mode-five>/artifacts/{bsi,nist}.json identifier
<pg-mode-five>/corpora/{bsi,nist}/corpus.json 200` — the artifacts and
corpora unchanged since 2026-11-01 (bd1e8af), the harness unchanged
since 2026-11-27:

| flavor | cases | bytes | identity checksum | refused | best | ns/B |
|---|---|---|---|---|---|---|
| bsi | 5 | 66 | `85a8617178316d1a` | 0 | 416.4 us | 6309 |
| nist | 28 | 485 | `5bc7ffc530fbfbaf` | 0 | 3,335.5 us | 6877 |

The 11-30 row (load 3.6-4.0) read bsi 117.9 us / 1787 ns/B, identity
`8a78561b692f1071`; nist 675.3 us / 1392 ns/B, identity
`4b0472e606a2a216` — the same inputs, a different shape hash and
3.5-5x the time. `bake_flavor` calls `artifact.parse_shape` per case:
at identifier scale it measures the per-parse FIXED cost — and that
row comes from no tagged build (below).
**No regression from the frame round: 1.5.37 == 1.5.39 on these
flavors.** The same harness built at `parsanol-v1.5.37` (e86cae9) and
interleaved against main's build, three legs each, load 7.7-11.5:
bsi identity `85a8617178316d1a` both arms, 467-486 us vs 468-479 us;
nist identity `5bc7ffc530fbfbaf` both arms, 3.34-3.46 ms vs 3.34-3.51
ms — the same shapes and the same cost.

**Resolved (TODO.perf/13): no regression — the 11-30 row is not
reproducible from any tagged engine.** The first reading of this
section (a fixed cost that tripled between the 1.5.35 and 1.5.36
trains) was wrong; the bisection killed it. The same harness built at
every tag from 1.5.20 (2026-11-25) through 1.5.39 reads the identical
identity hash and the same cost (bsi 436-480 us for its 5 cases:
1.5.20 442.9, 1.5.25 451.0, 1.5.30 436.3, 1.5.33 463.0, 1.5.34 469.7,
1.5.35 480.4, 1.5.37 467-486, 1.5.39 468-479). The 11-30 row's build
was stale or otherwise not what its receipt describes. **The 11-30
P3(a) numbers are withdrawn as a comparator; this window's row stands.**
The observation that remains: `artifact.parse_shape` constructs a
parser per call — ~90 us per ~13-byte identifier, flat across two weeks
of trains, invisible on large inputs — the artifact API's per-call fixed
cost, a lever for a caller that needs it, not a defect.
