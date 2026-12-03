# The lazy edit frame — the memo keeps its keys across edits (2026-12-03)

rs#812 (#798 slice 11). The position-keyed memo's per-keystroke floor,
measured twice on #797 (the classify pass and the re-slot of every
entry above the edit: 37 us of doc0's step), is removed: the table's
keys stay in the coordinates of the frame's first document, an edit
registers its span and its kills, lookups translate, and the eager
re-key runs every 32 edits. The instrument's gates are read once, and
the nesting walk borrows the tree and shares its paths (rs#811).

## The step, before and after (doc0, interleaved, load 4.2-5.9)

| phase (p50) | 1.5.38 eager | rs#811 | rs#812 frame |
|---|---|---|---|
| prune (`shift_and_prune` / `begin_edit`) | 34-37 | 34-37 | **2-5** |
| arena shift | 12 | 4-5 | 4-5 |
| probe (walk / cand / bridge / tails) | 14 (walk 4.0) | 7 (walk 1.1) | 7-8 |
| patch + assembly | 4-6 | 5 | 5 |
| frame compaction (amortized, every 32nd edit) | — | — | ~4 |
| **total** | 57-66 | 57-59 | **27-31** |

## The quiet-host bake (rs#812's build, load 3.9-4.0, 2026-12-03 05:27)

| trace | parsanol p50 (3 legs doc0 / 2 legs doc3) | tree-sitter p50 | ratio | identity |
|---|---|---|---|---|
| doc0 (13 KB) | **26.1** / 30.3 / 34.8 us | 11.9 us | 2.2x | 0 / 0 / 0 |
| doc3 (152 KB) | **160** / 164 us | 81.3 us | 2.0x | 0 / 0 |

The eager arm in the same quiet window (load 4.5): doc0 60.5-60.7 us,
doc3 769-770 us — the frame's quiet ratio **2.3x / 4.8x**. The round's
opening quiet bake (the 1.5.38 eager build, load 4.35, 03:09) read
doc0 66.7 us / doc3 790 us against tree-sitter's 12.3 / 87: the gap
5.4x / 9.1x -> **2.2x / 2.0x**. Criterion 1's band (tree-sitter's
14.3 us doc0 p50) is not reached: 26.1 us at the quiet host.

## The A/B (same build, `PARG_NO_LAZY_FRAME` the eager arm, three interleaved legs each)

| trace | eager p50 | frame p50 | ratio | identity |
|---|---|---|---|---|
| doc0 (13 KB, 200 edits) | 57125 / 59250 / 59125 | 27875 / 27416 / 30708 | **2.1x** | 0 / 0 / 0 |
| doc1 | ~300 us | 174667 | 1.7x | 0 |
| doc2 | ~22 us | 24-27 us (reused 244k -> 267-285k) | — | 0 |
| doc3 (152 KB, 200 edits) | 776542 / 768375 / 755666 | 192250 / 170291 / 186166 | **4.2x** | 0 / 0 / 0 |

tree-sitter on the same host, same minutes: doc0 11.9-12.3 us, doc3
78.6-87 us. The gap: doc0 4.9x -> **2.3x**, doc3 9.8x -> **2.3x**.

Spliced 200/200 on doc0, doc1, doc3; 197/200 on doc2 (unchanged).
Reused counts identical or higher (doc2 244078 -> 267436-285483: the
suffix entries the eager prune dropped on a no-shift edit now serve).

## The structure, in one paragraph

`DenseCache` carries an `Option<EditFrame>`. The frame maps current
coordinates to frame coordinates as a piecewise-constant offset (256-
position buckets, flat split arrays): the plain areas carry one running
offset, each edit's replaced span maps linearly over its old interval,
an insertion wider than what it replaced gets an overflow arena past the
PRE-edit document's end (a guard position after each arena), and the
suffix resumes at the old end. Kills are two views of the eager rule —
the entry's CURRENT span meeting the replaced bytes (exact for live
entries, whose frame span is compressed around an arena), or its frame
START lying inside the old interval (a deletion's dead byte has no
current position) — indexed per suffix of the edit order as merged
interval unions (an entry is subject only to kills it is older than;
`before` is monotone, else the scan form). The full parse never enters
frame mode (one predicted branch). Compaction re-keys with a dense
per-position delta table and advances the kill suffix incrementally.

## What the differential caught (each now a spec)

1. The piecewise table's bucket base did not carry the previous value
   across buckets, nor the running value out of a bucket's splits.
2. A deletion's dead byte: an empty new span kills nothing on the
   current view — the frame-start view exists for it.
3. Entries whose span holds an inserted byte: their frame interval is
   compressed, so a later kill at a plain frame position "contained"
   them — the frame view is a START test only.
4. Dead entries shadowed live duplicates of their key on the probe
   chain: the chain now continues past a dead entry.
5. The arenas started past the POST-edit length: after a deletion the
   first arena landed inside the plain space.
6. An edit made at an inserted byte's own position computed its frame
   start as that byte's arena: refused, the table re-keys.
7. Persistent kills kept their original current interval through later
   edits: a zero-width kill at 438 outlived the deletion of 436-439.
8. A deletion right before an inserted byte: both records started at
   the same current position and the deletion's suffix won it — two
   bytes, one key. Empty regions lay out first.
9. The tail seal after a mid-parse compaction: the seal followed the
   new length, not the dead dropped beneath it — fresh entries escaped
   the retention unmarked and their nodes were compacted away (doc3's
   dangling pool index).

## Receipts

- `cache::frame_differential`: 12 x 80 steps (shift prune), 6 x 60
  (no-shift prune), compaction parity — every lookup agrees.
- `cache::frame`: 6 unit specs over hand-derived coordinates.
- The runner: doc0-3 identity 0; the lib suite 640/640.
