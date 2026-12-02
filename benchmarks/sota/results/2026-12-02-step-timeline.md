# The STEP-TIMELINE instrument + the step's honest accounting (2026-12-02)

## The instrument

`PARG_SPLICE_PHASES=1` now emits ONE `STEP-TIMELINE` line per step
(the per-phase prints that cost ~39 us/step under load consolidated
into accumulators + a single terminal write; the deep-probe
diagnostics moved to level 2). The instrument's own overhead is
within noise of the uninstrumented build (clean 141.8/134.9 vs
instrumented 138.0/138.0 us p50, interleaved).

## The honest step accounting (p50, loaded host ~190)

| slice | doc0 (13 KB) | doc3 (152 KB) |
|---|---|---|
| total | 129 us | 618 us |
| invalidate (= the prune/shift walk) | 64 (prune 45, guard/cutoff/compact ~0) | 440 (prune 335) |
| probe (nav + deep + bridge) | 56 (deep 35, bridge 0 p50/43 p90) | 135 (deep 62, bridge 0) |
| patch+assembly | 4 | 8 |
| retain (adopt+shrink) | 2 | 4 |
| unnamed (set_input, wire, result) | 1 | 1 |

The three L2 hypotheses, measured to the floor:
- the step-assembly slice (the input copy, arena setup, graft):
  **~5 us combined** — the input-copy premise (a 13-152 KB
  `to_owned` per step) is ~1 us. DEAD.
- the patch/assembly slice: **4-8 us** — the #785 falsification
  confirmed at the honest instrument. DEAD.
- the prune/shift walk: **45 us doc0 / 335 us doc3 — the largest
  slice at both scales** (54% of doc3's step). LIVE — and its
  content is the walk + the unconditional table rebuild.

## The tranche that died here: the deferred-compaction walk

Design: keep the entries vec index-stable (corpses marked DEAD in
place, their slots punched + repaired; a payback gate compacts), so
the table rebuild only runs when keys actually MOVED — end-of-doc
typing (the realistic editor workload) shifts nothing and would skip
the 48k-entry rebuild entirely.

Two forms were built and measured:
- v1 (per-shifted free+repair+insert, no rebuild): the interleaved
  A/B on the mixed traces was a WASH (doc0 -1.5%, doc3 within noise)
  — the per-shifted triple-op cost ate the rebuild skip on
  mid-document edits, where the shift set is the whole suffix.
- v2 (the eager copy walk + the rebuild gated on `shifted > 0` +
  the dead-punch pass): three interacting soundness holes surfaced
  under the identity gate (old corpses re-punched; the walk's
  corpse-compaction breaking index-aligned slot validity;
  remove_entry_key's swap-with-last moving corpses) — two fixed, one
  wrong-memo divergence open when the tranche was parked.

VERDICT: parked. The win the design can honestly claim is confined
to the end-of-document case (where `shifted == 0`), it carries the
corpse machinery's complexity, and the mixed-edit gating traces
measure no win. The falsified ledger grows: **for the mixed-edit
reality the full rebuild IS the efficient form** — the
memory-traffic law's fourth confirmation (the rs#464 remap, the
epoch stamps, the v1 per-shifted surgery, now v2).

The decompose-to-floor law's tally this round: of the four L2
hypotheses, three died at the instrument (the assembly slices) and
the fourth (the walk) resisted two sound implementations. The
instrument itself is the deliverable — it is how the next tranche
(L1, the value-level splice: the probe's deep 35-62 us) gets its
gates.
