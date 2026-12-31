# The integrity gate's total form: bounded probes replace the
# whole-table pre-pass (2026-12-01)

## The finding

The round-22 phase decomposition put the retain-band phase at
~30-105 us/step. Reading the pass: the adopt walk itself is already
O(fresh inserts) (the tail-window invariant from the band diet) —
the bulk was the **unconditional `table_reachable()` integrity
pre-pass** at the walk's entry: O(entries x cluster) on EVERY
keystroke, 15-40 us at doc0's window, proportionally heavier at
doc3. The gate protected the index probes from the stranded-chain
crash class (a hole cuts a chain before its entry; the probe walked
into the hole and hit its unreachable — the rs#763 receipt's
"never crashes" contract).

## The change

The gate moves INTO the probes: `slot_of_index` gains a bounded
form (`slot_of_index_bounded`) returning Option — None on the
stranded class or a pathological walk — and every mutation-path
caller uses `slot_of_index_repaired`, which falls back to the
proven full rebuild and retries (post-rebuild the invariant holds
by construction). Same totality (never crashes, never proceeds
broken), zero per-step pre-pass. `table_reachable` is deleted —
the pre-pass form is superseded, not weakened.

This is strict work deletion, not a trade: no new work anywhere
(the bounded walk adds one comparison per chain step), so the
cascade-quiet flip mechanism does not apply.

## The interleaved A/B (host noisy, load swings; min-of-3 doc0, min-of-2 doc3)

| trace | leg | FIXED (1.5.35) | BOUNDED | delta |
|---|---|---|---|---|
| doc0 | 1 (identical fresh p50 1.57 ms) | 132.8 us | **100.6 us** | **-24%** |
| doc0 | 2 | 132.2 us | 126.4 us | -4.4% (load disadvantage) |
| doc0 | 3 | 152.1 us | 132.5 us | -12.9% (load disadvantage) |
| doc3 | 1 (BUCKETED fresh +35% hotter) | 1.674 ms | **0.980 ms** | **-41%** |
| doc3 | 2 | 1.604 ms | **0.981 ms** | **-39%** |

doc0 p50 wins all 3 legs; the cleanest pair (identical fresh-parse
p50) shows -24%. doc3's BOUNDED p50 is strikingly stable (0.980 /
0.981 ms) while FIXED swings 1.60-1.67 — leg 1's BOUNDED ran at a
~35% load disadvantage and still won by 41%.

Identity: identity_failures 0 on both traces; memo fingerprints
byte-identical to the 1.5.35 state (doc0 1,741,736, doc3
14,015,662). Full lib suite green; clippy clean.

## Regression spec

`stranded_chain_repairs_via_bounded_probe_instead_of_panicking`
(in-module): a deliberately stranded table (a punched hole cuts a
colliding chain before its member) must not panic the probe — the
bounded probe sees the strand, the repaired probe rebuilds, and
plain lookups hit for every entry afterwards. On the pre-change
code the equivalent call hit `unreachable!` (the crash class).

## Quiet bake — DONE (2026-12-01, load 3.7-4.0 window)

The runner rebuilt at the released state (main 1d5b570). Same
identity-checked protocol:

| trace | parsanol incr p50 | ts incr p50 (same window) | 1.5.35 quiet | delta |
|---|---|---|---|---|
| doc0 | **87.0 us** (min-of-3) | 12.0 us | 116.1 us | **-25%** |
| doc3 | **892.7 us** (min-of-2) | 83.3 us | 1.49 ms | **-40%** |

doc0: p95 111-113 us, max 168-200 us. Identity 0, spliced 200/200,
fingerprints byte-identical (1,741,736 / 14,015,662). The ts
comparator re-confirms its band (12.0 / 83.3 us same-window).

The session's two tranches compound on doc0 quiet p50: 128.0 (1.5.34)
-> 116.1 (1.5.35, the splice-probe warmth) -> **87.0 us** (1.5.36,
the bounded probes) = **-32%**; doc3: 1.58 ms -> 892.7 us = **-44%**.
The loaded A/B verdicts (-24% / -39-41%) hold at quiet — strict work
deletion behaves as predicted, no flip.
