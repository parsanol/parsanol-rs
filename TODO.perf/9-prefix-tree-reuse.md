# 9. Prefix-tree reuse (specced, unscheduled)

The measured ceiling of edit-span memo retention (items 4/8) is the
structural re-walk: every keystroke still traverses the whole rule
structure against memo hits (~2 hits/line on the KV benchmark,
~1.5–1.7x total). Single-digit-millisecond keystrokes on
hundred-KiB-plus documents require reusing the previous parse TREE
for the unaffected prefix — the tree-sitter design:

- Persist the previous AST (arena-backed) alongside the memo window.
- On edit at offset O: the reused prefix is the deepest ancestor
  chain whose span ends at or before O; splice its subtree, reparse
  the suffix, rebuild ancestors' containers along the right spine.
- Node identity/height bookkeeping decides splice points (a parent
  cannot be reused when the edit lands inside its span).

This is a parser-architecture change (persistent trees, not just
persistent memo), gated by the same tree-equality corpus as item 4.

## Round 2026-09-24: foundation + two cache bugs + honest negative

**Two real bugs found by the new gates (both fixed):**

1. **Boundary-touching retention was unsound.** Retention kept entries
   with `end_pos <= cutoff` — but an entry ENDING exactly at the edit
   offset used the byte at that offset as its match boundary (maximal
   runs stop there). An edit can make the run extend differently, and
   the stale span replays (KV corpus: insert "xx" right after a key
   run → parse consumed 80 of 382 bytes). Retention is now STRICT
   (`end_pos < cutoff`) in all four retain sites.
2. **`DenseCache::insert` recycling wiped snapshot-marked entries.**
   The max_entries recycle cleared the WHOLE cache, cross-parse
   retention included — measured 0 hits across a 100-keystroke session
   on 911 KiB (every parse after the first ran cold). Recycling now
   preserves snapshot entries and grows the slot table instead when
   nothing else remains.

**Retained-tree API (foundation for the splice):**
`IncrementalParser::parse_retained / parse_with_edit(s)_retained /
retained_arena` — the session owns its output arena, so retained
entries need NO adoption copy (identity adopt + `snapshots_in_live`
hit path), full container entries survive, and the previous parse TREE
persists alongside the memo window. Gated by
`parsanol/tests/incremental_retained.rs`: 40-edit deterministic
sessions (insert/delete/replace + a boundary edit at offset 0) must
match a full cold reparse's OUTCOME — tree deep-equal on success,
error payload identical on failure (edits can invalidate the input;
both engines must agree on that too). Session budget: the persistent
arena resets wholesale past 64 MiB.

**Honest negative (TODO.perf/7 discipline):** full container
retention through the dense memo is a NET LOSS — 0.40x mean / 0.53x
p95 vs the terminal-only snapshot tier on the 911 KiB / 100-keystroke
bench (`examples/incremental_retained_bench.rs`, both tiers gated
per keystroke). One `max_entries` budget cannot serve the live parse
window AND the retained prefix at once; the recycles and the
O(entries) retain passes dominate. Denser memoization is NOT the
path — the win must come from the actual splice: parse only the
suffix from the parent grammar position and rebuild the right spine,
which the retained-arena API now makes possible (same-arena subtree
reuse is O(1); the adoption copy that motivated the item-4 ceiling
is gone). The retained API ships as the foundation and stays
NON-default until the splice lands.

## Splice v1 shipped (2026-09-24, later): correctness complete, perf pending

`try_splice` runs inside the retained family for repetition-spine
documents: chain-walk the previous body-item boundaries to the last
intact item before the edit, parse ONLY the suffix iterations, rebuild
the root from grafted prefix items + new suffix items (re-wrapping the
Named hash). Fallback to the full retained parse on any mismatch; the
64 MiB arena reset also drops the graft state (stale-node fix).

Honest status: the splice is CORRECT (all gates pass through it) but
not yet a measured WIN — at 911 KiB the per-edit overhead (multiple
O(entries) retention scans, the 911 KiB set_input clone, the graft
copy) still exceeds the saved traversal, measuring 0.59x vs the
snapshot tier. The next lever is fusing the three per-parse cache
scans (pre-drop retain, chain collect, post-retain) into one pass and
dropping the per-parse input clone. Until then the splice stays
NON-default behind `parse_*_retained`.

## Round 2026-10-30: the instrument was lying; the scans are not the cost

Attempted the "fuse the scans + drop the input clone" lever. The
pre-parse retain became a lookup-time invalidation line (pre-parse
entries at/after the cutoff answer misses and are removed on touch,
with linear-probe cluster re-homing — insert never overwrites keys,
so masking alone accumulates shadow duplicates) and the arena input
spliced in place. All retained gates stayed green.

Two measurement lessons, both expensive:

1. **Sequential tier legs are unusable on a shared host.** The
   retained-vs-snapshot ratio, measured with the snapshot leg minutes
   before the retained leg, swung 0.59x -> 1.50x -> 1.97x -> 0.85x
   across runs purely with the load (70-90). The bench now runs the
   two tiers INTERLEAVED — one keystroke stream, two input copies,
   both sessions parsing the same keystroke milliseconds apart — so
   the ratio is the measured quantity.
2. **Under the interleaved instrument the lever is PARITY.** Baseline
   1.05x mean / 1.33x p95 vs the scan-fusion variant 1.04x / 0.99x
   (911 KiB, 100 keystrokes, 89/100 spliced). The pre-parse
   retain+rebuild and the whole-document clone are NOT the
   per-keystroke cost; the attempted machinery was reverted per the
   TODO.perf/7 discipline (unmeasured complexity does not ship). One
   real pathology stays recorded: masking EVERY entry past the line
   (not just pre-parse ones) measured 0.71x — spans crossing the edit
   lost memoization and duplicated until the recycle thrashed.

The dominant per-keystroke cost in BOTH tiers at 911 KiB is the
post-parse `retain_snapshot_adopt` full pass — the retain scan, the
per-entry adopt, and the FULL slot rebuild over ~10^6 entries —
roughly 400 ms of the ~400 ms retained leg. That is the next lever,
and it is the "slot-local drops" follow-up this file already names:
drop stale entries where they probe and fix only the touched cluster,
never rebuilding the table per parse. Until that lands, the splice
stays NON-default behind `parse_*_retained`.

## Round 2026-10-30 (later): the retention path is second-order; the suffix reparse is the workload

Implemented and measured the slot-remap retention (single compaction
pass recording old->new indexes; sequential slot remap; shift-until-
empty chain repair instead of the per-parse probe rebuild). Correct —
the 40-edit gates and the full suite stayed green — and REPARITY:
1.06x mean / 0.99x p95 on the interleaved bench, against the same-day
baseline's 1.05x / 1.33x and the scan-fusion variant's 1.04x / 0.99x.
Reverted per the TODO.perf/7 discipline.

**What three instrument-corrected variants now agree on** (baseline /
scan-fusion / slot-remap all within noise of each other): cache
maintenance on the retained path — the pre-drop scan, the full slot
rebuild, the input clone, the adoption pass — is SECOND-ORDER at
911 KiB. The dominant term both tiers share is the SUFFIX REPARSE:
the keystroke stream spreads edits across the whole document, and an
edit at fraction f of the document forces a reparse of the (1-f)
remainder in EITHER tier — the splice reuses the prefix, the snapshot
tier's memo retention covers the same prefix, and both then parse the
suffix. The measured ~1.0x ratio is the workload's shape, not an
implementation gap.

Consequences for the next round (open design questions, not
scheduled):

1. **The single-digit-ms target requires the suffix reparse to get
   cheaper**, not the retention bookkeeping: either a right-spine
   tree splice (reuse the suffix's unchanged TAIL as well — true
   persistent trees, the original item-9 ask beyond prefix reuse),
   or denser memoization of the suffix (item 7's negative was
   measured on the pre-tree architecture and deserves a re-test
   under the retained tier).
2. **The bench should bucket latencies by edit position** (early /
   mid / late thirds): end-of-document typing — the realistic editor
   case — pays a tiny suffix in both tiers, so the tiers' difference
   (if any) lives in the maintenance band, which the mean over
   document-wide edits hides. Measure there before optimizing there.
3. The retained tier stays NON-default: no regression measured, no
   win measured.

## Round 2026-10-30 (final): the remap lands under the bucketed instrument

The bucketed bench found the case the mean hid: end-of-document
keystrokes pay ~150 ms of pure maintenance in both tiers, and there
the slot-remap retention reproduces a ~15% win across runs (late band
1.14x -> 1.18x/1.19x; the snapshot tier's late mean 166 -> 140 ms via
the shared primitive). SHIPPED (perf/late-band-remap).

Laws this arc burned in:

1. Interleave the A/B legs — sequential legs minutes apart swing 2x
   with host load.
2. Bucket by edit position — a document-wide mean over the suffix
   reparse can hide any maintenance-band win entirely.
3. The maintenance band (~10^6-entry scans/rebuilds) is the retained
   tier's remaining floor; the splice stays NON-default (no measured
   mean-level win), but end-of-document typing — the realistic
   editor case — is now measurably faster in both tiers.

## Round 2026-11-12: the remap-shaped pre-drop retain — measured negative

rs#464's lever 1 (shrink the maintenance working set) started with the
cheap half: the pre-drop `cache.retain` re-hashed every survivor per
parse (fill + hash + probe over ~10^6 entries); the remap shape
`retain_snapshot_adopt` already ships (compaction + old->new index
remap + hole repair, no re-hashing) looked like a drop-in.

Interleaved min-of-3 A/B on the bucketed instrument (911 KiB, 100
keystrokes, late band = end-of-document edits where only maintenance
differs):

| config | retained late (ms, legs) | snapshot late (ms, legs) |
|---|---|---|
| baseline (rebuild) | 19.34 / 18.78 / 19.63 | 40.40 / 40.21 / 40.70 |
| remap retain | 20.23 / 19.29 / 20.38 | 48.80 / 46.69 / 53.79 |

**The remap loses in BOTH tiers** — retained median +0.9 ms (+4.6%),
snapshot +6 to +13 ms. Mechanism: the remap vector is 4 MB of i32 over
10^6 entries, and the two capacity-wide remap/repair loops read it
random-access against the slots array; the rebuild's sequential
hash+probe writes stay in cache and pipeline. The jit#458 lesson again:
the count of operations is not the cost — memory layout is. REVERTED.

What this closes and what remains: the remap SHAPE for the pre-drop
retain is closed. The O(retained) index (rs#464 lever 1 proper — a
position-bucketed summary so the scans SKIP whole buckets instead of
visiting entries) remains the open design: it changes which entries
get visited, not how the table is maintained, so this negative does
not bound it. Next after that: lever 2, the dense suffix memo re-test
under the retained tier (item 7's negative predates the tree
architecture). The instrument baseline for both: retained late band
min 18.78 ms.

## Round 2 design (next session): the dense suffix memo, re-tested under the retained tier

Item 7's negative (1.8x regression from faulting cold dense-table
pages, 0.87–0.98x from growth rehashing) was measured on 64 KB
REPARSE inputs where a fresh VM paid the memset before its first
instruction. The retained tier's late band is a DIFFERENT cost
regime, which is exactly why the re-test is owed:

- **The window is small.** End-of-document edits reparse a suffix of
  a few KiB; a dense table sized to the suffix window faults a few
  pages, not hundreds of KiB. Item 7's memset objection inverts.
- **The keys are local.** The suffix memo's (pos, atom) pairs sit in
  a narrow position range — a dense index by (pos - window_start)
  turns the hashbrown tuple hash into an add, and the table stays
  cache-resident for the whole window.
- **The instrument is already burned in**: the bucketed bench's late
  band, interleaved min-of-3 A/B, strict-cutoff gates, the 40-edit
  sessions. The lever closes honestly either way.

Implementation shape: a dense memo variant behind the retained
parse's cache construction (`new_with_cache_and_snap` gains a
window-sized dense alternative; PARSANOL_DENSE_SUFFIX=1 selects it
for the A/B), keyed by (atom_id, pos - window_start) with a small
sentinel for out-of-window probes falling back to the hash map.
Measure the late band; a mean-level win there is what the splice
never had.

## Round 2 (final, 2026-11-13): the shrink lands — the late band drops below 22 ms

rs#464 round 2: `DenseCache::shrink_to_entries` rehashes the retained
survivors into a right-sized table after the post-parse retention
(the capacity-wide maintenance loops were scanning the session-start
slot table, millions of slots, per keystroke). The insert path's
load-factor check grows the table back naturally if the retained set
recovers. SHIPPED (fix-corpus-ref -> #482).

Interleaved min-of-3 A/B on the bucketed instrument, under RISING
host load (the snapshot tier — shrink-free — moved UP):

| config | retained late median | retained late min |
|---|---|---|
| baseline | 24.22 ms | 23.56 ms |
| shrink | 21.99 ms | 20.94 ms |

Retained/snapshot ratio: 2.5x -> 4.3x. The mechanism contrast with
round 1's remap negative is the record's lesson: the remap wrote a
4 MB vector with random access against the old slots array; the
shrink writes a fresh right-sized table sequentially and then all
maintenance loops scan only what survives. Same maintenance problem,
opposite data motion, opposite verdict. The strict-cutoff gates and
the 40-edit sessions stayed green throughout (618 passed).

## Round 2026-11-16: receipt-named THE lever (rs#528 first receipt)

The rs#533 incremental receipt measured this design's current state on
JSON keystroke traces: correct at 400/400 tree-identity checks, but
**no speedup** — 0.93× own-fresh on 13.4 KB, 1.16× on 151.9 KB, while
tree-sitter's old-tree reuse does 34–57×. The instrumentation shows
why: `reused 0/200` steps on the large doc — the retention rule drops
the ROOT memo entry whenever the input length changed, and a value
grammar's root spans the entire document, so every keystroke
invalidates the whole window. This item's splice design (deepest
unchanged ancestor chain) is exactly the fix; the earlier KV
engagement results (rs#271: 5/5 spliced, sub-ms) plus the collapse
analysis in rs#258 carry over. The second lever is per-step fixed
cost (snapshot adoption + budget checks) — the incremental session's
machinery currently eats what the memo saves.

## Round 2026-11-16 (2): the reused-0 decoded (rs#542)

Instrumented session on the doc3 keystroke trace: the v1 splice is
ineligible (`rep=false` — json's root is not a repetition spine), and
the memo-window reuse collapses because the retention cutoff drops
every entry above each new edit while the suffix is never
length-shift-reused (tree-sitter reuses BOTH sides; the accounting:
step 1 kept 706, step 2 kept 0, all steps after kept 0). The gate
path is filed as rs#542 with the full accounting; suffix key-shift
(`pos' = pos + delta` above the edit) is the named lever and it
composes with the existing spine splice. Identity held 400/400
throughout the instrumented session; the engine is correct, the
retention policy is the gap.

## Round 2026-11-27: the P2 arc — three levers shipped, one falsified (receipts in benchmarks/published/results/2026-11-27-splice-construction-lever.md)

1. **The construction lever** — the per-edit `PortableParser`
   construction computed the O(atoms) analysis every keystroke; the
   session now computes it once (doc0 incr p50 −9 to −12%).
2. **The probe-phase correction** — nav is 17 us; the parse remainder
   scales 5.1x with the edit offset.
3. **The suffix re-key: FALSIFIED** — the splice clones suffix items;
   re-keyed memo entries are structurally unconsulted. The
   falsification re-diagnosed the 5.1x term as the graft's
   shifted-copy clone.
4. **The lazy-span-shift graft** — `AstArena::shift_input_refs`
   shifts stored InputRefs in place; the graft re-references pool
   handles. doc0 p50 −32%, doc3 5.1x, identity 0 (PR #718, merged).
5. **The pool dead-node reclamation** — the shift pass is O(pool)
   and dead nodes made the pool grow 44x over the live tree (shift
   310 us at edit 200). `AstArena::compact` behind a self-tuning
   payback gate (the uniform 2x trigger FALSIFIED on doc3:
   485 us -> 20.9 ms; tree-sized per-edit fresh never reaches
   payback). doc0 pool ~9k at the tail, shift ~9 us, doc0 max
   −73% (PR #719). The retained family's "snapshot" bit split
   (RETAINED_PERSISTENT_BIT) after the identity-adopt entries
   corrupted identity at doc0 edits 39-41; two regression specs pin
   the primitive and the session.

Remaining named lever: the bridge parse's memo-warm interior (the
high-offset parse calls — the p95 driver the shift never was).
doc0 p50 232 us vs tree-sitter's 14.3 us = 16x. The doc0/doc3
absolute receipt bakes are quiet-machine pending (this arc's A/B
ran at load 34-80; the RELATIVE verdicts are the gate).

## Round 2026-11-27 (final): the memo-warm interior SHIPPED — the parse remainder decomposed and the retention unlocked

The instrument-first gate ran: PARG_SPLICE_PHASES now decomposes the
parse remainder per splice (v1-suffix / deep / bridge / tails). doc0:
v1-suffix never engages (json's root is not a repetition — the
rs#542 decode confirmed by 0 everywhere), the deep derivation probe
fires on 163/200 edits, the level-0 bridge on 37 (tail-dominated —
its max WAS incr_max), tails ~1.5 us.

The mechanism was sitting in the code: the shift retention's
`shiftable` predicate kept only `Nil | InputRef` entries above the
edit — written BEFORE the span-shift existed. Post-#718 the bulk
shift moves every stored InputRef and a cache entry's Array/Hash
payload is a position-independent pool handle; the above-edit
containers were being dropped and re-parsed whole. The lever relaxes
`shiftable` to the position predicate (the re-key still shifts only
InputRef data_a; straddlers still drop; multi-region keeps the plain
retain).

Measured (load 232-244 — the quiet re-bake remains the receipt
formality): doc0 incr p95 56.2 ms -> **618.8 us**, max 271 ms ->
**2.27 ms**, reused 382,776 -> 1,294,500; doc3 reused 415,541 ->
**11,051,417**; identity 0 and splice 200/200 on both traces; 620
lib tests + all integration suites green in debug. Shipped
(#722); the 1.5.26 train rides it.

## Round 2026-11-30: the splice probe's cold item decoded — the session's initial parse ran on the default memo window

The phase decomposition named the deep derivation probe as doc0's
dominant per-step term (~111 us of ~187 us probe+reparse), and the
miss-key trace explained why: the probe re-derived its ~647-byte
straddling item at 492 misses vs 4 hits — key-ABSENT misses, not
stale-generation rejections. The survivor histogram located the loss:
the session constructor hard-initializes its memo to
`DenseCache::new(4096)` (max_entries 3072) and `parse_retained` ran
`retained_parse(input, fresh=false)`, so the initial full parse never
took the for_input-sized branch. The doc0 parse (~7.7k inserts)
recycled the oldest half at the cap repeatedly, keeping only the
newest window: the session started its life holding 2889 entries,
ALL above byte 8217 of 13013. The shift retention's predicates were
never wrong — the entries they were asked to keep did not exist.

Fix: `retained_parse` treats a stateless session as fresh regardless
of the caller's flag (`cache.is_empty() && prev_input_len == 0`).
The initial parse (and a virgin session's first edit parse) sizes
its memo for the input and runs without a recycle. Interleaved
min-of-3 A/B at load 16-27 (identity 0 / splice 200/200 both sides):
doc0 incr p50 145.3 -> 125.5 us (-13.7%), p95 -20.9%, max -30.8%,
reused +34.5%; doc3 p50 -6.5%, max -26%, reused +26.8%. Deep probe
mean 240 -> 42 us, miss max 492 -> 51 (the residual ~33 median is
the legitimate straddling chain). Shipped (#774); the quiet-host
absolute re-bake and the full train ride it.

Diagnostic law re-confirmed: count-of-operations reasoning missed
this for months because the predicates were CORRECT — the loss was
a sizing interaction upstream of every predicate. The miss-key
classification (EMPTY vs STALE) plus the survivor position
histogram found it in one session.

## Round 2026-12-01: the integrity gate's total form — bounded probes replace the whole-table pre-pass

Reading the round-22 retain-band decomposition to its floor: the
adopt walk was already O(fresh inserts) (the tail-window
invariant); the phase's bulk was the unconditional
`table_reachable()` pre-pass at the walk's entry — O(entries x
cluster) on every keystroke (15-40 us at doc0, heavier at doc3).
The gate's contract (never crashes, never proceeds broken) moves
INTO the probes: the bounded index probe sees the stranded class
(a hole cutting a chain before its entry) and the repaired probe
falls back to the full rebuild + retry. Same totality, zero
pre-pass; `table_reachable` superseded and deleted. Strict work
deletion — the cascade-quiet flip mechanism does not apply.

Interleaved A/B (noisy host, load swings documented per leg): doc0
p50 -24% on the cleanest pair (identical fresh p50), wins all 3
legs; doc3 p50 -39/-41% with the BOUNDED side stable at 0.98 ms
(leg 1 ran at a ~35% load disadvantage and still won by 41%).
Identity 0 both traces; fingerprints byte-identical (1,741,736 /
14,015,662). Spec stranded_chain_repairs_via_bounded_probe_
instead_of_panicking pins the crash class (the pre-change
equivalent hit unreachable). Receipt
benchmarks/published/results/2026-12-01-bounded-probe-gate.md; the
quiet bake is the formality. The 1.5.36 train rides it.

## Round 2026-12-01 (2): the per-step decomposition closes the tranche candidates — the floor is architectural

Four levers were filed from the round-22 decomposition and each was
resolved by measurement the same session (the issues carry the
instruments and numbers):

- **#784 the deep probe**: 57 dispatches per step (~2.1/miss), 34
  misses / 25 hits, stable floor ~31 us for the ~540-byte item —
  ~540 ns per re-derived entry (derivation + trivia + capture + pool
  write + insert). The one consistent armed sample put derivation at
  87% of the probe wall. NO pathology: the misses are key-ABSENT
  (invalidated by the edit) — the irreducible local re-derivation.
  The probe is at its memo-architecture floor; the next lever there
  is architectural (wider splices, e.g. value-level splices for
  scalar edits).
- **#785 the patch surgery**: measured 1.7-2.1 us (items_prev 4,
  run_items 23) — the round-22 "~30 us assembly" attribution was
  wrong. The remainder belongs to step assembly outside the surgery
  and the periodic pool-compaction spikes (~290 us invalidate steps
  when the #719 payback gate fires — the p95/max driver, a known
  deliberate trade).
- **#786 the shift walk**: ~8-9 us/step (~8% of the step) — under
  the item-12-style materiality gate; closing second-order. The
  walk's O(all-entries) property is load-bearing (above-edit keys
  genuinely move; a lazy shift adds a probe-path read).
- **#787 the dense suffix memo**: superseded — the misses are
  invalidations, not slow lookups; valid keys already serve at
  nanoseconds. A window-predicate router would add a read per miss
  on the hottest path (the falsification class).

The decompose-to-floor law now has its cleanest pair of examples:
the round-22 estimates misattributed two terms (patch 15x overstated;
the probe's floor missed entirely), and only the instruments caught
it. The criterion-1 remaining gap is the memo-architecture floor
itself — the honest engineering frontier is the splice-width
program, not per-term diets.

## L1 landed (1.5.38; rs#803-#807, 2026-12-03) — the budget, corrected twice

Nine slices, every one gated by the identity protocol (doc0-3 + the
corpus, 0 failures) and the two-width differential (token == probe ==
full parse): the leaf-recording surface, the token-width splice, the
nesting walk (the deep candidate at the deepest nesting; the patch a
per-level loop), the arena compaction budget at its analytic
break-even, the leaf recording of the three kernel-produced leaf
shapes (the fused quoted-string scan, the bulk char scan, the string-
shape kernel — none passes the dispatch tail), the run-width splice
(both run shapes; the single-leaf form inside a capture), the cache
shrink margin 4x.

**doc0 (load 8-11, interleaved): the step 92-94 -> 73-77 us; the deep
slice 14 -> 2.7 us.** doc1 560 -> 418 us, doc2 225 -> 30, doc3 ~0.9 ms
unchanged. The round's real lever was invisible until the instruments
went into the kernels: **the string-shape detector ran cold in every
per-edit parser** (~17 us on its first string) — the "14-18 us deep
probe" was never the probe's 18 derivations. The memo is now shared
with the session. Second: the nesting depth of the candidate (the
deep item 542 -> 118 B). The leaf-width path the issue projected
("31 -> 5 us") fires 0x on the benchmark's shapes (JSON strings are
one leaf each) and is kept for wrapper-heavy grammars.

**The step budget now: prune 37 + arena shift 13 = 68%; bridge 3,
patch 4-6, deep/token ~3, retain ~2.** Re-derivation — what this
item's persistent-tree design addresses — is ~10 us. The gap to
tree-sitter's 12-14 us is the position-keyed memo's per-edit
O(entries) rebuild, and every local lever around it is measured:
tombstones (the shift moves the keys: 7151/8929 unreachable), the
pos-bucketed walk (#786, under the gate), biased-frame/epoch keys
(the lookup-read law), retention thinning (the bridge's working set:
3 -> 77-94 us). The way down is the shift-invariant key relative to
the spine item (rs#798's frame) — a lookup-read-free mapping is the
design gate; the splice tiers stay as its fallbacks. Acceptance
unchanged: doc0 quiet p50 at tree-sitter's band, identity 0.

## L3 slice 11 landed (rs#811, rs#812; 2026-12-03) — the lazy edit frame: the memo keeps its keys

The prune's floor was the position-keyed memo's per-edit O(entries)
rebuild — twice measured, every local lever around it falsified. The
L3 frame's option 2 ("translate the query, keep the old-coordinate
table, merge at a budget"; #786 had declined it by reasoning — a lookup
on the probe path) is built and exact: the table's keys stay in the
frame's coordinates, an edit registers its span, its overflow arena
and its kills, lookups translate (the full parse never enters frame
mode: one predicted branch), and the eager re-key runs every 32 edits.
Receipt: benchmarks/published/results/2026-12-03-lazy-frame.md.

**doc0 (interleaved, load 5.5-5.9): 57-59 -> 27-31 us p50; doc3
756-777 -> 170-192 us; tree-sitter on the host 12.0 / 78.6 — the gap
4.9x / 9.8x -> 2.3x / 2.3x.** Identity 0 on doc0-3. Before the frame,
rs#811 took the nesting walk 4.0 -> 1.1 us (it cloned the memoized
path and a step per container per keystroke) and the instrument's
eleven per-step env reads (~2 us) off the step.

**Exactness was the work** — nine defects, every one caught by the
cache-level differential (`cache::frame_differential`: the eager prune
and the frame fed the same random edit sequences and inserts, every
lookup compared) and each now a spec. The two structural facts the
frame rests on: an entry whose span holds an inserted byte has no
faithful frame interval (so live entries are judged on their current
span), and a deletion's dead byte has no current position (so it is
judged on its frame start inside the old interval). Neither view
over-kills.

**The step budget now (doc0, p50, load ~5): begin_edit 2-5 + arena
shift 4 + probe 7-8 (cand 2, bridge 0-18, patch 5) + frame compaction
~4 amortized (125-140 us every 32nd edit).** The remaining levers are
the per-edit rebuild of the two piecewise tables and the union index
(~5 us), the compaction's bulk translation (~100 us: three random
loads per entry into a dense table past L1), the candidate evaluation
(2 us: the token detection's tree walks) and the patch (5 us: the
tree copies). None is architectural; the prune no longer bounds the
step. Acceptance unchanged: doc0 quiet p50 at tree-sitter's band.

## The frame's per-edit diet (2026-12-03, later): the next lever, designed; measurement pending a quiet host

Reading `register` against the step budget (begin_edit 2-5 us, of
which the union index 2.7 and the two piecewise tables 1.7): every
edit clones and sorts the record list twice, allocates the two point
lists and six `PieceShift` vectors, and rebuilds the kill index — an
O(n^2) prefix-union table (`rebuild_stabs`: n <= 32 regions, each a
copy of the merged union grown one kill at a time; six more vectors).
The table exists so the probe's kill predicate is two interval stabs
(O(log K)); it is rebuilt whole every edit because the older kills'
CURRENT intervals move with each edit (the clamp/shift loop), which
stales every stored union.

Two cuts, in order of certainty:

1. **Buffer reuse (no algorithm change).** `PieceShift::build_into`
   over the frame's own storage; the record copies, the point lists
   and the stab vectors become frame-owned scratch (`clear()` +
   `reserve()`). ~16 allocations per edit -> 0 after warmup; the
   sorts stay (n <= 32). Guarded by `cache::frame_differential`.
2. **The hull-then-scan kill predicate.** With the frame bounded at
   32 kills, the probe can test "does any kill of my prefix meet the
   span" by a scan (<= 32 x 2 comparisons, ~30-60 ns) behind a
   per-prefix bounding hull (min start / max end: one compare rejects
   most lookups) — deleting `rebuild_stabs` (-2.7 us per edit) at the
   price of a scan on the probe path (tens of lookups per step: up to
   +1-2 us). A measured A/B decides; the differential decides
   exactness. If the scan loses, the per-prefix hull alone still
   lets `rebuild_stabs` skip the flat copies for prefixes whose hull
   the lookup misses.

Neither is built: the host read load 118-467 through the day (no
interleaved A/B is honest there), and the campaign's law is a
measured re-try. Both ride the first quiet window with criterion 4's
re-bakes.

**Cut 1 measured in the window (2026-12-03 ~23:40, load 4.6-5.7):
a WASH — falsified.** rs#820 (exact under the differential, 9/9) ran
eight interleaved legs per arm against main: doc0 base median 31.6 us
vs reuse 33.3; doc3 187 vs 190; identity 0 in all 32 runs, reused and
spliced identical. The ~16 per-edit allocations were free (the
allocator's fast path); the per-edit cost the step budget attributes
to `begin_edit` is the O(n^2) `rebuild_stabs`, not the tables. rs#820
closes unmerged. Cut 2 (the hull-then-scan kill predicate, deleting
`rebuild_stabs`) is the next measured re-try; receipt
benchmarks/published/results/2026-12-03-quiet-bake-frame-build.md (which
also carries the comparator at the window: doc0 31.6 us vs
tree-sitter 12.1-12.8, doc3 187 vs 84.6 — the gap 2.5x / 2.2x).

**Cut 2 LANDED (2026-12-04, rs#824): the hull-then-scan kill predicate.**
The O(edits^2) `rebuild_stabs` union index is gone (+53/-92): the
predicate is a bounding box per view, then a scan of the suffix's kills
(`killed_scan`'s per-kill rule) — exact under the three differentials.
The quiet-window A/B (eight interleaved legs per arm, load 4.3-6.9):
doc0 hull ahead in 6 of 8 (medians 30.8 -> 29.9 us), doc3 a wash;
identity 0, reused/spliced identical in all 32 runs. Merged as a
simplification with a small, consistent doc0 win; receipt
benchmarks/published/results/2026-12-04-hull-then-scan.md. The budget after:
begin_edit (the clamp/shift loop + the two relayouts) + arena shift 4 +
probe 7-8 + patch 5 + compaction ~4 amortized. Next: the compaction
budget A/B (FRAME_EDITS 32 -> 64/128), the arena shift, the patch.

**The compaction budget, placed (2026-12-04): 32 stands.** Six
interleaved legs per arm at load 4.7-8.1: FRAME_EDITS 64 is a LOSS
(doc0 median 31.2 vs 27.6 us, main ahead 6/6; doc3 178.8 vs 167.7);
16 is a wash within the noise (doc0 29.2 vs 29.4; doc3 183 vs 189).
The per-step cost of a longer frame outweighs the compaction it
defers, and a shorter frame buys nothing. Receipt
benchmarks/published/results/2026-12-04-frame-budget.md. Next measured
re-tries: the arena shift (4 us) and the patch (5 us).

**The arena shift (4 us), read against its floor (2026-12-04).**
`shift_input_refs` scans the whole leaf index and writes the pool node
of every leaf at or after the edit: on doc0 ~5k index entries read
sequentially and ~2.5k scattered pool writes — about 1.6 ns per
written leaf, L1/L2 speed already. Two designs were read to the ground
before building: (a) the lazy shift (record the shift, translate on
read, as the frame does) — the arena's accessors return `&AstNode`
INTO the pool and 22 sites read `InputRef { offset }` by value, so a
translation would return owned nodes on the hot read path for every
consumer, fresh parses included; (b) a sorted leaf index (binary
search, suffix-only) — saves only the prefix scan (~1 us) and pays a
per-step merge of the suffix reparse's new leaves (O(leaves), more than
it saves). Neither is built: the pass is within ~1 us of what the
eager rule costs, and the remaining step (doc0 ~28 us at the quiet
window: probe 7-8, patch 5, begin_edit ~2, arena shift 4, compaction
~4 amortized) has no single lever worth 2x. Criterion 1's 14.3 us band
needs the probe's bridge tail or the patch (the tree copies), each an
architectural change to the splice; the named micro-levers are
exhausted: buffer reuse (wash), the union index (landed), the
compaction budget (32 optimal), the arena shift (at its floor).

**The in-place spine patch LANDED (2026-12-04, rs#832).** The previous
tree's spine is exclusively owned after an edit inside it, so the
splice overwrites ONE slot (`AstArena::set_array_slot`, exact O(1)
leaf-index maintenance) and every container above keeps its handle —
the per-edit list copies are gone. Exact: identity 0 on doc0-3 with
reused counts identical; lib 641/641; incremental_retained 10/10.
Measured in CPU time per step (the runner's new `cpu_p50` — the host
read load 63-224 all day): doc0 **-12%, ahead 6/6** (the step timeline:
total 41.5 -> 34.0 us, the patch phase 9 -> 5); doc3 +2% within noise —
its step is 62% BRIDGE (138 of 224 us) and its patch was 4 us already
(the run-items clone, not list copies). Receipt
benchmarks/published/results/2026-12-04-in-place-spine-patch.md. **The next
lever is the bridge** (L1: the value-level splice) — doc3's step is
62% bridge, doc0's median step 0.

**The bridge keeps the run table (2026-12-04).** The 62% reading was a
bimodal p50: steps 0-66 spliced deep (bridge 0), and from the first
level-0 bridge on every step bridged — the timeline's `runs n 0` names
the mechanism, one bridge step cleared the whole run table
(`deep.is_none() -> spine_runs.clear()`), the next walk had no
candidate and bridged in turn. The first bridge after a frame
compaction cost 179 ms (cold memo), the steady regime ~160 us.
A bridge step re-derives one item through the memo: the lists on the
edit's path miss and are re-recorded by that parse, the untouched
subtrees hit byte-identically. The repair adopts the step's own records
(the per-edit parser's tables are exactly this step's derivations),
drops the stale runs its re-recorded lists claim by start (a list keeps
its first iteration's start), keeps the hit subtrees' runs shifted,
makes the adopted leaf frames item-relative, keeps the tables paired,
and refreshes the outer list's items from the splice bounds. Spec:
`a_bridge_step_keeps_the_nested_runs_for_the_next_walk` (the walk ran
0 levels after a bridge on 1.5.41; now it reaches the deepest item).
Receipt benchmarks/published/results/2026-12-04-bridge-run-table.md.
Measured (5 interleaved legs, CPU time per step, load 70-140):
doc3 251.0 -> 149.0 us p50 (-41%), p95 544 -> 340; doc0 doc1 doc2
a wash; identity failures 0 in every run. The next term on doc3/doc1
is the input copy per step (`set_input(input.to_owned())`: 10 / 34 us)
and the arena shift (49 / 82 us); doc0's criterion-1 gap is untouched
(50 us CPU at this load; the quiet band 26-28 us), and its remaining
levers are the fixed per-edit costs the 12-04 entries receipted as the
memo-architecture floor.

