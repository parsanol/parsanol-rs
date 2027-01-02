# The cascade-complete hole repair (2026-11-29): the retain pass's stranded-entry class fixed

The retention-band pass's hole repair had a latent completeness gap: each
repair stopped at the first `-1`, which could be ANOTHER hole of the same
pass; the terminal-tracking workset re-repaired it, but an intermediate
repair could pull a run neighbor away from the position a later repair
expected, stranding an entry BEYOND a hole on its own chain. The
edit-sequence identity harness caught it as a probe-chain panic; the
committed state had been surviving it silently — the next shift's
unconditional rebuild repaired the damage before any parse saw it, at the
price of broken chains reaching some parses as silent memo misses (correct
trees, lost hits).

## The fix

`repair_hole_until_natural`: repair the run until the terminal hole parks
at a NATURAL empty — a `-1` that is not itself a hole this pass punched
(the punched set rides the call). Holes of the same run merge; the run is
compacted to its natural end exactly once. Provably complete: every entry
in the run either cannot move (its home follows the hole) or was pulled
into the hole.

## The measurement (3 interleaved base/fix pairs per trace, host load 23-50)

| trace | base incr p50 (median) | fix incr p50 (median) | the gain |
|---|---|---|---|
| doc0 (13KB, 200 edits) | 139 µs | **105 µs (−25%)** | every fix leg beats every base leg |
| doc3 (152KB, 200 edits) | 1.62 ms | **1.05 ms (−35%)** | same |

The win is the silent-memo-miss repair: the stranded entries' lookups had
been missing and re-parsing. The memo fingerprints are byte-identical
(doc0 reused 1,294,500; doc3 11,051,417 — the retention counters, which do
not observe parse-time hits; the hits moved from miss to hit invisibly to
them, visibly to the clock). Identity 0 failures; splice 200/200.

## The gates

- the edit-sequence identity test (which first caught the strand) green;
- the new `test_multi_hole_repair_never_strands_an_entry` pins the
  whole-table reachability after a multi-hole run;
- 626 lib tests green; release battery green; clippy -D warnings clean
  (lib + tests).

## The conditions line

Host loaded throughout (23-50, 101 users); the A/B is interleaved so both
arms share the load. The quiet-machine absolutes ride the pending
quiet-host bake. The incremental comparator vs tree-sitter (14.3 µs doc0)
remains the next program's target; this tranche's win is the correctness
repair paying its own way in clock time.
