# The wasm tier's edit-aware parse session (rs#1208, 2026-12-31)

Follow-up to the shape-materialization round (rs#1189, receipt
`2026-12-31-wasm-shape-materialization.md`) and the small-document and
cold-start round (rs#1209, receipt `2026-12-31-wasm-small-doc-cold-start.md`).
The wasm binding exposed no incremental entry point: `PargRuntime`'s only
per-keystroke answer was a full re-parse (doc0 p50 760 µs, doc3 p50
7.92 ms in the 1.8.390 receipt), while web-tree-sitter wasm's incremental
step measured 39.3 µs / 177.8 µs on the quiet 1.8.390 host. The native
keystroke lane (docs/BENCHMARKS.md, same-host 2026-12-31: doc0 7.5 µs,
doc3 12.6 µs p50) was accepted-only at the engine level.

This round exposes an edit-aware parse session through the wasm binding,
additively:

- `PargArtifactJs.openSession(entry)` -> `PargSessionJs`:
  `edit(offset, deleteLen, insert)` replaces a UTF-16 span (JavaScript
  string coordinates) and re-parses incrementally; `parseShape()` /
  `parseShapeBinary()` return the same shaped tree / PSW1 wire a fresh
  parse of the session text returns; `stats()` reports the session
  counters.
- **Engine**: the session drives the retained walker keystroke lane
  (`IncrementalParser::parse_with_edit_retained`: the token-width
  fast-path splice on the JSON corpus, the deep splice elsewhere; a cold
  `parse_retained` seeds). Shape materialization adopts the retained raw
  tree into a scratch `AstArena` (`AstArena::adopt_node`) and normalizes
  there (`to_parslet_compatible_compact`), so rendering a shape never
  writes to the incremental session's arena (no pool growth, no generation
  bump). Entries with an ascii-state-match policy keep the artifact's own
  parse path (`stats().mode == "fallback"`).
- **Rejected lane**: the bytecode-VM `VmSession` (rs#1155). Its per-edit
  memo translation is O(carried entries); on the candidate wasm it read
  edit p50 131.8 µs on doc0 (2,356 entries) and 1,234.5 µs on doc3
  (26,644 entries) — 3.4× / 6.9× over the box below. The retained walker
  session already carried the keystroke lane natively.
- **Wasm-safe clock**: the retained session's diagnostic and
  compaction-budget timers called `std::time::Instant::now()`, which traps
  on wasm32-unknown-unknown (the first wasm edit trapped there; rs#1176
  found the same in the VM front door). `portable::clock::Clock` mirrors
  `VmClock`: native keeps `std::time::Instant`; the wasm build reads
  JavaScript's `Date.now()` under the `wasm` feature and is inert
  otherwise; the 48 call sites in `incremental.rs` and the one in
  `cache/mod.rs` use it. Native behaviour and timings are unchanged.
- **Wiring** (parsanol-ts#197, npm `parsanol` 1.8.420):
  `PargRuntime.openSession()` -> `PargSession` (`edit`, `parseShape`,
  `parseShapeBinary`, `stats`, `dispose`) and
  `PargRuntime.sessionAvailable()`; `bench/wasm-headtohead.mjs` runs an
  interleaved A/B incremental loop against web-tree-sitter and checks the
  session tree against a fresh parse at every step and the PSW1 wire
  byte-for-byte on sampled steps. Engines without `openSession` keep the
  full-reparse fallback.

## Host, versions, inputs

- Host: Apple M1 Max (10 cores), macOS 14.1.1 (Darwin 23.1.0), arm64,
  **heavily shared during this capture**: load average at capture start
  `233.71 231.32 243.81`, end `240.71 235.55 242.56`. Every wasm
  comparison is interleaved in one process (alternating step order) or
  same-session against web-tree-sitter; wall clocks carry heavy host
  stalls (p95 spikes are descheduling), so CPU p50 and the same-session
  ratio are the load-immune comparators.
- Wasm session: node v24.24.0, npm 11.21.3, web-tree-sitter 0.27.3,
  tree-sitter-json 0.24.8. Engine: released 1.8.42, release commit
  `e8abb4a2b21e4dab083aa6170a16d710d2bee3cb` (tag `parsanol-v1.8.42`, tree
  `94ca710cf42e05a9a4dfe1e94e2a4df6acc44fbf`); both wasm tiers built from
  the release tree via the `parsanol-ts` `scripts/build-wasm-candidate.py`
  staging recipe (wasm-bindgen 0.2.130, `-zstack-size=8388608`, `wasm`
  feature, `serde_json` `preserve_order` + `arbitrary_precision`):
  `parsanol_bg.wasm` 4,849,881 B, sha256
  `368364a9f33853a2881aa7470ef4dfa5b2f203119b4c5cdee8e243961ca08c85`
  (1.8.41 released wasm 4,339,741 B; the 1.8.42 delta also carries the
  rs#1209 small-document doors). Intermediate candidate from the rs#1218
  merge commit `3f960ac` (before rs#1209): 4,735,479 B sha256
  `53e283d903e504aaee892b3566906dae18c8394efff93a410cb2343897756241`,
  edit+parse p50 25.8 µs wall / 26 µs CPU (doc0) and 47.3 / 53 µs (doc3)
  at load 412–443 — consistent with the released build below.
- Inputs: the shared JSON corpus, 447,801 B (doc0 13,290, doc1 281,181,
  doc2 1,507, doc3 151,823); artifact `test/fixtures/constrain_json.json`
  (grammar `Json`, entry `main`) packed to `.pargc` 12,795 B; the 200-edit
  `doc0-trace.json` / `doc3-trace.json` traces.
- Runner: `parsanol-ts` `bench/wasm-headtohead.mjs` full mode on the
  `parsanol-ts#197` branch (npm `parsanol` 1.8.420, vendor wasm from the
  1.8.42 release commit). Structured capture JSON:
  `rs-5-3-wasm-full-1-8-42.json` (scratch, not committed; the tables
  below transcribe it).

## Results (released vendor, 1.8.42, load 233–241)

Incremental edit+parse per trace step (200 validity-preserving edits per
document; parsanol arm = `session.edit(offset, deleteLen, insert)` — edit
plus incremental re-parse, no shape render; tree-sitter arm =
`Tree.edit` + `parser.parse(next, tree)`):

| incremental edit+parse p50 | parsanol session | web-tree-sitter 0.27.3 wasm | ratio (wall) |
|---|---:|---:|---:|
| doc0 (13,290 B) | **wall 25.1 µs / CPU 26 µs** (wall min 9.8 / CPU min 10) | wall 73.2 µs / CPU 75 µs (min 33.2 / 34) | **0.34×** |
| doc3 (151,823 B) | **wall 47.7 µs / CPU 54 µs** (wall min 35.5 / CPU min 36) | wall 216.3 µs / CPU 219 µs (min 173.4 / 175) | **0.22×** |

- Box: wasm incremental edit+parse p50 ≤ web-tree-sitter wasm (doc0
  ≤ 39 µs, doc3 ≤ 178 µs — the quiet-host tree-sitter numbers of the
  1.8.390 receipt). The released session reads 25.1 / 47.7 µs wall p50
  (26 / 54 µs CPU), under both the box and the same-session tree-sitter
  numbers (2.9× / 4.5× wall, 2.9× / 4.1× CPU) — **met**.
- Speedup vs a fresh `PargRuntime.parseShape` p50 CPU: 30.8× (doc0,
  fresh 802 µs) and 155.3× (doc3, fresh 8,388 µs); tree-sitter's own
  incremental speedup in the same capture: 11.4× / 46.9×.
- Identity: 200/200 shaped trees equal to a fresh `parseShape` at every
  step on both documents; sampled PSW1 wires byte-identical (21/21 doc0,
  9/9 doc3); `spliced_fastpath` 200/200 on both; `stats()` mode
  `retained`, reusable, cold false.
- Session state at trace end: 7,773 memo entries / 298,815 B (doc0) and
  46,917 entries / 3,196,503 B (doc3, max 65,536); input length 13,525 B /
  152,102 B.
- Disclosed end-to-end keystroke-to-tree (`edit + parseShape`) p50 CPU:
  855 µs (doc0, fresh 802 µs) and 8.85 ms (doc3, fresh 8.39 ms) — shape
  materialization (adopt + normalize + PSW1 render + JS decode) is O(n) per
  call, about the cost of a fresh parse's wire, while tree-sitter's `Tree`
  is a lazy handle. The session box is edit+parse; the full consumption
  step is reported separately in the parsanol-ts receipt.

## Verdict and residuals

- **Incremental edit+parse: lead** — 0.34× / 0.22× of web-tree-sitter
  wasm's wall p50 (26 vs 75 µs CPU doc0; 54 vs 219 µs CPU doc3), under
  the box with margin, identity 0 across 400 steps (200 per document) and
  sampled PSW1 wires byte-identical. The wasm session is within ~3.4× /
  3.8× of the native keystroke lane (7.5 µs doc0 / 12.6 µs doc3 p50,
  same-host 2026-12-31); the wasm overhead is the JS↔wasm boundary, the
  UTF-16→byte span map, the splice, and the stats bookkeeping.
- **Named residuals**: `parseShape()` is O(n) per call (a lazy shape handle
  or incremental wire splice is a follow-up); ascii-state-match entries
  run the session on the artifact path (`mode: "fallback"`, no reuse);
  wasm size +510,140 B over 1.8.41 (the retained keystroke lane is
  reachable in wasm for the first time, plus the rs#1209 doors).

Receipts: this one (engine leg), and the parsanol-ts released-vendor
receipt [benchmarks/2026-12-31-wasm-incremental-1-8-42.md](https://github.com/parsanol/parsanol-ts/blob/main/benchmarks/2026-12-31-wasm-incremental-1-8-42.md)
(wiring, full capture, tree-sitter A/B, disclosed edit+shape rows).
