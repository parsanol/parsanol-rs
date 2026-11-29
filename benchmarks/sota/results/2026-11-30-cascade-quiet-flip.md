# The cascade repair's quiet-host FLIP (2026-11-30, load 2.9-4.3): a decision for the owner

The cascade-complete repair (rs#759, shipped in 1.5.33/1.5.34) A/B'd at
a QUIET host (load 2.9-4.3, the deepest of the session — 3 interleaved
pairs per trace, the identity-checked protocol):

| trace | pre-cascade (f22fb33) p50 | post-cascade (6d671bb) p50 | the flip |
|---|---|---|---|
| doc0 | **96.2-98.3 us** | 125.8-128.2 us | **+30% slower at quiet** |
| doc3 | **1.034-1.043 ms** | 1.619-1.633 ms | **+57% slower at quiet** |

Every base leg beats every cascade leg. The LOADED A/B (load 23-50,
the repair's receipt) showed the opposite: −25%/−35% FOR the cascade.
The two measurements are both honest — the mechanism:

- **At loaded hosts**, the pre-cascade code's stranded entries broke
  probe chains → silent memo misses → full re-parses of already-parsed
  regions — under CPU contention those re-parses are expensive, so the
  repair's extra bookkeeping won (the receipt's −25/−35%).
- **At quiet hosts**, re-parses are cheap (uncontended) while the
  cascade-complete repair's deeper walk is a fixed cost — the old
  cheap-terminal-tracking repair wins. The fingerprints are
  byte-identical in both arms (1,294,500 / 11,051,417): the trees and
  the retention counts never moved; only the lookup/hit pattern and
  the bookkeeping differ.

## The trade, stated for the decision

The cascade repair bought: **total crash-safety** (no stranded entries
can panic the retain probe) + **loaded-host speed** (−25/−35%). It
cost: **quiet-host incremental p50** (+30/+57% — the receipted
protocol's quiet absolutes: doc0 128 us vs 96 us, doc3 1.63 ms vs
1.04 ms). The quiet-host environment is the receipt-grade bake
environment (the plan's letter); the loaded environment is the
daytime reality.

The coupled constraint: the pre-cascade cheap repair's missed
cascade-terminal (the "1 bad" stranded entry) is what the integrity
gate (#763) fires on — the gate + the until-natural repair are a
package (the gate alone on the cheap repair fires every retain: the
2.7x falsification). The options are therefore structural, not
flag-level — owner's call:

1. **Keep the shipped state** (crash-safety + loaded speed; quiet
   hosts pay 30-57% on the incremental p50).
2. **Revert to the pre-cascade repair** (quiet speed; the rare
   anomaly tolerated by the next shift's rebuild; the probe-panic
   class returns — mitigable by making slot_of_index's miss a
   scan-fallback instead of a panic, a small total change).
3. **A hybrid**: the cheap repair + the scan-fallback probe (no
   gate walk) — preserves crash-safety at the probe, accepts the
   rare silent-miss windows between retains and shifts.

Not actioned unilaterally: 1.5.33/1.5.34 shipped the cascade repair;
the quiet flip's data postdates the release. This receipt is the
decision input.
