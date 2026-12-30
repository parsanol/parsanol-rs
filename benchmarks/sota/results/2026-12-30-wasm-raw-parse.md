# The wasm tier's raw shape parse (rs#1176, 2026-12-30)

Profile and fix of the wasm raw-parse gap reported by the parsanol-ts
wasm receipt (`parsanol-ts#185` / PR `#186`): `PargRuntime.parseShape`
read 2.534 µs/B CPU p50 against web-tree-sitter wasm's 0.0678 µs/B,
and its per-byte cost grew ~8.7× from the 13 KB to the 281 KB JSON
document. The artifact shape lane was not reaching the engine's
compiled front door/VM, and its shape renderer was quadratic in document
size.

## Host, versions, inputs

- Host: Apple M1 Max (10 cores), macOS 14.1.1 (Darwin 23.1.0), arm64.
- Wasm session: node v24.24.0, npm 11.21.3; candidate engine crate
  1.8.38, commit `23d990044313403b6c0319134f9de74c013430e3`; wasm
  `parsanol_bg.wasm` 4,256,914 B sha256
  `50efd8ab1e4e38b0a743763dccbab5b555c41703917428f5b868eb88ad1cbd8e`
  (candidate recipe: rust 1.94.0 wasm32-unknown-unknown, wasm-bindgen
  0.2.130, `-zstack-size=8388608`). Before numbers are the 1.8.36
  receipt (`parsanol-ts` `benchmarks/2026-12-30-wasm-receipts-vs-web-tree-sitter.md`,
  wasm 4,205,541 B) on the same host, load 110–160; this session ran at
  load 77.6 starting, 74–77 after raw.
- Native session: the same host, scratch release bins (opt-level 3,
  codegen-units 16) built against `origin/main` `c51599f` (before) and
  the candidate commit `23d9900` (after), load ~72–91 recorded per run.
- Inputs: the shared JSON corpus, 447,801 B — doc0.json 13,290,
  doc1.json 281,181, doc2.json 1,507, doc3.json 151,823 (sha256
  `69c6abb5…`, `c73531b2…`, `99fa4bbb…`, `10c81183…`); artifact
  `json-artifact.json` / `constrain_json.json` (grammar `Json`, entry
  `main`, 114 atoms).
- Wasm runner: `parsanol-ts` `bench/wasm-headtohead.mjs` (full mode,
  interleaved A/B against web-tree-sitter 0.27.3 + tree-sitter-json
  0.24.8, full-consumption proof per document). Native runner: the
  scratch `PargArtifact::parse_shape` + `with_analysis` lane probe.

## Profile: where the ~2.5 µs/B went

1. **The artifact shape lane never reached the VM / compiled front
   door.** `PargArtifact::parse_shape` builds its parser with
   `PortableParser::with_analysis`, which set `vm_front_door:
   shared.is_none()` — the artifact lane (and therefore the wasm
   binding `PargArtifactJs::parse_shape` and the C ABI `parseShape`
   door) was deliberately left on the tree-walker. The front-door code
   *is* compiled into the `wasm` feature build (the module is not
   feature-gated); it simply was never invoked. On the native probe the
   same artifact-lane parse measured 0.117 µs/B walker-only (min over
   the corpus) against 0.017 µs/B once the front door is armed (the VM
   lane; ~6.9× on the engine step).
2. **The shape renderer was O(n²) in document size.** Every
   `InputRef` leaf rendered its slice object through
   `ast_to_value`'s `line_column(input, offset)`, which scanned
   `input[..offset]` (`matches('\n').count()` + last-line character
   count) — O(offset) per leaf. On the JSON corpus the shaped tree
   carries 463 / 9,893 / 64 / 5,588 `InputRef` leaves on
   doc0 / doc1 / doc2 / doc3, whose offsets sum to 3,033,137 B /
   1,396,694,674 B (1.40 GB) / 41,424 B / 429,307,939 B. That scan is
   the per-document growth: at the wasm scan speed (~1.6 GB/s) doc1's
   1.40 GB is ~870 ms, matching its measured 871.6 ms CPU p50 almost
   exactly; doc3's 429 MB is ~268 ms against a 257.9 ms measurement.
   The native pre-fix probe showed the same term: doc1's
   `ast_to_value` alone took 17.2 µs/B against 0.086 µs/B for the
   parse.
3. **Not the wasm bridge, arena, or codegen.** The raw-binding split
   (`PargArtifactJs.parseShape` JSON text vs `PargRuntime.parseShape`
   with `JSON.parse`) bounded JS `JSON.parse` at ≤11% on doc0 and noise
   on doc3 in the 1.8.36 receipt, and it remains 10–23% after the fix
   (below). Arena allocation measured 0.6–7.6 µs per document across
   the corpus (negligible next to the scan). Once the VM is armed, the
   wasm/native per-byte ratio on the full shape pipeline is ~1.5×
   (normal wasm-vs-native), not the 40–120× quoted in the issue — that
   figure compared the full shape materialization against raw AST
   lanes, not equivalent work.
4. **Two bugs surfaced as soon as the VM was reached.**
   - `BytecodeVM::new` called `std::time::Instant::now()`, which panics
     on `wasm32-unknown-unknown`; the first VM parse in the wasm tier
     trapped (`RuntimeError: unreachable` in `BytecodeVM::new`). Fixed
     with a `VmClock` that reads `js_sys::Date::now()` on wasm.
   - The VM's raw tree and the walker's raw tree transformed
     differently for duplicate capture labels: `AstArena::store_hash`
     did not register newly pooled keys in `string_hash`, so the
     walker gave each capture of `string` its own pool index while the
     VM's interned keys compared equal; `flatten_sequence`'s
     duplicate-key → repetition-array heuristic then read a JSON
     member's key and value (both labelled `string`) as a repetition
     array under the VM. Keys are now interned canonically and a flat
     sequence of sibling hashes merges last-wins (Ruby
     `CanFlatten#merge_fold`, verified against Parslet 2.0.0). The
     wire stays byte-identical: corpus wire lengths are unchanged
     (34,902 / 704,973 / 4,242 / 385,722 B) and a new test compares the
     VM and walker wires on the JSON artifact.

## What changed

- `parsanol/src/portable/parser/mod.rs`: `with_analysis` arms the
  compiled front door (`vm_front_door: true`) and takes the placeholder
  memo cache when the program is cached; `use_walker_only` keeps the
  recovery-span and failure-rule-path lanes on the walker.
- `parsanol/src/parg/suite.rs`: one `LineIndex` per rendered tree
  (newline positions + UTF-8 continuation bytes for non-ASCII) makes
  slice line/column O(log n) with identical wire values; recovery
  capture rendering uses the same index.
- `parsanol/src/portable/bytecode/vm.rs`: wasm-safe `VmClock`.
- `parsanol/src/portable/arena.rs`: `store_hash` interns keys through
  `intern_key` (registers new keys in `string_hash`).
- `parsanol/src/portable/parslet_transform.rs`: sibling hashes in a
  plain sequence merge last-wins; the duplicate-key repetition
  heuristic is removed (repetitions are tagged `:repetition` or fold
  through arrays).
- Tests: line-index equivalence at every char boundary + wire slice
  values; VM/walker shape-wire parity on the JSON artifact (including
  duplicate-label member); `with_analysis` front-door eligibility;
  canonical key index; duplicate-label last-wins merge.

## Numbers

### Native artifact lane (`parse_shape`, JSON corpus, min over reps)

| doc | bytes | before min µs/B | after min µs/B | after parse-only min µs/B | after transform min µs/B |
|---|---:|---:|---:|---:|---:|
| doc0 | 13,290 | 0.310 | 0.077 | 0.018 | 0.042 |
| doc1 | 281,181 | 8.437 | 0.087 | 0.017 | 0.040 |
| doc2 | 1,507 | 0.265 | 0.107 | 0.024 | 0.051 |
| doc3 | 151,823 | 4.151 | 0.077 | 0.017 | 0.041 |
| **total** | 447,801 | **6.715** | **0.084** | **0.017** | **0.040** |

Before run: 21:39, load 74.83/78.61/76.60; after run: load 91.16/81.49/77.49.
A repeat after run at load 71.74/77.82/76.34 read 0.089 µs/B min; a
pre-rebase run of the same fix read 0.075 µs/B min / 0.076 p50 at load
~72. Native `parse_shape` dispatches through the reusable parser
worker, so per-call scheduling shows in the min across reps; the
engine-only lane (`with_analysis` parse) is stable at 0.017 µs/B.
Total speedup on this harness: **~75–90×** (6.715 → 0.075–0.089 µs/B);
parse-only lane **6.9×** (0.117 → 0.017); the document-size growth is
gone (after per-doc min 0.077–0.107 vs before 0.265–8.437).

### Wasm (`PargRuntime.parseShape`, full `wasm-headtohead.mjs`)

| doc | bytes | before CPU p50 µs/B | after CPU p50 µs/B | after CPU min µs/B | after wall min µs/B | tree-sitter CPU p50 µs/B |
|---|---:|---:|---:|---:|---:|---:|
| doc2 | 1,507 | 0.399 | 0.215 | 0.152 | 0.149 | 0.085 |
| doc0 | 13,290 | 0.356 | 0.141 | 0.122 | 0.123 | 0.066 |
| doc3 | 151,823 | 1.699 | 0.134 | 0.129 | 0.117 | 0.076 |
| doc1 | 281,181 | 3.100 | 0.127 | 0.122 | 0.127 | 0.073 |
| **total** | 447,801 | **2.534** (min 2.460) | **0.130** | **0.125** | **0.124** | **0.0736** |

Before absolute CPU p50 (min): doc2 602 µs (450), doc0 4.73 ms (4.34),
doc3 257.9 ms (241.0), doc1 871.6 ms (855.7), total 1.135 s (1.102 s).
After absolute CPU p50 (min): doc2 324 µs (229), doc0 1.874 ms
(1.622), doc3 20.39 ms (19.613), doc1 35.582 ms (34.436), total
58.17 ms (55.90 ms). **19.5× faster CPU p50 (19.7× min)**, and the
per-byte cost is flat across document sizes (doc1/doc0 CPU min
0.122/0.122 vs 3.043/0.327 = 9.3× before).

Raw-binding split after: doc0 runtime CPU p50 1.808 ms (min 1.617) vs
binding 1.474 ms (min 1.459) — JS `JSON.parse` ~18.5% p50 / ~9.8% min;
doc3 runtime 24.163 ms (min 20.536) vs binding 18.547 ms (min 18.165)
— ~23.2% p50 / ~11.5% min (p50 on doc3 carries host descheduling: wall
p50 32.5 ms vs 17.8 ms min; tree-sitter's wall p50 was also inflated).

### Verdict

The wasm parse path now reaches the engine's compiled front door/VM
and the document-size scaling is eliminated: 2.534 → 0.130 µs/B CPU
p50 (19.5×; per-document growth 8.7× → ~1.0×). Against web-tree-sitter
wasm the lane is **1.76× slower** (0.130 vs 0.0736 CPU p50) rather
than 37×. The residual is not the engine parse: the native VM parse
lane is 0.017 µs/B and the engine-only wasm binding (shape JSON text,
which still materializes `to_parslet_compatible` + `serde_json::Value`
+ JSON string) is ~0.11–0.12 µs/B CPU min on doc0/doc3, with JS
`JSON.parse` adding 10–23%. That is the shape-materialization contract
(full value tree vs tree-sitter's lazy `Tree` handle); named follow-up:
[parsanol-rs#1189](https://github.com/parsanol/parsanol-rs/issues/1189) —
emit the PSW1 binary shaped-tree wire from the wasm binding (the engine
already carries it with the rs#1172 C ABI doors `parsanol_parg_parse_binary`
/ `parsanol_parg_parse_prepared_binary`, released 1.8.38), stream the
shape JSON directly from the AST (skip the intermediate `Value`), and
diet the `to_parslet_compatible` allocations (0.040 µs/B native, ~half
of the post-fix native shape total).
