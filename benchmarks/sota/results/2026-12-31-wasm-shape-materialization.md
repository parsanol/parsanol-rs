# The wasm tier's shape materialization (rs#1189, 2026-12-31)

Follow-up to the wasm raw-parse round (rs#1176, receipt
`2026-12-30-wasm-raw-parse.md`). After rs#1176 the wasm shape parse
takes the compiled front door/VM and its per-byte cost is flat, but the
full `PargRuntime.parseShape` lane measured 0.1105 µs/B wall p50
(0.1132 CPU p50) against web-tree-sitter wasm's 0.0619 µs/B (1.78×
behind). The residual was materializing the shaped tree:
`to_parslet_compatible` (~0.037 µs/B native), then a
`serde_json::Value` tree (`ast_to_value`), then JSON text, then the JS
runtime's `JSON.parse` (10–23% of the round trip). The engine-only wasm
binding cost ~0.11 µs/B CPU min; the native VM parse lane is
0.016–0.017 µs/B.

This round closes the materialization term: the shape JSON is written
directly from the shaped AST (no intermediate `Value` tree), the `PSW1`
binary shaped-tree wire is exposed on the wasm binding and encoded
directly from the AST, and `to_parslet_compatible` reads the arena in
place with zero-copy contiguous string joins and reused item buffers.

## Host, versions, inputs

- Host: Apple M1 Max (10 cores), macOS 14.1.1 (Darwin 23.1.0), arm64,
  shared and busy: the 1.8.390 baseline run started at load
  9.46/17.21/56.39; candidate runs started at 43.57/30.89/28.53
  (JSON-default lane) and 38.12/30.31/28.36 (binary-wired lane); the
  focused interleaved A/B ran at 26.40/25.41/26.88. Every wasm session
  interleaves web-tree-sitter A/B, so the same-session ratio is the
  primary comparison; cross-load absolute numbers are disclosed as
  such.
- Wasm session: node v24.24.0, npm 11.21.3, web-tree-sitter 0.27.3,
  tree-sitter-json 0.24.8. Candidate engine: crate 1.8.39 on base commit
  `86a8fb469601a56b986b742a5aa506740342e9de` plus this branch; wasm
  `parsanol_bg.wasm` 4,359,913 B sha256
  `0770b13ee55cedecc5e2e4c51954d2e83b24d96a4ee5a4543222d5792760ada8`
  (rustc 1.94.0 wasm32-unknown-unknown, wasm-bindgen 0.2.130,
  `-zstack-size=8388608`). Baseline: npm 1.8.390 / engine 1.8.39 wasm
  4,324,236 B sha256
  `57d70d5253231f65fd916d423b499958e63813c92a29a55dc770b3a5361bc42e`.
- Inputs: the shared JSON corpus, 447,801 B (doc0 13,290, doc1
  281,181, doc2 1,507, doc3 151,823); artifact `constrain_json.json` /
  `json-artifact.json` (grammar `Json`, entry `main`, 114 atoms).
- Wasm runner: `parsanol-ts` `bench/wasm-headtohead.mjs` full mode
  (interleaved A/B against web-tree-sitter, full-consumption proof per
  document). The binary-wired lane is a scratch `parsanol-ts` runtime
  prototype: `PargRuntimeCore.parseShape` calls the new
  `PargArtifactJs.parseShapeBinary` binding and decodes PSW1 in JS with
  a table-driven decoder; the four corpus documents round-trip
  `JSON.stringify`-identical to the JSON default. That runtime wiring
  is the parsanol-ts ride (next train), not part of this engine PR.
- Native session: the same host, scratch release probes (opt-level 3)
  against the base commit and this branch; baseline and candidate runs
  were repeated back to back at load ~24–26 (per-document minima below
  are the stable repeat, run 2 of 3).

## What changed

- `parsanol/src/parg/shape_json.rs` (new): the shape wire renderers.
  `LineIndex` (rs#1176) and `ast_to_value` moved here;
  `shape_json` / `write_shape_json` emit the shape JSON text straight
  from the shaped AST with the same key order (`preserve_order`), the
  same duplicate-key first-position/last-value behavior (rare duplicate
  hashes fall back to the `Value` serializer for that node), and the
  same `serde_json` string escaping. Unit tests pin the escaping for
  every ASCII byte + U+2028/U+00E9/U+1F600, representative nodes, and a
  duplicate-key hash against `serde_json::to_string`.
- `parsanol/src/parg/suite.rs`: the parse-and-shape core is now
  `parse_shape_tree` (shaped AST + arena + optional spans);
  `parse_shape_parts` renders the `Value` as before,
  `PargArtifact::parse_shape_json` returns the direct JSON text, and
  `PargArtifact::parse_shape_binary` returns the `PSW1` bytes encoded
  directly from the shaped AST. New test: both wires are byte-identical
  to the `Value`-based wire on all four corpus documents and on escape,
  non-ASCII and multi-line inputs.
- `parsanol/src/parg/binary_wire.rs`: `encode_ast` — a direct
  AST→PSW1 encoder reusing the existing per-wire key/string/shape
  tables, emitting the same bytes `encode(&ast_to_value(..))` produces
  (tested byte-for-byte across every value kind, non-ASCII slices,
  float edge cases including NaN/Inf/-0.0, empty containers and a
  duplicate-key hash).
- `parsanol/src/ffi/wasm/mod.rs`: `PargArtifactJs::parseShape` now
  calls `parse_shape_json` (same JSON text, no `Value` tree);
  `parseShapeBinary(entry, input) -> Uint8Array` is the new PSW1 door.
  Tests drive both wire helpers natively under
  `--no-default-features --features wasm` and check the JSON text,
  `PSW1` decode and value tree agree.
- `parsanol/src/portable/parslet_transform.rs`: allocation diet for
  `to_parslet_compatible` (0.037 → 0.009 µs/B native, 4.1×):
  - reads the array/hash pool in place (`array_item_at`,
    `hash_key_index_at`, `hash_pair_indexed_at`) instead of
    `get_array` / `get_hash_items` per node (no per-node `Vec` copy and
    no per-key `String` copy);
  - tag classification compares `&str` (`tag_str` / `tag_class`) instead
    of allocating the tag text; `:maybe` / `:repetition` state is
    carried as a copy-only enum;
  - single-key capture wrapping and repetition rewrapping use the
    already-interned key index (`store_hash_indexed_key`) rather than
    re-interning the key string;
  - `StringJoin` accumulates stringlike parts as offsets/lengths and a
    contiguous input-slice run comes back as one zero-copy `InputRef`
    (the old path copied every slice into `Vec<String>`, concatenated,
    then discarded the text for `intern_string_with_offset`); only a
    non-contiguous run takes a second pass to build one `String`;
  - `TransformScratch` reuses the per-array item vectors across the
    recursion (the 152 KB doc3 raw tree has 21,884 array nodes); the
    scratch is dropped with the transform call;
  - `merge_fold_ruby` merges hash pairs and concatenates arrays in
    place instead of building `get_hash_pairs_indexed`/`get_array`
    temporaries, and contiguous slice+slice merges return the joined
    `InputRef` without building the joined string.
- `parsanol/src/portable/arena.rs`: allocation-free accessors
  `hash_key_index_at` and `hash_pair_indexed_at`.

Parity: the shaped-tree wire is byte-identical before and after —
sha256 of the four corpus shape JSON documents is unchanged
(34,902 / 704,973 / 4,242 / 385,722 B with the same digests); the
library suite (869 tests), the F4 corpus gate (every corpus case
replays identically) and the wasm-feature suite (873 tests) pass;
`clippy -D warnings` passes with and without `--features wasm`.

## Numbers

### Native component breakdown (min µs/B, JSON corpus total)

| lane | before | after |
|---|---:|---:|
| `parse_shape` (`Value` API) | 0.070 | 0.039 |
| parse only (`with_analysis`) | 0.017 | 0.016 |
| `to_parslet_compatible_compact` | 0.037 | 0.009 |
| `serde_json::to_string(Value)` | 0.003 | 0.003 (value path only) |
| `ast_to_value` + worker dispatch (residual) | 0.013 | 0.010 |
| **`PargArtifact::parse_shape_json`** (new) | — | **0.030** |
| **`PargArtifact::parse_shape_binary`** (new) | — | **0.029** |

Per-document native `parse_shape_json` min µs/B: doc0 0.034, doc1
0.029, doc2 0.066, doc3 0.031; `parse_shape_binary`: 0.033, 0.029,
0.068, 0.030 (wires 11,843 / 249,717 / 1,596 / 132,716 B vs JSON
34,902 / 704,973 / 4,242 / 385,722 B). The `Value` API total dropped
0.070 → 0.039 µs/B (1.79×); the direct renderers are 0.030 / 0.029
µs/B (2.3× the baseline shape total). Shape materialization is now
~0.014 µs/B (transform 0.009 + renderer ~0.005) against a 0.016 µs/B
parse — the transform is no longer the majority term.

### Wasm full `wasm-headtohead.mjs` (µs/B, JSON corpus total)

| lane (wasm) | wall p50 | wall min | CPU p50 | CPU min | load |
|---|---:|---:|---:|---:|---|
| 1.8.390 baseline `PargRuntime.parseShape` (JSON text + `JSON.parse`) | 0.1105 | 0.1068 | 0.1132 | 0.1085 | 9.46 |
| candidate, JSON default (`parseShape` direct AST→JSON) | 0.0625 | 0.0598 | 0.0671 | 0.0604 | 43.57 |
| candidate, binary-wired runtime prototype (`parseShapeBinary` + JS PSW1 decode) | 0.0524 | 0.0512 | 0.0542 | 0.0521 | 38.12 |
| web-tree-sitter 0.27.3 wasm (same session as JSON default) | 0.0657 | 0.0652 | 0.0661 | 0.0650 | 43.57 |
| web-tree-sitter 0.27.3 wasm (same session as binary-wired) | 0.0614 | 0.0600 | 0.0615 | 0.0600 | 38.12 |

Same-session ratios against web-tree-sitter wasm: JSON default 0.95×
wall p50 / 0.92× wall min / 1.02× CPU p50 / 0.93× CPU min;
binary-wired 0.85× wall p50 / 0.85× wall min / 0.88× CPU p50 / 0.87×
CPU min. Across runs (baseline host quieter, so this is conservative
for the candidate): JSON default 1.77× faster wall p50 / 1.69× CPU
p50; binary-wired 2.11× faster wall p50 / 2.09× CPU p50.

Per-document wall p50 µs/B (final candidate, binary-wired lane, load
38.12): doc0 0.0598, doc1 0.0518, doc2 0.0918, doc3 0.0525; JSON
default lane: 0.0654, 0.0633, 0.0880, 0.0606. Tree-sitter's
same-session values: 0.0651 / 0.0606 / 0.0734 / 0.0623 (binary-wired
session). The per-byte cost stays flat from 151 KB to 281 KB; the
1.5 KB document remains fixed-cost bound (0.0918 vs tree-sitter
0.0734; ~28 µs absolute gap).

Raw-binding split, JSON default lane (load 43.57): doc0 runtime wall
p50 918.4 µs vs binding JSON text 751.9 µs — JS `JSON.parse` 166.5 µs
(18.1% of runtime; 16.6% of min); doc3 runtime 9,376.5 µs vs binding
7,508.9 µs — `JSON.parse` 1,867.6 µs (19.9% p50; 19.1% of min).

Focused interleaved A/B, same process, pooled build (load 26.40; min
CPU µs/B total): raw binding JSON text 0.0482; `JSON.parse` on top
adds 0.0135 → 0.0617; raw binding binary 0.0472; JS PSW1 decode on top
adds 0.0068 → 0.0540. The direct binary encoder costs the same as the
direct JSON writer in the binding (0.0472 vs 0.0482 min, within noise),
and the JS PSW1 decoder is ~half the cost of `JSON.parse` (doc3
1,060 µs vs 2,023 µs), which is the binary-wired lane's ~12% total
win (doc3 JSON text+parse 9,392 µs vs binary+decode 8,182 µs min CPU;
doc1 17,142 vs 15,035; doc0 961 vs 850; doc2 121 vs 120).

Engine-only wasm binding cost is now ~0.047–0.048 µs/B CPU min
(0.0482 JSON text / 0.0472 binary; was ~0.11–0.12 after rs#1176),
against a native direct shape render of 0.030 µs/B — the ~1.6×
wasm/native ratio is the wasm codegen/allocator factor, not an extra
materialization step.

### Verdict

The shape-materialization residual is closed on the engine side:

- Direct AST→JSON removes the `serde_json::Value` tree from the wasm
  binding's `parseShape` without changing a byte of the wire. The
  default lane is now at parity or ahead of web-tree-sitter wasm in the
  same session (0.95× wall p50, 0.92× wall min).
- Direct AST→PSW1 + the wasm `parseShapeBinary` door gives JS consumers
  a 2.8× smaller wire that decodes to the identical tree; with the
  scratch runtime prototype's JS decoder the lane is 0.85×
  web-tree-sitter wall p50 (2.1× the 1.8.390 baseline). Wiring
  `PargRuntime.parseShape` to it is the parsanol-ts ride for the next
  train (the prototype and the parity check are in this round's
  scratch notes, not in the engine PR).
- The transform allocation diet cut `to_parslet_compatible` 4.1×
  (0.037 → 0.009 µs/B native) with byte-identical shaped trees across
  the corpus and the F4 corpus gate.

Residual, named: the remaining shape cost is 0.016 µs/B engine parse +
0.009 transform + ~0.005 direct renderer natively (wasm ~1.6× that);
the parser itself is now the largest term. The fixed per-call overhead
on the 1.5 KB doc2 (0.0918 vs tree-sitter 0.0734 wall p50) is the only
remaining size-class gap; no further parsanol-rs materialization
follow-up is opened — the open item is the parsanol-ts binary-wire
wiring of `parseShape`.
