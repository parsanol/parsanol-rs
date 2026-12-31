# The wasm tier's small-document fixed overhead and cold start (rs#1209, 2026-12-31)

Follow-up to the shape-materialization round (rs#1189, receipt
`2026-12-31-wasm-shape-materialization.md`). After rs#1189 the released
npm `parsanol` 1.8.400 (engine 1.8.40, PSW1 binary lane) led the wasm
field on doc0/doc1/doc3 (0.0521 vs 0.0610 µs/B wall p50 overall) but
trailed on the 1.5 KB doc2 (0.0861 vs 0.0711 µs/B wall p50, 129.7 vs
107.1 µs) and cold start (ready p50 21.55 ms vs 9.17 ms).

This round attacks the two terms:

- **Per-call fixed cost (doc2)**: the engine's per-parse fixed work —
  the two per-parse grammar hashes (construction check + front-door key),
  the line-index scan, the per-call arena capacities, and the `&str`
  wasm ABI copy — and the JS runtime's PSW1 decoder.
- **Cold start**: the lazily compiled code and materialized metadata on
  the first packed load and first parse — the `rmp_serde` Value decoder
  monomorphization, the grammar `Value` tree + clone + regex-syntax
  class decode, the `smallEnvelopeJson` materialization of the
  `lint`/`source`/`docs`/`tests` blocks, the eager schema parse, and the
  static `node:crypto` import.

## Host, versions, inputs

- Host: Apple M1 Max (10 cores), macOS 14.1.1 (Darwin 23.1.0), arm64,
  **heavily shared during this capture**: load average at capture start
  `96.38 101.97 113.58`; the interleaved micro-comparisons ran at load
  80–140. Every wasm measurement is either interleaved A/B in one
  process (baseline and candidate side by side) or same-session against
  web-tree-sitter; absolute wall p50s under this load are disclosed as
  inflated (spikes are host descheduling, visible as wall≫CPU on the
  large docs), and the baseline cross-check is the quiet-host 1.8.400
  receipt (`parsanol-ts` `benchmarks/2026-12-31-wasm-shape-binary-1-8-40.md`,
  load 18.9–19.7).
- Wasm session: node v24.24.0, npm 11.21.3, web-tree-sitter 0.27.3,
  tree-sitter-json 0.24.8. Candidate engine: crate 1.8.41 on base commit
  `f50ecf98a041237662ad90ffee360070c1cacac7` plus the rs#1209 branch;
  wasm candidate build `parsanol_bg.wasm` 4,382,844 B sha256
  `d293f8b56f90ced8c2c458ab8fa6479db70450bd4238e41fe5540e0ced084365`
  (rustc 1.98.0 wasm32-unknown-unknown — the bindgen output is byte-identical
  under rustc 1.94.0, the release recipe's toolchain — wasm-bindgen 0.2.130,
  `-zstack-size=8388608`, the `parsanol-ts` `scripts/build-wasm-candidate.py`
  staging recipe: `wasm` feature, `serde_json` `preserve_order` +
  `arbitrary_precision`). Baseline: released npm `parsanol` 1.8.400
  (engine 1.8.40) wasm 4,337,581 B sha256
  `0125cedd15c47ef459f994b5d511a302fde427d57d82a5e52e51d4532c8cedd1`.
- Inputs: the shared JSON corpus, 447,801 B (doc0 13,290, doc1 281,181,
  doc2 1,507, doc3 151,823); artifact `test/fixtures/constrain_json.json`
  packed by `PargRuntime.pack` to `.pargc` 12,795 B.
- Runner: `parsanol-ts` `bench/wasm-headtohead.mjs` (full mode,
  interleaved A/B against web-tree-sitter) on a scratch copy of the
  `parsanol-ts` worktree whose `dist/` carries the rs#1209 TS changes
  and whose `vendor/` carries this branch's candidate wasm. Structured
  capture JSON: `capture-wasm-small-cand.json` (scratch, not committed;
  the tables below are transcribed from it and the interleaved runs).

## What changed (engine, this branch)

- `parsanol/src/parg/msgpack.rs` (new): compact direct MessagePack
  reader for the packed artifact's index and body blocks, replacing
  `rmp_serde::from_slice::<Value>` on the load path (rmp-serde decode
  monomorphizations left the wasm load body); `packed::unpack` and
  `decode_block` use it and extract the index fields directly.
  The same module adds `deserialize::<T>` — a MessagePack serde
  deserializer that feeds `Grammar::deserialize` straight from the
  stored grammar block bytes (both native plain-integer and wasm
  arbitrary-precision `{"$serde_json::private::Number": "<digits>"}`
  number spellings), so a packed first parse no longer materializes a
  `serde_json::Value` tree (per-map `IndexMap`, per-number maps) nor
  clones it; a grammar that spells `StateMatchAscii` still takes the
  owned-tree rewrite path (`decode_grammar`, `PackedBodies::field_bytes`).
- `parsanol/src/parg/mod.rs`, `portable/parser/mod.rs`,
  `portable/parser/vm_front_door.rs`: `GrammarFacts` (front-door
  fingerprint, static verdict, defer/host-callback/lazy-rep flags) is
  computed once per decoded entry (`DecodedEntry.facts`) and handed to
  `PortableParser::with_analysis_and_facts`; the VM front door takes the
  precomputed key (`run_vm_front_door_with`, `cached_program_ready_with`,
  `warm_vm_program_with`) instead of hashing the grammar twice per parse.
- `parsanol/src/portable/char_class.rs`: `CharRanges::from_pattern`
  parses simple character classes directly (literals, ranges, the
  `\x`/`\u`/`\U` escapes, negation with the surrogate-gap complement)
  and skips regex-syntax for `(?i:literal)` atoms, so
  `ParserAnalysis::compute` no longer compiles regex-syntax on the first
  parse of a class-only grammar; a differential test pins agreement
  with the HIR path across ~55 patterns.
- `parsanol/src/portable/parser_analysis.rs`: `dependence_closure_until`
  short-circuits on an empty seed set and its big body moved into the
  non-generic `dependence_closure_expand`.
- `parsanol/src/parg/shape_json.rs`: `LineIndex::new` scans newlines
  8 bytes at a time (SWAR) for ASCII input.
- `parsanol/src/parg/binary_wire.rs`: the encoder caches an input-ref
  node's shape index instead of resolving it per leaf.
- `parsanol/src/portable/arena.rs`, `parg/suite.rs`: the arena's
  `string_hash`/`leaf_pos` use `ahash::AHashMap` (the u64 hash key was
  re-hashed by SipHash on every string intern); the shape arena's
  capacity floor drops 64 KiB → 4 KiB (doc2.json uses 1,035 array slots,
  the old floor seeded a 2 MiB array pool per small parse; both pools
  grow on demand).
- `parsanol/src/parg/suite.rs` + `ffi/wasm/mod.rs`: new
  `parse_shape_binary_utf8` / wasm `parseShapeBinaryUtf8` (the JS
  runtime encodes the input once with `TextEncoder` and passes `&[u8]`,
  replacing wasm-bindgen's per-char JS copy loop of the `&str` ABI;
  invalid UTF-8 is refused), `runtimeEnvelopeJson` (the construction
  members without the lazy metadata blocks, so a packed load never
  materializes `lint`/`source`/`docs`/`tests`), and `sourceText` (the
  lazy `source` read).

## Axis 1 — raw parse throughput (µs/byte)

Full `wasm-headtohead.mjs` capture, load 96–114. Wall p50s on doc1 and
doc3 are host-spiked (wall≫CPU); the CPU columns and the doc0/doc2 rows
are the stable reading:

| doc | bytes | reps | parsanol wall min / p50 | tree-sitter wall min / p50 | parsanol CPU min / p50 | tree-sitter CPU min / p50 |
|---|---:|---:|---:|---:|---:|---:|
| doc2.json | 1,507 | 31 | **99.7 / 106.8 µs** (0.0662 / **0.0709 µs/B**) | 102.1 / 106.9 µs (0.0678 / 0.0709) | 100 / 122 | 104 / 110 |
| doc0.json | 13,290 | 15 | **658.0 / 677.5 µs** (0.0495 / **0.0510 µs/B**) | 828.4 / 843.5 µs (0.0623 / 0.0635) | 659 / 679 | 830 / 845 |
| doc3.json | 151,823 | 5 | 7,275 µs min (0.0479) | 9,657 µs min (0.0636) | **7,586 / 11,024** (0.0500 / 0.0726) | 10,131 / 10,323 (0.0667 / 0.0680) |
| doc1.json | 281,181 | 3 | wall host-spiked | wall host-spiked | **15,636 / 18,775** (0.0556 / 0.0668) | 17,182 / 17,604 (0.0611 / 0.0626) |

- **doc2 acceptance: met.** `PargRuntime.parseShape` wall p50 **0.0709 µs/B**
  (106.8 µs), ≤ 0.075 (and at parity with web-tree-sitter's 0.0709 on
  this host); the released 1.8.400 was 0.0861 (129.7 µs, 1.21× behind).
- doc0 p50 0.0510 vs 0.0635 (0.80×); doc1 CPU min 0.0556 vs 0.0611
  (0.91×); doc3 CPU min 0.0500 vs 0.0667 (0.75×). The released lead on
  doc0/doc1/doc3 holds: overall CPU min 0.0536 vs 0.0631 µs/B.
- Same-process interleaved A/B against the released 1.8.400 vendor
  (N = 80, load 80–130), the load-independent reading:
  `PargRuntime.parseShape(doc2)` wall min **104.6 µs (p10 108.7)** vs
  baseline 118.9 (122.7); `parseShapeBinaryUtf8` (engine) 87.3 µs vs
  baseline `parseShapeBinary` 96.4; `parseShape(doc0)` 671.7 vs 739.9.
  The per-call split on doc2: engine 87.3 µs (byte door; the string
  door 92.4), JS PSW1 decode 15.0 µs (down from 18.4: iterative walk
  with pooled single-class frames and a short-ASCII string fast path —
  `parsanol-ts` PR), UTF-8 encode + glue ~2 µs.

## Axis 2 — artifact and grammar load

Full capture, load 96–114 (n = 31 warm, n = 7 cold; `loadPacked` and
`loadPacked + first parse { }` are the acceptance rows):

| lane | wall min | wall p50 | CPU min / p50 |
|---|---:|---:|---:|
| parsanol packed bytes (`new PargRuntime(pargc)`) | 76.6 µs | 79.8 µs | 78 / 84 µs |
| parsanol packed file (`PargRuntime.loadPacked`) | 90.0 µs | 101.4 µs | 92 / 129 µs |
| parsanol JSON text (`new PargRuntime(json)`) | 166.7 µs | 177.8 µs | 170 / 260 µs |
| **parsanol `loadPacked` + first parse `{ }` (grammar decode included)** | **142.2 µs** | **153.0 µs** | 142 / 248 µs |
| web-tree-sitter `Language.load(path)` | 390.0 µs | 948.9 µs | 418 / 653 µs |
| web-tree-sitter `Language.load(bytes)` | 206.6 µs | 524.7 µs | 206 / 334 µs |
| web-tree-sitter `Language.load(path)` + parser + first parse `{ }` | 552.6 µs | 1.62 ms | 385 / 774 µs |

- **Warm acceptance met**: `loadPacked` + first parse `{ }` **153.0 µs p50**
  (min 142.2) ≤ 168 µs (released 1.8.400: 274.3 µs p50 / 262.8 min);
  `loadPacked` 90.0 min / 101.4 p50 stays under `Language.load(path)`'s
  186.8 p50 (quiet 1.8.400 receipt) and `load(bytes)`'s 80.0 µs equal
  class here. Same-process A/B vs the released vendor: `loadPacked`
  min 91.9 vs 154.2 µs; `loadPacked + parse { }` min 150.2 vs 327.0 µs
  (in the focused warm series: 133.9 vs 319.6 µs).
- Where the win comes from (same-process decomposition, µs min,
  baseline → candidate): `fromBytes` 48.5 → 53.5 (msgpack reader
  replaces rmp-serde; same class), envelope + JSON.parse 58.6 → 6.5
  (`runtimeEnvelopeJson` instead of `smallEnvelopeJson` + its metadata
  blocks), schema parse 20.2 → lazy (0 on the load path), constructor
  127.2 → 61.1 delivered, first parse after construction 166.2 → 48.8
  (direct MessagePack → `Grammar` deserialization replaced the
  `Value` tree + clone + regex-syntax class decode).
- `PargRuntime.pack` (JSON → `.pargc`): min 505 µs, p50 1.00 ms (host
  noisy; informational).

## Axis 3 — cold start

Full capture, load 96–114 (n = 7). Both engines are inflated by the
shared host — web-tree-sitter's ready min is 22.39 ms here against
8.69 ms on the quiet 1.8.400 receipt (2.6×), so absolute ms are not
comparable to the quiet baseline; phase ratios are:

| phase (min) | parsanol cand | web-tree-sitter | released 1.8.400 (quiet, p50) |
|---|---:|---:|---:|
| import | 1.51 ms | 2.68 ms | 1.20 ms |
| runtime init (wasm compile+instantiate) | 9.58 ms | 4.65 ms | 5.51 ms |
| artifact / grammar load | 3.26 ms | 4.09 ms | 5.45 ms |
| first parse | 7.60 ms | 1.90 ms | 9.15 ms |
| **ready** | **26.22 ms min / 73.91 p50** | 22.39 min / 34.33 p50 | 20.42 min / 21.55 p50 |

Interleaved cold children on one session (candidate, released 1.8.400,
web-tree-sitter; N = 6 each, load ~137, wall ms min):

| engine | ready | import | init | load | first_parse |
|---|---:|---:|---:|---:|---:|
| candidate | **28.24** | 2.07 | 10.90 | **3.16** | **6.83** |
| released 1.8.400 | 43.80 | 1.47 | 10.93 | 5.68 | 17.48 |
| web-tree-sitter | 13.27 | 2.76 | 4.85 | — | — |

Candidate ÷ released-1.8.400 ready min **0.645×** (load 0.56×, first
parse 0.39×, init 1.00×). Scaling the quiet-host 1.8.400 split
(1.20 + 5.51 + 5.45 + 9.15 = 21.31 ms) by the phase ratios gives a
quiet-host candidate estimate of roughly **14–15 ms**: import ~0.4 ms,
init ~5.5 ms (unchanged — proportional to the module's 3.42 MB code
section), load ~3.1 ms, first parse ~4–6 ms.

**Cold ready ≤ 12 ms is not demonstrated.** On the shared host the
official capture cannot resolve the target (parsanol min 26.22 vs
tree-sitter min 22.39, both ~2.5× their quiet values); the
phase-ratio estimate lands at ~14–15 ms, ~30% below the 21.55 ms
baseline but above 12 ms. The two remaining terms are structural:

- **runtime init ~5.5 ms quiet** is V8 validating the 4.38 MB module's
  3.42 MB code section (lazy compilation is on; ~290 functions are
  Liftoff-compiled on first use instead). An LTO experiment — rebuilding
  the candidate with the engine workspace's release profile (`lto=true`,
  `codegen-units=1`, deps `opt-level="s"`) — shrank the wasm to
  3,819,296 B (code 2.97 MB) and cut cold CPU only 2.5% while
  regressing warm `loadPacked + parse { }` by ~12 µs (141.2 vs 129.5 µs
  min, interleaved N = 80) and raw doc2 by ~3 µs; rejected.
- **first parse ~4–6 ms quiet** is Liftoff compiling 179 KiB of
  lazily-compiled body (172 functions: the JSON grammar's non-VM
  just-parsed walker path ~60 KiB, `to_parslet_compatible_in` 20 KiB,
  `core::hash::Hash::hash_slice` 8 KiB for the grammar fingerprint,
  arena 11 KiB, binary wire 9 KiB, …). Trimming that further is
  outlining/lazy-splitting work in the walker and transform, not a
  wasm-binding change.

## Scope note

The candidate was measured before the rs#1208 wasm-session bindings
(`PargArtifactJs.openSession`, `PargSessionJs`) merged to main; they add
code to the same module (module validation is proportional to code
size), so the release ride should re-capture the cold rows on the
combined build.

## Verification

- `cargo fmt --all -- --check` clean.
- `cargo clippy --all-targets --no-default-features --features wasm -- -D warnings` clean.
- `cargo test --no-default-features --features wasm --lib` pass (895 tests).
- `cargo test -p parsanol --no-default-features --test parg_compatibility` pass.
- `cargo clippy --all-targets -- -D warnings`, `--no-default-features`,
  `--no-default-features --features logging`: clean.
- `cargo test --no-default-features`: pass.
- `cargo semver-checks --baseline-rev origin/main -p parsanol`: no
  breaking findings (additive API: `PargArtifact::parse_shape_binary_utf8`,
  wasm `parseShapeBinaryUtf8`, `runtimeEnvelopeJson`, `sourceText`).

## Residuals

- Cold ready: ~14–15 ms estimated quiet vs the 12 ms target; the
  structural terms are wasm-module validation (~5.5 ms for the current
  build recipe) and the walker/transform lazy-compile body (~179 KiB).
- doc2 p50 meets 0.075 µs/B under the interleaved same-session
  comparison (0.0709, at parity with web-tree-sitter); the large-doc
  absolute wall p50 rows need a quiet-host re-capture at release.
- The JS runtime changes (UTF-8 byte door, runtime envelope, lazy
  source, lazy schema, lazy `node:crypto`, unified PSW1 decoder) ride
  in the `parsanol-ts` PR; the vendor wasm refresh happens at the
  release ride.
