# Incremental normalize: an edit's normalize + wire end-to-end (rs#1169, 2026-12-30)

rs#1165 made the parse phase of an edit cheap on the 408 KB
`geometric_model_schema.exp` (3.1–5.4 ms vs a 139.5 ms full parse), but
end-to-end `edit + normalize + wire` stayed 108–129 ms vs 234.8 ms full
because the consumer's O(n) normalize (77–100 ms) and wire encode
(27–34 ms) dominated. This round adds a normalized-subtree cache keyed
by raw arena node identity on `VmSession`, so an edit re-normalizes only
the changed region and the containers on its path to the root. On the
408 KB schema, end-to-end **edit + normalize + wire is 11.6–13.7 ms
(best per scenario), 17.3× faster than the 211.3 ms fresh full
parse+normalize+wire (10× target met; interleaved process-CPU A/B)**,
with byte-identical wire after every edit (50 edits: 25 scenario edits
plus the 25-edit schema sequence). Normalize drops from 73.5 ms (fresh
full) to **0.07–0.52 ms per edit** (720 cache hits vs 135,326 cold
misses). The wire step is now the edit's wall: 7–9 ms extract + 1.7 ms
serialize — the model wire embeds absolute source offsets, so previous
wire bytes cannot be spliced verbatim across insert/delete edits (§5).

Host: Apple M-series, macOS 14 (Darwin 23.1.0), shared host (90 users,
load 75–100 throughout; process CPU time `CLOCK_PROCESS_CPUTIME_ID`,
load-immune). Date: 2026-12-30. Corpus:
`iso-10303/schemas/resources/geometric_model_schema/geometric_model_schema.exp`
(408,261 B; ISO 10303-11 stepmod repo, 94 entities / 181 declarations).
Base: origin/main `a497085` (1.8.36). Engine under test: branch
`feat/incremental-e2e-1169`. Harness: `examples/incremental_1169_probe.rs`
in an expressir-rs worktree (`8afefc1`, expressir main: allocation-lean
normalize + borrowed-arena extraction, expressir-rs#984;
`[patch.crates-io]` pinned to the engine under test). The engine-only
repro (grammar from the `.parg` assets, no expressir dependency) is
`parsanol/examples/incremental_normalize_probe.rs`.

## 1. What landed (parsanol-rs)

**`parsanol/src/portable/parslet_transform.rs` — `NormalizeCache`,
`NormalizeStats`** (new public API, additive):

- `NormalizeCache::normalize(node, arena, input)` produces the same tree
  as `to_parslet_compatible`, but keys every raw container node
  (`AstNode::Array` / `AstNode::Hash`) by its arena identity
  `(pool_index, length, container kind, named flag)` and answers an
  unchanged subtree in one lookup. Cached normalized subtrees live in
  the same arena and are shared between successive roots (immutable).
- Soundness: an edit's untouched regions keep their raw arena identities
  (the rule-call memo carries prefix entries verbatim and re-keys suffix
  entries in place, shifting only their `InputRef` leaves); pooled
  `InputRef` leaves of cached normalized subtrees move through
  `AstArena::shift_input_refs` like any other arena leaf. The cache
  clears itself when the arena identity or rollback generation changes
  or the caller's input differs from the arena's stored input; it
  remaps across `AstArena::compact` via `NormalizeCache::remap`
  (entries whose raw node or normalized output was dropped disappear).
  Zero-length containers (no slot identity) and inline `InputRef`
  results (not pooled, so not shifted) are not cached.
- `to_parslet_compatible` is the plain (cache-free) path, unchanged.

**`parsanol/src/portable/bytecode/session.rs` — `VmSession::normalize`**
additive API: `normalize(&mut self, input) -> Option<AstNode>`,
`normalized_root`, `normalize_stats`, `normalize_cache_len`. The session
keeps the raw root and roots both the raw root and the current
normalized tree across compaction, then remaps the normalize cache
(`PoolRemap`). Compaction budget tightened from `2x live + 64k` to
`1.25x live + 64k` (`COMPACT_DIVISOR = 4`) so repeated edits stay
bounded instead of drifting; with the normalized tree rooted, `live`
includes it.

**`parsanol/src/portable/arena.rs` — compact zero-length container
handles**: a zero-length `Array`/`Hash` handle owns no pool slot and its
`pool_index` is the store-time end (it may equal the pool length —
`store_array(&[])` returns it). Marking pushed that as a slot range and
aborted compaction with `None` at `s >= n`; rewrite indexed the map out
of bounds. Marking now skips zero-length handles and rewrite
canonicalizes them to `pool_index 0` (content unchanged). This latent
bug surfaced when the session rooted a normalized tree (normalized
trees carry `store_array(&[])` handles): before the fix compaction
returned `None` on every edit after the budget was exceeded. The same
fix is on the rs#1170 arena branch; the hunks are identical.

**Tests**: `parsanol/tests/vm_session_incremental.rs` grows two tests —
`incremental_normalize_reuses_unchanged_subtrees_and_matches_fresh_parse`
(cold parity vs a fresh full parse, repeat-normalize is one root hit,
middle edit hits > 0 and misses < cold/4, insert/delete/append/prepend
parity) and `incremental_normalize_survives_compaction_remap` (600
grow/shrink edits, compactions forced, cache hits survive the remap,
final parity). Unit tests: `normalize_cache_reuses_raw_container_identities`
(cache reuse, rollback generation clear, input mismatch clear) and
`compact_accepts_zero_length_container_handles`.

## 2. Results — end-to-end on the 408 KB schema

All times are process CPU milliseconds; fresh full baseline best of 5,
session cold open best of 5, scenario rows are single-shot edits in
sequence. **Fresh full pipeline** (parse + normalize + extract + wire)
= `parse_with_vm` 129.87 + `to_parslet_compatible` 73.50 +
`expressir::model_json` 6.88 + `serde_json::to_string` 1.72 = **213.02
ms** (wire 1,543,548 bytes). `VmSession` cold open = 260.09 ms (parse
163.77 + normalize 87.60 + wire 8.58; cold open pays the gate-off cold
parse that rs#1165 documented plus one full cache-populating normalize).

| scenario | edit parse | normalize (hits / misses) | extract | to_string | **total** | vs full 213.02 ms | parity |
|---|---:|---:|---:|---:|---:|---:|---|
| insert comment at offset 0 | 4.02 | 0.07 (3 / 26) | 7.94 | 1.65 | **13.68** | 15.6× | identical |
| insert comment at middle declaration boundary | 3.43 | 0.22 (720 / 372) | 6.91 | 1.74 | **12.31** | 17.3× | identical |
| rename an entity in a middle declaration | 3.51 | 0.20 (720 / 351) | 6.70 | 1.69 | **12.11** | 17.6× | identical |
| 20 repeated edits in one region (best / avg / worst) | 3.6–4.2 | 0.22–0.52 (720 / 349–355) | 6.65–9.26 | 1.60–3.77 | **12.32 / 13.07 / 14.58** | 17.3× best | identical ×20 |
| prepend + append comments | 3.1–3.6 | 0.02–0.18 (3–721 / 14–16) | 6.8–9.4 | 1.7 | **11.63 / 12.01 / 12.40** | 18.3× best | identical |
| **25-edit schema sequence** (one session) | 3.1–4.4 | 0.02–0.52 (720–721 / 20–358) | 6.65–9.26 | 1.6–3.8 | **11.71 / 13.11 / 15.42** | 18.2× best | identical ×25 |

The normalize cache on a middle edit: **720 hits** (every untouched raw
container, answering the whole subtree in one lookup) and 351–372
misses (the re-derived changed declaration's containers plus the new
wrappers and the root path) against **135,326 misses cold** (cache
holds 135,326 raw-container identities). The normalize step falls from
73.5 ms (fresh full) / 77–100 ms (rs#1155 receipt) to **0.07–0.52
ms**, a ~300× reduction of the dominant O(n) stage.

### Interleaved A/B (the acceptance box)

Middle declaration-boundary insert, 7 alternating rounds of the fresh
full pipeline (`parse_with_vm` + `to_parslet_compatible` + `model_json`
+ `to_string` on the edited text) vs a session's edit
(`parse_with_edit` + `normalize` + `model_json` + `to_string`, session
opened on the original text before timing):

| arm | best | median | all (ms) |
|---|---:|---:|---|
| fresh full parse+normalize+wire | 211.25 | 214.04 | 211.3, 213.5, 213.7, 214.0, 214.1, 214.6, 215.5 |
| session edit+normalize+wire | **12.23** | **12.62** | 12.23, 12.50, 12.62, 12.62, 12.63, 12.64, 12.72 |

**Ratio 17.3× best / 17.0× median** — target ≥ 10× met (best full/10 =
21.13 ms; the edit best is 12.23 ms). Per edit: parse 3.4–4.0 ms,
normalize 0.22 ms, extract 6.9 ms, serialize 1.7 ms.

### Memory across 200 same-region edits

Compaction budget `live + live/4 + 65,536` (was `2x live + 65,536`).

| 200 same-region edits | step 0 | step 50 | step 100 | step 150 | step 199 | compactions |
|---|---:|---:|---:|---:|---:|---:|
| parse only (cold 1,779,327) | 1,783,457 (+0.2%) | 1,990,713 (+11.9%) | 2,198,013 (+23.5%) | 1,824,528 (+2.5%) | 2,027,878 (+14.0%) | 1 |
| parse + incremental normalize (cold 1,966,840) | 1,966,840 (+0.2%) | 2,210,596 (+12.7%) | 1,971,272 (+0.5%) | 2,215,272 (+12.9%) | 1,932,352 (−1.5%) | 2 |

Parse+normalize averages 4.54 ms/edit; the worst single edit (50.1 ms)
is a compaction step. The pools cycle between the live set (~1.9–2.0 M
entries, including the ~190 k-entry normalized tree) and the 1.25×
budget (~2.44 M): bounded, not drifting (rs#1155's 2× budget let 200
pure-edit steps grow 47% before ever compacting). The normalize cache
also compacts itself: 135,326 entries at cold normalizes down to ~70.6 k
after compaction (dead raw-node identities and normalized intermediates
not reachable from the kept roots are dropped by the remap). On the 25
measured edits the arena stays at ~1.7–1.8 M entries, zero compactions.

## 3. Parity and gates

- **Wire parity**: after every edit in every scenario and the 25-edit
  sequence (50 edits total), the session's incrementally normalized
  root's `model_json` + `serde_json::to_string` output is byte-identical
  (string equality; 1,543,548 bytes) to a fresh full parse+normalize+
  wire of the edited text.
- **In-tree tests** (`vm_session_incremental`: 6 tests): the 4 rs#1155
  tree-parity tests plus the 2 incremental-normalize tests above; run
  in debug (and release) via `~/bin/limited-cargo`.
- Gates re-run on the branch: `cargo test -p parsanol --lib` (840
  passed, 1 ignored), integration batteries `vm_session_incremental`
  (6), `incremental_retained` (12), `incremental_arena_generation` (3),
  `vm_rep_prefix` (1) all passed; `cargo fmt --all -- --check` clean;
  `cargo clippy -p parsanol --all-targets -- -D warnings` clean;
  `cargo check -p parsanol --no-default-features` clean;
  `RUSTDOCFLAGS="-D warnings" cargo doc -p parsanol --no-deps
  --all-features` clean.
- Public API additive only: `NormalizeCache`, `NormalizeStats`,
  `VmSession::{normalize, normalized_root, normalize_stats,
  normalize_cache_len}`; no existing signature changed. Commits are
  `perf(session)` / `fix(arena)` / `style`.

## 4. Consumer notes (expressir-rs)

- **`src/normalize.rs` is quadratic under parsanol 1.8.35+ packed pool
  slots** (found measuring the baseline): expressir main's dropped-in
  normalize calls the borrowed legacy `hash_item` accessor at three
  sites (`src/normalize.rs:104,664,679`). Under the packed `NodePool`,
  `hash_item` materializes a whole-pool `Box<[AstNode]>` view on first
  use (`NodePool::legacy`) and every `store_*` drops it, so alternating
  `hash_item` probes and stores rebuild the growing pool per node:
  O(n²). Measured with parsanol 1.8.36: `expressir::ParsedTree::parse`
  on the 408 KB schema took **14.8–16.1 s wall (~8 s CPU) per call**
  (28 KB schema: 1.7–2.0 s wall), vs 213 ms for the fresh engine
  pipeline above; expressir's Cargo.toml pins `parsanol = "=1.8.34"`
  (pre-packed), so their corpus benchmark does not see it. The fix is
  consumer-side: call the owned `hash_item_at` accessor (the other
  call sites in the file already do) or adopt `VmSession::normalize`. The harness therefore uses the engine's
  `to_parslet_compatible` as the normalize reference (content-equal to
  expressir's normalize by its own unit tests).
- The expressir adoption of `VmSession::normalize` is the consumer leg
  (the current harness calls it directly); the Python/Ruby session
  follow-ups ride the all-runtimes train.

## 5. What remains

- **Wire byte splicing is designed but not landed.** The EXPRESS model
  wire embeds absolute source positions on every node
  (`source_offset`, `source_end_offset` from `attach_offset`). After a
  middle insertion on the 28 KB schema (delta +20 bytes), unchanged
  suffix declaration wire objects differ only in those numbers
  (`source_offset` 13626 → 13646), with `source` text and
  `source_length` identical — so splicing the previous wire bytes
  verbatim would break byte parity on every insert/delete. A sound,
  byte-identical splice needs the consumer to cache per-declaration
  emitted fragments keyed by the shared normalized node handle (the
  cache returns the same normalized subtree handle for untouched
  declarations) and rewrite the recorded decimal spans of
  `source_offset`/`source_end_offset` by the edit delta while copying
  the rest; `model_json` is currently a monolithic `Value`-building
  walk. With the allocation-lean extract (expressir-rs#984) the wire is
  now ~8.6 ms (extract 6.9 + serialize 1.7), ~70% of the 12 ms edit,
  and the ≤ 1/10 box is met without it.
- **Compaction hiccups**: a compaction edit costs ~50 ms CPU on this
  schema (amortized over ~100 edits with the 1.25× budget: the 200-edit
  average is 4.54 ms/edit). A cheaper compaction (dead-slot accounting,
  rs#1170) would lower the worst-case edit.
- **Cold open** is 260 ms vs 213 ms fresh full (session-mode gate-off
  cold parse plus cache-populating normalize); an editor pays it once.
- **expressir normalize.rs quadratic** finding above (§4) — consumer
  fix, not in this repo.

Receipt path: `benchmarks/published/results/2026-12-30-incremental-normalize.md`.
