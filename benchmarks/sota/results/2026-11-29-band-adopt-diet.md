# The band-adopt slot-pass diet (2026-11-29): the retention's O(capacity) loops are gone

The retention-band invariant (rs#732) bounded WHICH entries the
post-parse retention examines (the parse tail only) — but the slot
work after the compaction still walked the WHOLE table twice: a
capacity-wide remap loop (slots pointing into the tail get the new
index) and a capacity-wide hole scan (every -1 gets its cluster
repaired). At the 128 KiB-slot memo window that is 2x131,072 slot
touches per keystroke, ~94-194 us measured — LARGER than the tail
scan it served (p50 32 drops, ~2,000 fresh entries), and it fired on
almost every keystroke (drops are the norm, so the no-drop early-out
rarely helped).

## The change

`retain_adopt_marked` (all three session tiers — snapshot, retained,
and the mask oracle's cross-parse retention) now does its slot work
per entry, on the intact chains:

- each KEPT entry probes from its key's home to its slot and is
  repointed at its compacted index (the probe runs in the walk, while
  `entries[read]` still holds the original bytes);
- each DROPPED entry's slot is recorded during the walk, punched to
  -1 after the loop, and its cluster repaired in ascending slot
  order (the same cascade discipline as the capacity-wide scan).

Cost: O(fresh inserts x cluster + drops x cluster) — no capacity
term. Nothing else changes: the keep predicate, the adoption, the
recycle, and the lookup path are untouched.

## The gates

- the identity protocol (every incremental tree deep-equals the fresh
  parse): 0 failures on the full doc0 200-edit trace;
- the memo fingerprint is BYTE-IDENTICAL: reused 1,294,500 — the
  same number every retained-tier receipt records; the cache
  semantics did not move, only the maintenance cost;
- splice 200/200; the retained suite 8/8 including the new
  `test_retain_with_drops_keeps_slots_exact` pin (a sealed prefix
  survives a dropping tail pass with no dangling slot and every kept
  key resolving);
- fresh parses never touch the retention — the throughput receipt is
  structurally unaffected.

## The A/B

5 interleaved base/fix pairs per trace, same host minutes (the host
carried load 66-81 through every pair — the interleaving makes both
arms share it):

| trace | arm | incr p50 across 5 rounds | median |
|---|---|---|---|
| doc0 (13KB, 200 edits) | base (main) | 214-262 us | 218 us |
| doc0 | fix | **117-152 us** | **142 us (-35%)** |
| doc3 (152KB, 200 edits) | base | 1.95-2.38 ms | 2.17 ms |
| doc3 | fix | **1.14-1.30 ms** | **1.28 ms (-41%)** |

Every fix leg beats every base leg on both traces. Identity 0
failures everywhere; the memo fingerprints are byte-identical
(doc0 reused 1,294,500; doc3 reused 11,051,417 — the same numbers
every retained-tier receipt records). doc0's p95 collapsed
~23 ms -> 1.1 ms (the tail was capacity-wide slot work).

## The two latent bugs the probe exposed (fixed in the same change)

The per-entry slot probe walks the LOOKUP chain — and the lookup
derivation (atom XOR the consume_all bit) was not what every other
path used:

1. **The rebuild paths hashed the RAW atom** (`rebuild_slots`,
   `shrink_to_entries`, `retain`, `resize`): after any rebuild, a
   consume_all entry sat in a chain no ca lookup ever probed — the
   plain-key entry with the same (pos, atom) fails the comparison,
   so the ca lookup just missed forever. All four now use one
   `entry_home` derivation.
2. **`insert` hashed the raw atom too** — the deeper half: a
   consume_all entry was inserted into the WRONG chain at birth, so
   the ca memo lane silently NEVER hit (every ca lookup missed and
   re-parsed). Insert now uses `entry_home`; the lane works.
   `remove_entry_key`'s moved-entry probe was key-based, which with
   duplicate (pos, atom, ca) keys repoints the WRONG slot — now
   index-based. The suite was blind to all of this (a miss only
   costs re-parse work); the memo fingerprints above prove the
   behavior deltas are nil on the corpora.

## The conditions line

Host loaded throughout (22-81, 101 users); the A/B is interleaved so
both arms share the load. The quiet-machine absolutes ride the
pending quiet-host bake (the same gate as the reclamation and
memo-warm receipts). The next maintenance lever is named by what
remains: the pre-parse `shift_and_prune` still rebuilds the whole
slot table per keystroke because keys move (the biased-frame design
kills the rebuild), and its fate walk is O(pool).
