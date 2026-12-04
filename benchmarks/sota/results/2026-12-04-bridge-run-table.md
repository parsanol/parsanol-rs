# The bridge step keeps the nested runs (2026-12-04)

## The regime the 12-04 "62% bridge" receipt actually measured

doc3's step timeline is bimodal on the `bridge` field: steps 0-66 run
the nesting walk and the token/deep splice (bridge 0 us, the token
re-lex ~5 us, the deep probe 0.3-1 us); from step 67 on, EVERY step
bridges. `PARG_SPLICE_DIAG=1 PARG_SPLICE_PHASES=2` on the 1.5.41 engine:

- step 64-66: `walk 9-12us ... cand 9-10 deep 0 token 5-6 bridge 0`
- step 67: the walk finds no candidate, `bridge 179195us`, hits none
  (the memo is cold after the frame's compaction), then
- step 68+: `runs n 0` -- the run table is empty and stays empty.

The mechanism: `if deep.is_none() { self.spine_runs.clear(); }` after a
level-0 bridge. A bridge splice re-derives ONE item of the outer list
through the memo: the lists on the edit's path inside it MISS and are
re-recorded by that very parse; the untouched subtrees HIT and are
byte-identical. Nothing re-records the table until a full parse, so
after one bridge step the nesting walk has no candidate, and every
later keystroke bridges in turn -- 133 of 200 steps on doc3.

The p50 of a bimodal field is not a decomposition: the bridge p50
(138-159 us) landed on the bridge half while the mean (over both halves)
said 407 of 745 us. Read phase sequences, not phase p50s.

## The repair

The bridge's step adopts its own step's records -- the per-edit parser's
`spine_records`/`leaf_records` start empty, so they are exactly this
step's derivations (the deep probe's and the bridge's): the leaf frames
are made item-relative, the old runs whose start a re-recorded list
claims are dropped (a list's start is its first iteration's start,
unchanged by the edit; the runs above the edit are already shifted by
the splice's own loop), the memo-hit subtrees' runs stand, and the two
tables stay paired by index. The outer list's own items are refreshed
from the splice's `bounds` (the straddler's new end is the one the
shift alone cannot give). A bridge that re-recorded nothing touched no
list: the table stands.

## Spec

`deep_splice_tests::a_bridge_step_keeps_the_nested_runs_for_the_next_walk`:
a forced walk-less bridge step (`nesting_walk = 0`, a same-length edit
that keeps the shift identity) must leave the table paired at its
count, and the next step's walk must reach the deepest item. On the
1.5.41 engine the walk runs 0 levels there and the step bridges.

## Measurement

Five interleaved legs per arm (base = the 1.5.41 tree; fix = this
branch), process CPU time per splice step (the load-robust comparator --
the host read load 70-140 through the run, so wall time is not):

| doc | arm | incr p50 | cpu p50 | cpu p95 | identity failures |
|---|---|---|---|---|---|
| doc0 (13 KiB) | base | 51.3 us | 51.0 us | 171 us | 0 (5/5 runs) |
| doc0 | fix | 50.8 us | 50.0 us | 172 us | 0 (5/5) |
| doc3 (152 KiB) | base | 255.4 us | 251.0 us | 544 us | 0 (5/5) |
| doc3 | fix | **154.4 us** | **149.0 us (-41%)** | **340 us (-37%)** | 0 (5/5) |

doc1 (281 KiB) and doc2 (1.5 KiB): a wash (doc1 cpu p50 194-199 us
both arms, 2 legs each; doc2 30-33 us). doc0's median step never
bridged, and the fix leaves it a wash -- its bridge tail (p95 171 us)
is the same in both arms. The win is where the regime was.

The phase shape after the fix (PARG_SPLICE_PHASES=1, p50): doc3 total
137 us (invalidate 61: the arena shift 49; probe 48: pre 10, walk 9,
candidate 8, runs 9, token 4.5; patch+assembly 9), bridge 0 on the
median. doc1 total 202 us (invalidate 98: shift 82; probe 78: pre 34,
walk 10, cand 9, runs 11). The `pre` term is `set_input(input.to_owned())`
-- one input copy per step: 3 us on doc0, 10 on doc3, 34 on doc1.


Identity: every run's `identity_ok` count equals its step count (the
runner compares each spliced tree against a fresh parse of the same
text), and `identity_failures 0` in every SUMMARY.
