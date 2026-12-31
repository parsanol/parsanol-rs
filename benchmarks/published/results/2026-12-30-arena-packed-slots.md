# The arena pool slots: packed 8-byte nodes and canonical empty tagged arrays (rs#1134)

The 21 KB EXPRESS schema (`syntax.exp`, 21,028 B) carried a VM arena of
3,222,536 B (**153.2x** the input) at 1.8.34 — the `AstNode` pool's
16-byte slots were 83.5% of it, and no dead-slot or capacity-only lever
can reach the 50x target because the live tree's slots alone are
1,490,872 B (70.9x). This round rebuilds the two arena pools as packed
8-byte slots (hash entries 12 B: 4-byte key + 8-byte value) and makes
the VM store one canonical node per empty tagged array (`[:repetition]`
/ `[:sequence]` / `[:maybe]`). The 21 KB schema's VM arena lands at
**951,512 B (45.2x)** — under the 50x target — with parse time equal
(CPU time 0.85 vs 0.85 s per 30-round invocation; min raw parse 13.2 vs
13.3 ms) and the normalized tree byte-identical to the baseline on all
136 SRL corpus files.

Host: Apple M-series, macOS 14 (Darwin 23.1.0), shared host (load 50-107
throughout: every counter is load-free; timings are interleaved runs,
min-of-30-rounds per invocation, 4 alternating invocations per arm).
Fixture: `tests/fixtures/syntax.exp` of expressir-rs (21,028 B).
Corpus: the 136 `<schema>/<schema>.exp` files (9,131,341 B) under
`iso-10303/schemas/resources`. Binaries: base = origin/main `74bf4f6`
(1.8.34), after = `perf/arena-ratio-1134`. Harness:
`examples/express_arena_probe.rs` (arena bytes per phase, the same
probe the earlier arena round used; committed) plus throwaway
`express_vm_bench` / `express_parity` examples (same grammar build,
parse/normalize timing and canonical content hashes).

## 1. Where the 153x lives (before, 1.8.34)

`syntax.exp`, VM `parse_with_vm` → `memory_usage()` (21,028 B):

| component | bytes | share |
|---|---|---|
| array pool: 168,224 slots × 16 B (`AstNode`) | 2,691,584 | 83.5% |
| hash pool: 21,028 entries × 24 B (`u32` key + `AstNode`) | 504,672 | 15.7% |
| strings (`string_pool` + `string_data`) | 26,280 | 0.8% |
| **total** | **3,222,536 (153.2x)** | |

The walker's raw arena at the same input is 2,144,800 B (102.0x); the
VM stores 123,418 array slots against the 67,540 the live tree
references, and its hash pool is 17,863 entries against 17,093 live.

The VM's store profile on the fixture (store-call counters, `BuildRep`
45,514 executions vs `RepCount` 4,887 iterations; 60,831 tagged arrays;
123,418 slots):

- built array nodes 60,831 (BuildRep 45,514, BuildSeq 11,126, other
  4,191), live 17,130 (seq 10,830, rep 5,194, maybe 1,106);
- stored variants: StringRef (tags) 60,831, InputRef 25,734, Array
  21,541, Hash 17,847, Nil 15,328, Int/Float/Bool 0;
- **~40,627 of the BuildRep arrays are EMPTY** (`[:repetition]` built
  at zero-match repetitions) and almost all dead — the live tree has
  5,194 repetition nodes;
- memo: 227,282 lookups, 124,372 hits, 14,486 success stores (the
  remainder of the dead slots are memoized rule values a failed
  alternative left behind — 24.6% after canonicalization).

## 2. Bound-first

| lever | floor (from the profile) | verdict |
|---|---|---|
| L1 packed 8-byte array slot (hash entry 12 B) | the current caps only: 168,224 × 8 + 21,028 × 12 + 26,280 = 1,624,408 B = **77.3x**; with exact capacity 1,210,193 B = **57.5x** | **build** |
| L2 canonical empty tagged arrays | removes ~41k dead slots → stored 82,300; with the 4×-input seed (same seed bytes as the old 2× 16-byte seed, 672,896 B) the pools need no growth: 672,896 + 252,336 + 26,280 = **951,512 B = 45.2x** | **build** |
| L3 per-frame arena rollback + shrink (previous round) | 2,012,213 B = 96x, but VM parse CPU +10% and post-normalize 241x | rejected (fails "without regressing parse time") |
| L4 compact at the end of `parse_with_vm` | 1,701,112 B = 80.9x raw, but compact costs 2.0-2.7 ms (~15-20% of the 13 ms parse) | rejected |
| L5 normalize-time compaction (post-normalize 234x → ~23x) | `to_parslet_compatible` appends into the caller's arena; compacting there is ~2-3 ms of the ~7 ms normalize and changes the caller contract | not built — remains |

L1 alone cannot pass 50x (live slots at 16 B are 70.9x), and L2 alone
(still 16-byte slots) would be ~84.6x; the two together clear the
target with no parse-time work added — L2 removes store calls and L1
halves the bytes moved per store.

## 3. The changes

`parsanol/src/portable/arena.rs`:

1. **`NodePool`**: the array and hash value pools store one 8-byte
   word per slot — 3-bit tag + 61-bit payload: `Nil`, `Bool`,
   `StringRef` (pool index), `Array`/`Hash` (pool index 32 bits +
   length 29 bits), `InputRef` (offset 32 + length 29), `Int` (signed
   61-bit). The values the payload cannot carry — `f64`s, `Int`s
   outside `[-2^60, 2^60)`, and handles with length ≥ 2^29 — go whole
   into escape side tables, so every `AstNode` the public API can
   express round-trips exactly. The hash pool's key moves to
   `hash_keys: Vec<u32>` beside the value pool (12 B/entry).
2. **Exact round-trip of the public API**: the borrowed `&AstNode`
   accessors (`array_item`, `array_iter`, `hash_item`, `hash_values`)
   materialize a decoded view on first use and every mutation drops it
   (`push`, `set`, length write, offset shift, truncate, clear) — no
   signature changed. `memory_usage()` counts the packed words, the
   side tables and a materialized view.
3. **`for_input` seed**: the array pool seeds at 4× the input in slots
   (8-byte slots: the same bytes the old 2× 16-byte seed allocated) —
   the JSON corpora never grow (unchanged bytes), and the EXPRESS VM's
   ~3.9 slots/byte after canonicalization fits without a growth step.
4. `compact` decodes → rewrites handles → re-encodes into fresh pools
   (old escapes are not carried over).

`parsanol/src/portable/bytecode/vm.rs`:

5. **Canonical empty tagged arrays** (`BytecodeVM::tagged_array`): the
   first empty `[:tag]` node stored per tag index is kept in
   `empty_tagged` and every later empty array reuses its handle; all 13
   tagged-array store sites route through the helper. Non-empty arrays
   store fresh. The canonical node's content is the walker's `[:tag]`
   shape, so the normalized tree (and the raw tree's content) is
   unchanged.

Tests: `arena.rs` — `packed_pool_round_trips_every_node_shape` (all
variants + every escape + hash key alignment), `legacy_borrow_view_rebuilds_after_mutations`
(push/set/length/shift/rollback invalidation), `packed_length_boundary_and_wide_shift`
(the 2^29 boundary and an escaped leaf under a span shift), `compact_keeps_escaped_nodes`;
`vm.rs` — `tagged_array_shares_empty_arrays_per_tag`.

## 4. Interleaved A/B (release)

### 4.1 Arena bytes (21 KB schema, `express_arena_probe`)

| arm | VM raw | VM norm | walker raw | walker norm |
|---|---|---|---|---|
| base (74bf4f6) | 3,222,536 B (153.2x) | 4,920,512 B (234.0x) | 2,144,800 B (102.0x) | 4,205,440 B (200.0x) |
| after | **951,512 B (45.2x)** | **1,892,480 B (90.0x)** | **1,219,568 B (58.0x)** | **2,523,200 B (120.0x)** |

After: array pool 84,112 slots × 8 B = 672,896 B (stored 82,300, no
growth) + hash values 21,028 × 8 = 168,224 + keys 21,028 × 4 = 84,112
+ strings 26,280 = 951,512 B. The VM's stored array slots fall from
123,418 to 82,300 (−41,118, the canonicalized empty repetitions); the
raw tree's live slots fall from 67,540 to 62,061 (compacted probe) as
the live empty repetitions share the canonical node. Normalize adds
only 628 array slots and fits the same 84,112 seed. The walker numbers
are the probe's fresh-arena round (r0); its later rounds carry the
probe's warm string caps (64x).

### 4.2 Parse time (21 KB schema, 30-round invocation × 4 interleaved)

| invocation | base min raw / norm ms | after min raw / norm ms | base user / sys s | after user / sys s |
|---|---|---|---|---|
| 1 | 13.26 / 6.91 | 13.16 / 6.90 | 0.85 / 0.03 | 0.84 / 0.01 |
| 2 | 21.73 / 6.93 | 13.28 / 6.89 | 0.89 / 0.02 | 0.88 / 0.01 |
| 3 | 13.30 / 6.88 | 13.40 / 6.82 | 0.87 / 0.02 | 0.86 / 0.01 |
| 4 | 13.15 / 6.89 | 13.25 / 6.90 | 0.82 / 0.02 | 0.85 / 0.01 |

Mean user CPU 0.858 s vs 0.858 s per 30 rounds (equal); sys time 0.02
vs 0.01 (half the page faults). Best-of raw parse 13.15 vs 13.16 ms,
normalize 6.88 vs 6.82 ms — no regression. (Host load 50-107; the
round-2 base minimum is a load outlier, its user time is ordinary.)

### 4.3 The 136-file SRL corpus (`express_vm_bench`, 1 round × 2)

| arm | arena raw sum | ratio | arena norm sum | ratio | user / sys s |
|---|---|---|---|---|---|
| base | 1,216,555,408 B | 133.2x | 1,350,845,820 B | 147.9x | 4.46 / 0.25 and 4.33 / 0.23 |
| after | **474,362,496 B** | **51.9x** | **550,766,656 B** | **60.3x** | 4.52 / 0.11 and 4.16 / 0.10 |

2.56x less raw arena and 2.45x less normalized arena over the corpus;
user CPU 4.40 s vs 4.34 s (equal), sys time less than half.

## 5. Parity and gates

- **Content parity, 136/136 SRL corpus + the 21 KB fixture**: a
  canonical hash of the parsed tree (walking arrays, hash pairs, string
  values and input slices by content) of raw and `to_parslet_compatible`
  trees — walker and VM, base and after — is identical for every file
  (`raw_same=true norm_same=true` on all 136); no `DIFF`, no parse
  failure on either engine.
- `cargo test -p parsanol --lib` (under `ulimit -v 6291456`): **829
  passed, 0 failed, 1 ignored** (includes the five new tests and the
  packrat-differential battery).
- `cargo fmt --all -- --check`: clean.
- clippy `--all-targets -- -D warnings` with default features and with
  `--no-default-features`, `--features logging`, `--features wasm`:
  clean.
- `cargo check -p parsanol --no-default-features --features wasm`:
  clean. `cargo doc -p parsanol --no-deps --all-features` with
  `RUSTDOCFLAGS=-D warnings`: clean.
- Public API: no signature changed (semver-check clean against
  `origin/main`); additive `AstArena::hash_capacity()` diagnostic.

## 6. What remains

- **Post-normalize 90x** (1,892,480 B): the normalized tree is 23.5x
  compacted (395 array slots, 13,735 hash slots, ~494 KB) — the raw
  tree's slots and normalize's 35k appended hash entries stay in the
  caller's arena. Reclaiming that is a contract question for the
  `to_parslet_compatible` caller (L5 above): a compaction or a fresh
  arena at the ParsedTree boundary costs 2-3 ms unless normalize writes
  only what the normalized tree keeps.
- **Raw dead slots 24.6%** (82,300 stored vs 62,061 live): the memoized
  rule values a failed alternative left behind. A cheap per-frame
  rollback (the rejected lever's guard also skipped whenever any memo
  store happened since the frame) would take raw to ~496 KB = 23.6x;
  the frame-checkpoint cost is what the earlier round could not pay.
- **Walker raw 58x**: the walker's 9,538 interned strings and 80,589
  array slots do not share canonical empty arrays; the same helper in
  the walker's capture materializer is a follow-up.
- Large schemas still grow the pools (2× steps); the corpus ratios
  above include that growth.
