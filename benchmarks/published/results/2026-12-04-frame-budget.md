# The frame's compaction budget, placed from both sides (2026-12-04, load 4.7-8.1)

The lazy edit frame re-keys (compacts) every FRAME_EDITS edits; the
budget trades the compaction's ~125-140 us (amortized ~4 us per edit
at 32) against the per-step cost of a longer frame (more kills in the
predicate's suffix, more splits in the two piecewise tables). rs#824
(hull-then-scan, main) is the 32 arm; the variants change the one
constant. Six interleaved legs per arm, 200 edits each, identity 0 and
200/200 spliced in every run.

| budget | doc0 p50, us (legs) | doc0 median | doc3 median | verdict |
|---|---|---|---|---|
| 32 (main) | 28.0 29.7 31.1 27.0 27.2 26.4 (vs 64); 29.6 32.0 31.3 28.3 28.8 29.3 (vs 16) | 27.6 / 29.4 | 167.7 / 189.1 | the optimum |
| 64 | 31.4 32.6 28.2 29.1 31.8 33.6 | 31.2 (+13%) | 178.8 | a LOSS: main ahead 6/6 (doc0), 5/6 (doc3) |
| 16 | 28.2 29.1 30.8 27.5 33.1 29.4 | 29.2 (a wash) | 183.1 | a wash within the noise (16 ahead 4/6 on both traces by ~1 / ~6 us) |

**32 stands.** Doubling the budget loses more per step than the
compaction it defers; halving it buys nothing measurable. The lever is
closed; the step budget after rs#824 (doc0, load ~5): begin_edit (the
clamp/shift loop + the two relayouts) + arena shift 4 + probe 7-8 +
patch 5 + compaction ~4 amortized -- the arena shift and the patch are
the next measured re-tries. Criterion 1's band (14.3 us) is not met:
the quiet doc0 reading at this window is 26.4-33.1 us (medians 27.6-29.4).
