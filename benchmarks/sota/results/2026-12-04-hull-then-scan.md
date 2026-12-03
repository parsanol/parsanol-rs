# The hull-then-scan kill predicate (2026-12-04): the O(edits^2) union index goes

rs#824. Every registered edit rebuilt the kill index — n+1 suffix
regions, each a copy of the merged interval union grown one kill at a
time (`rebuild_stabs`, the ~2.7 us the step budget attributed to
`begin_edit`'s union index) — so the probe's predicate could be two
interval stabs. The frame is bounded at 32 kills: the predicate is now
a bounding box per view (one compare rejects most lookups) and, when
the box is met, a scan of the suffix's kills under the per-kill rule
`killed_scan` already used for the non-monotone case. Building the
boxes is O(edits); `merge_in`, `meets` and `contains_point` go with
the index (+53/-92).

## The quiet-window A/B (load 4.3 -> 6.9 across the batch; eight interleaved legs per arm)

| trace | base (main) p50, ns | hull p50, ns | identity | reused / spliced |
|---|---|---|---|---|
| doc0 | 30667 37542 30209 30875 33250 29750 33583 28584 (median 30.8 us) | 30334 33958 29875 29500 29875 29958 29000 32958 (median 29.9 us) | 0 / 0 (16 runs) | 1,719,253 / 200 — identical both arms |
| doc3 | 186792 190417 190667 188584 188708 185208 181000 198292 (median 188.6 us) | 199875 181875 185542 192250 182958 190500 193291 192250 (median 190.4 us) | 0 / 0 | 13,782,420 / 200 — identical both arms |

Per leg (base − hull): doc0 +333 +3584 +334 +1375 +3375 −208 +4583
−4374 ns — hull ahead in 6 of 8, about −1 us at the medians; doc3
−13083 +8542 +5125 −3666 +5750 −5292 −12291 +6042 — a wash. The
directional smoke the evening before (load ~10, four legs): doc0 hull
ahead in 4 of 4 (medians 35.0 -> 32.2 us), doc3 a wash.

**Merged as a simplification with a small, consistent doc0 win**: ten
of twelve interleaved legs across the two runs favor it, the magnitude
(~1-3 us) sits at the window's noise band, and the index it deletes
was over-engineering for a 32-bounded frame. The quiet doc0 reading
moves 31.6 -> ~30 us; criterion 1's 14.3 us band is not met.

## Receipts

- `cache::frame`: 9/9 — the three differentials (the eager shift
  prune, the no-shift prune, the compaction parity) over the same random
  edit sequences, every lookup compared; the six unit specs.
- The runner: identity 0 in 32 A/B runs and 16 smoke runs; reused and
  spliced byte-identical between the arms.

## The step budget after (doc0, load ~5)

begin_edit (the clamp/shift loop, the two piecewise relayouts; the
union index gone) + arena shift 4 + probe 7-8 + patch 5 + the frame
compaction ~4 amortized. Next, in order: the compaction budget A/B
(FRAME_EDITS 32 -> 64/128: ~-2 us amortized, the kill predicate's
cost grows with the frame), the arena shift (4 us), the patch (5 us).
