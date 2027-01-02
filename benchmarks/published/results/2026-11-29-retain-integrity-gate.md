# The retention integrity gate (2026-11-29): the retain pass made total

The retention-band pass's per-entry slot work probes chains that
terminate at the first empty — sound ONLY on a table where every entry
is reachable from its home before an empty. An upstream anomaly (the
repair cascade's missed-terminal class, diagnosed to a single stranded
entry in the 2026-11-29 session) panicked the probe mid-pass — a crash
class in the incremental session.

## The fix

`retain_adopt_marked` verifies the whole table's reachability
(`table_reachable`, O(entries x cluster) — a few microseconds) before
its walk and falls back to the proven full rebuild if anything is
stranded. The pass is now TOTAL: never crashes, never proceeds broken.
The repair cascade itself is cascade-complete as of the until-natural
fix, so the gate fires ~never; its cost is the walk.

## The measurement (3 interleaved base/fix pairs, host load 23-50)

| arm | doc0 incr p50 across rounds | fingerprint |
|---|---|---|
| base (committed) | 133-145 us | 1,294,500 |
| gated | 130-133 us | 1,294,500 |

Perf-neutral (the gate's walk sits inside the noise band); identity 0
failures; the memo fingerprints byte-identical. 626 lib tests green;
clippy -D warnings clean (lib + tests).

## Why this matters beyond the crash

The gate is the PREREQUISITE for any future relocation-shaped slot
work: three relocation attempts failed identically at the retain's
index-probe (an entry with no slot on its chain); with the gate, a
probe-miss degrades to the rebuild instead of a panic, and the pass is
trustworthy on any incoming layout. The relocation tranche itself
remains falsified-parked (2-2.7x regressions); the honest incremental
floor is doc0 ~105-130 us loaded vs tree-sitter's 14.3 us — the next
levers are the pos-bucketed fate walk and the bridge/parse diet.
