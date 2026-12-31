# L3 gate: the persistent-tree tier's three questions, answered from the fast-path arc's evidence (2026-12-09)

#798 asks three design questions before the arc can start. The
token-width fast path's arc (receipt
`benchmarks/published/results/2026-12-08-token-width-fast-path.md`,
sections 1-12) hit the SAME structural wall three times from three
directions; the walls' shape IS the answer.

## The wall, hit three times

1. **The repair's phase-2 walk** (~800 us on doc3) probes every
   memo-hit container beside the fresh stretch with two O(depth)
   descents, because containers carry no span. Fix attempts: cheap
   diets landed (rs#900, 1155 -> 906 us); a session span-probe cache
   falsified (section 12 -- the cost is ITERATION, not probe depth);
   store-time span recording falsified on paper (below).
2. **Store-time spans** die on invalidation: the fast path's ONE
   pool write (`set_leaf_length`) and the deep surgery's
   `set_array_slot` stale every ancestor aggregate, and the arena
   has no parent pointers, so the invalidation cannot be walked.
   The slot-based form (first/last leaf slots, read fresh) avoids
   shift/length staleness but not replacement staleness, and its
   read-time validation cannot detect a replaced subtree.
3. **The falsified candidate-neighbor walk** (21/30 refused): old
   containers wrap fresh content several levels down; without
   per-node identity there is no cheap way to know which memo-hit
   subtrees to re-verify.

## The answers

**Q1 Node identity.** The arena needs stable node ids with parent
links: a per-container record (span, parent slot, epoch) written at
`store_tagged_array`/`store_hash` from the parser's own derivation
bounds, maintained by `set_leaf_length`/`set_array_slot` through the
parent link (O(depth) per write -- the fast path's 12 us step can
afford ~0.1-0.3 us of ancestor updates; the incumbent already pays
more), remapped by `compact` alongside the pools. Pool indices are
NOT identity (compaction moves them; the deep surgery overwrites
slots in place); the epoch distinguishes "the same node, grown" from
"the slot reused".

**Q2 Boundary re-verification.** The leaf table already IS the
boundary verifier (slot, offset, length, cert, producer) -- the L3
tier reuses it: an edit verifies only the leaves whose spans the
edit's bytes touch (the read-marks machinery), and a container's
validity = its recorded span vs its children's verified spans. The
item-scoped repair (rs#894/rs#900) is the memo-space approximation
of exactly this; its remaining 760 us premium is the container-side
half.

**Q3 Coordinate-shift machinery.** `shift_input_refs` + the leaf
table's deferred shift already shift leaves in O(index) with the
containers DEFERRED (pending shifts applied at lookup -- rs#887's
form). The L3 tier extends the deferred-shift pattern to the
container records: a per-record pending-shift list, materialized on
probe.

## The order of work

The parent-link/span record is S7-adjacent (an arena structural
change) and unblocks BOTH the repair's remaining premium AND the L3
tier's first tranche; the Arc<str> input (S7's other half) is
independent and stays API-gated. Recommended sequencing:
(a) the arena record + parent links (internal, no API change);
(b) the repair's probes become O(1) reads (the 760 us closes);
(c) the persistent-tree tier's first tranche on top of (a)'s
identity. #798's tranche list then proceeds on real foundations
instead of another memo-space approximation.

## Measured addendum (2026-12-12): the record landed; the "760 us closes" premise did not hold

Tranches (a) and (b) built on this doc (branch `perf/l3-arena-records-798`):

- **(a) the arena record** (span via leaf-slot extremes, parent link,
  epoch, trust stamp) is exact — `identity_failures 0` on doc0/doc3 and
  three nested-grammar seeds — and within noise of baseline
  (doc0 all-step p50 12.0 -> 11.7 us; doc3 88.9 -> 88.2; incumbent-step
  +2.6% median, ranges overlap). Plain parses pay one branch per store.
- **(b) the O(1) probe** replaced the two O(depth) descents 100%
  (10,939 doc3 probes, 0 descents, 0 mismatches) — but the record read
  is ~60 us of cold cache misses against a cache-hot ~21 us descent:
  **the repair's ~700 us is the walk's ITERATION, not its span probes.**
  The probes ship opt-in (`PARG_CONTAINER_SPAN`) and off by default.
  Tranche (c) should be costed against the iteration, not the probes.

The same differential surfaced a pre-existing token-surgery identity
divergence on pristine v1.8.0 (19/60 nested streams; pinned in the
spec `token_surgery_diverges_on_a_deletion_after_a_member_close`,
tracked as #917 — since FIXED: two deletions meeting at one current
start chained the plain area to the NEAREST old end; the frame now
ties to the FARTHEST, and the token-width kill predicate uses the
same view).
