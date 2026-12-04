# The in-place spine patch (2026-12-04): one slot write instead of copying every spine list

rs#832. The splice's `splice_into_level` rebuilt every list on the
right spine per edit (`get_array` into a Vec, a second Vec,
`store_tagged_array` back, a new hash / sequence array per container).
The previous tree's spine is exclusively owned after an edit inside it
— every memo entry whose node is a spine container spans the edit and
is killed by the frame; containers are never deduplicated; the session
keeps `last_root` and the cache's entries only — so the ONE item slot
is overwritten in place (`AstArena::set_array_slot`, with exact O(1)
leaf-index maintenance through a slot->position map) and every
container above keeps its handle. The upper levels' writes are no-ops:
the whole patch is one effective write. A list that must grow still
rebuilds.

## Exactness

- The identity protocol on doc0/doc1/doc2/doc3 (200 edits each):
  identity_failures 0 on all four; reused counts identical to main's
  (1,719,253 / 5,237,573 / 285,483 / 13,782,420); spliced 200/200
  (doc2 197, as on main).
- lib 641/641 (the three frame differentials included);
  `incremental_retained` 10/10 (the 40-edit deterministic sessions,
  tree deep-equal against a cold reparse); the arena spec
  `set_array_slot_keeps_the_leaf_index_exact` (leaf->leaf, leaf->
  container, container->leaf, a shift through each).

## The measurement: CPU time per step (the runner's new `cpu_p50`)

The host read load 63-224 all day (other sessions' builds); the runner
now reports the process's CPU time per step beside wall time — a
contended host inflates the wall, not the work. Six interleaved legs
per arm, load 108-224:

| trace | base cpu p50, us | in-place cpu p50, us | verdict |
|---|---|---|---|
| doc0 | 48.0 55.0 53.0 55.0 54.0 44.0 (median 53.5) | 46.0 46.0 51.0 51.0 48.0 45.0 (median 47.0) | **-12%, ahead 6/6** |
| doc3 | 239 237 239 244 229 230 (median 238) | 253 244 255 241 233 232 (median 242.5) | +2%, behind 5/6, ranges overlapping |

**The step timeline (`PARG_SPLICE_PHASES=1`, medians over 400 steps per
arm, load ~70) explains both readings:**

| phase | doc0 base -> in-place | doc3 base -> in-place |
|---|---|---|
| total | 41.5 -> 34.0 us (**-18%**) | 224.5 -> 236.0 (+5%) |
| patch + assembly | **9 -> 5** | 4 -> 5 |
| probe (of which bridge) | 20 -> 16 (bridge 0) | 158 -> 161 (**bridge 138 -> 142**) |
| invalidate / shift | 9 / 5 -> 8 / 4 | 55 / 45 -> 56 / 47 |
| frame compaction (every 32nd) | 333 -> 331 | 2156 -> 2072 |

doc0: the list copies leave the patch phase (-4 us) and the step drops
7.5 us. doc3: the step is **62% bridge** (the suffix reparse through
memo hits, 138 of 224 us) and its patch was only 4 us to begin with —
the remaining cost there is the edited run's items clone, not list
copies — so there is nothing here for the lever to win; the +2% is
scatter of +-2-4 us across phases at load 70, partly offset by a
cheaper compaction. **The lever is a win on long-list (flat) documents
and neutral on deep ones.** The quiet-window A/B (load < 5, watcher
armed) records the wall-time row for the bake when the host allows;
the merge rests on the CPU-time rows and the phase decomposition.

A side effect: the arena grows by nothing per keystroke on the spine
(the copying path allocated three lists and their containers per
level), so the arena compaction runs less often.

## What this says about the next lever

doc3's step is the BRIDGE: 138 of 224 us (62%), 0 on doc0's median
step. The L1 item ("the value-level splice — token-width surgery, the
deep probe 31 -> ~5 us") is the lever that touches it; the patch lever
is spent (5 us of assembly on doc0, 4 of run-items clone on doc3).
