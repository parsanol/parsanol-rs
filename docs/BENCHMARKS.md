# Benchmarks

Industry head-to-head receipts for parsanol against established parsers
(tree-sitter, Lark, ANTLR), plus both parsanol engines. The harness,
corpora, traces, corrupted cases, and dated receipts live in
[`benchmarks/published/`](../benchmarks/published/); this page publishes the
current tables.

**The claim, with receipts — every competitor measured on the receipt
host in one session ([the 2026-12-31 same-host head-to-head](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md), engine 1.8.41 `f50ecf9`, host load 164–218).**
parsanol's VM parses the JSON corpus **1.88× faster than tree-sitter**
(0.017 vs 0.031 µs/B, same host; the interpreter reads 0.016 µs/B,
1.89×), recovers corrupted JSON with a **numeric lead in suffix
coverage (97.3% vs 95.6%) and structure recall (97.5% vs 97.2%) — both
inside the ±10% ratio band, i.e. parity under the verdict rule — and a
diagnostic-distance win (3.61× tighter than tree-sitter, 1.14× tighter
than ANTLR)**, edits documents at **7.5 vs tree-sitter 12.9 µs on doc0
(1.73×) and 12.6 vs 99.6 µs on doc3 (7.90×)** (same host, host load
165–210; the quiet-window pooled interleaved A/B reads **3.38 µs wall /
3.0 µs CPU on doc0** and **~12 µs on doc3** — [the 2026-12-30
receipt](../benchmarks/published/results/2026-12-30-keystroke-step-scan-buckets.md)),
and loads its artifact in **3.8 ms packed CPU — a 1.47× win over
tree-sitter's verification-free `require` (5.6 ms) — on the published
1.8.41.1 wheel** (same host, host load 287–312, while still verifying
the checksum; [the artifact-load receipt](../benchmarks/published/results/2026-12-31-artifact-load-1.8.41.1.md);
the 1.8.41.0 wheel read 7.9 vs 5.5 ms — a 1.44× loss — its `import
parsanol` loading the PyO3 extension and `re`, fixed in parsanol-py#195)
— with a typed AST, not a flat CST, in five runtimes. The
constrained-decoding disclosure, with
the same prominence: **the constrained-decoding numbers published
before the rs#1241 string-scan fix measured a degenerate mask** — at a
JSON string interior the oracle allowed only the closing quote, so the
28-step benchmark trajectory was disallowed at 10 of 28 steps; every
constrained-decoding receipt dated 2026-11-28 through 2026-12-31 is
affected. On the corrected mask (engine 1.8.42 + rs#1241 under the
parsanol-python main binding, scratch build — the published-wheel
re-measure follows the next all-runtimes train, 1.8.43) the controlled
per-step A/B reads **32k 1.50 µs/token** (string-interior steps 3.08,
other steps 1.17) and **128k 1.58 µs/token** (3.54 / 1.29) — 1.56× /
1.41× the degenerate 0.96 / 1.13 µs, the string-interior steps 4.6× /
4.0× the degenerate 0.67 / 0.88 µs and the other steps unchanged (+8% /
+3%); the official-cell single-pass legs read 32k 2.46 min / 3.25
median µs and 128k 3.63 / 7.25 µs at host load 230–330 against
xgrammar 1.04 / 1.42 µs and llguidance 7.46 / 21.63 µs (minima), so the
corrected mask **loses to xgrammar at both vocabularies (2.4× / 2.6× on
leg minima) and beats llguidance (3.0× at 32k, 6.0× at 128k)**
([the string-span fix receipt](../benchmarks/published/results/2026-12-31-mask-string-span-fix-1241.md)).
The pre-fix same-host table read 32k 2.00 vs xgrammar 1.12 (1.78× loss)
and 128k 2.46 vs 2.69 (parity, inside the ±10% band), the quiet-leg
published 1.8.40.0 receipt 0.92 vs 1.08 µs (32k) and 1.35 vs 1.42 µs
(128k), and the 1.8.41 engine core 0.583 / 0.708 µs/token — all on the
degenerate mask
([the 2026-12-31 published 1.8.40.0 receipt](https://github.com/parsanol/parsanol-python/blob/main/benchmarks/receipts/2026-12-31-mask-step-1.8.40.md),
[the 2026-12-31 engine-core receipt](../benchmarks/published/results/2026-12-31-mask-engine-core-1.8.41.md)).
Every competitor row below cites its receipt; the dated history of each
lane stays in its own receipt.

## Methodology

- **Shared corpus.** Every engine parses byte-identical documents
  (hashes committed per receipt).
- **Native runners.** Each engine runs its canonical binding; no
  cross-language handicaps.
- **Full-consumption proof before timing.** Every parse is asserted
  complete and error-free before its timing counts.
- **min-of-N per document** (N=15).
- **Same-host head-to-head.** The current competitor rows below come from
  [the 2026-12-31 same-host receipt](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md):
  every competitor and both parsanol engines built and measured in one
  session on one host with the legs rotated/alternating, the host state
  (load average, CPU, OS), the engine commit and every version recorded
  in the receipt header, one command
  (`benchmarks/published/same_host_headtohead.py`). The artifact-load lane's
  published 1.8.41.1 re-measure is
  [its own receipt](../benchmarks/published/results/2026-12-31-artifact-load-1.8.41.1.md).
  The dated history of each lane (its original host and session) stays
  in the earlier receipts linked below.
- **The honesty clause.** Losses publish with the same prominence as
  wins, with the profile of where the bytes go.

## Raw parse throughput — JSON corpus (447,801 B — same-host, 2026-12-31)

| engine | µs/byte | vs parsanol VM |
|---|---|---|
| **parsanol 1.8.41 VM (rust)** | **0.017** | 1.0× |
| tree-sitter 0.25.10 (rust binding, C automaton) | 0.031 | 1.88× slower |
| **parsanol 1.8.41 interpreter (rust, compiled front door)** | **0.016** | 1.00× the VM's µs/B |
| Lark 1.3.1 LALR (python) | 1.794 | 109× slower |
| ANTLR 4.13.2 (python3 target) | 10.249 | 620× slower |

Every row is from the 2026-12-31 same-host head-to-head: all five
engines in one session on one host (2 `bench.py` passes, min-of-15 per
document per pass; host load 164–184, recorded in the receipt header).
On this loaded host the python engines read noisy absolutes (Lark legs
4.530 / 1.794, ANTLR legs 22.355 / 10.249 — the row is the leg
minimum); the parsanol/tree-sitter gap held — 1.88× faster VM (0.0165
vs 0.0311) and 1.89× faster interpreter (0.0165 vs 0.0311), same run.
The 2026-12-27 session at engine 1.8.26 read VM 0.021, interpreter
0.024, tree-sitter 0.032, Lark 5.575, ANTLR 5.349
([the 2026-12-27 receipt](../benchmarks/published/results/2026-12-27-same-host-headtohead.md)).

Since rs#1100 (the warm front door and the per-parse diet) the
interpreter lane reads **0.0229 µs/B** — at the VM's number — in the
3-run interleaved A/B (base 1.8.26: VM 0.0233, interpreter 0.0246;
candidate: VM 0.0241, interpreter 0.0229; shared host, load 270–350,
recorded in [the walker-lanes receipt](../benchmarks/published/results/2026-12-27-walker-lanes.md)).
The 2026-12-31 same-host receipt reads both at **0.0165 µs/B** (1.8.41).

The reversal. The first receipt of this corpus (2026-11-15, parsanol
1.5.1) read the VM at 1.073 µs/B — **37× behind** tree-sitter's 0.029.
The climb since: the Scan campaign (bulk class-run kernels),
the dispatch-depth relaxation and charset merge, the determinism
dispatch (Switch tables + scan runs), the string-scan shape (whole
quoted strings as ONE table-driven span), the pooled-writes and
tag-cache rounds, and the LR lane with the shift-preference default.
Every step interleaved-A/B'd with byte-identical trees. tree-sitter
itself measured 0.029 → 0.032 across the same period — within its own
noise; the reversal is parsanol's engine work, not the competitor's
regression.

The interpreter row (the tree-walker tier) is at the VM's number since
1.8.24's compiled front door ([the front-door
receipt](../benchmarks/published/results/2026-12-26-interpreter-front-door.md))
and rs#1100's warm-up front door ([the walker-lanes
receipt](../benchmarks/published/results/2026-12-27-walker-lanes.md)) — 0.023
µs/B at the 2026-12-27 receipt, **0.0165 µs/B** in the 2026-12-31
same-host run (1.8.41): a
static grammar's first large parse compiles the same bytecode program
the VM runs and memoizes it by grammar content, and a cached program
now serves every input size (the 8 KiB threshold gates only the first
compile; a cold grammar compiles after 32 KiB of walked input). The
interpreter lane's 3-run median is 0.0229 µs/B — at the VM lane's
0.0233–0.0241 on the same runs (base 1.8.26 `e1d4943` interpreter
median 0.0246; candidate per-document: doc0 0.0246, doc1 0.0234,
doc2 0.0228, doc3 0.0221). The sub-8 KiB document (doc2, 1,507 B) went from 0.1175 to
0.0228 µs/B once the warm program serves it; the walker-only lanes
remain for dynamic/stateful grammars — 0.059–0.118 µs/B on the state
fixtures, the eager-label regime (0.125–1.59 µs/B) on state-reading
grammars over JSON — and for VM refusals (0.25–0.30 µs/B) and budget
overruns (sticky-off to the walker). The walker alone measured 0.0910
µs/B on this corpus in the 1.8.23 receipt (down from the 0.502 the
1.8.6 receipt published).

Caveats (carried from the first receipt): tree-sitter parses a
CONCRETE syntax tree (every token a node) while parsanol produces a
typed AST from the grammar's rule structure — the comparison
understates parsanol's per-node work. All five rows are this session's:
the 2026-12-31 same-host receipt's `bench.py` passes at engine 1.8.41
(the interpreter row is the compiled front door; the walker alone
measured 0.0910 µs/B in the 2026-12-26 receipt). The earlier same-host
session's numbers (2026-12-27: parsanol VM 0.021, interpreter 0.024,
tree-sitter 0.032, Lark 5.575, ANTLR 5.349 at engine 1.8.26) and the
earlier hosts' (2026-12-14: tree-sitter 0.032, Lark 3.528, ANTLR
1.860; 2026-12-26: parsanol 0.020 / 0.023) stay in those dated
receipts. The post-rs#1100 interpreter number above is the 2026-12-27
interleaved `run_parsanol` A/B (3 runs per arm, min-of-15 per
document, shared host — load average 270–350; base = 1.8.26 `e1d4943`:
VM 0.0233 median, interpreter 0.0246; candidate: VM 0.0241,
interpreter 0.0229, process CPU 0.0229).

Receipts: [the same-host head-to-head (2026-12-31)](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md);
[the same-host head-to-head (2026-12-27)](../benchmarks/published/results/2026-12-27-same-host-headtohead.md);
[the walker-lanes receipt](../benchmarks/published/results/2026-12-27-walker-lanes.md);
[the front-door receipt](../benchmarks/published/results/2026-12-26-interpreter-front-door.md);
[the 1.8.6 head-to-head](../benchmarks/published/results/2026-12-14-json-186.md);
the climb's history: [the pooled-writes receipt](../benchmarks/published/results/2026-11-20-memo-pooled-writes.md),
[the dispatch-depth receipt](../benchmarks/published/results/2026-11-19-dispatch-depth.md).

### Wasm tier — JSON corpus (2026-12-30, rs#1176)

The same shared corpus through `parsanol-ts` `bench/wasm-headtohead.mjs`
(interleaved A/B against web-tree-sitter 0.27.3 wasm; full-consumption
proof per document; node v24.24.0, same M1 Max host, load 66–78):

| engine (wasm) | µs/B (CPU p50) | vs parsanol wasm |
|---|---:|---:|
| **parsanol 1.8.38 + rs#1176 `PargRuntime.parseShape`** | **0.130** (min 0.125) | 1.0× |
| web-tree-sitter 0.27.3 wasm (`parser.parse`) | 0.0736 (min 0.069) | 1.76× slower |
| parsanol 1.8.36 before rs#1176 (2026-12-30 receipt, load 110–160) | 2.534 (min 2.460) | 19.5× slower |

The wasm shape lane now takes the compiled front door/VM (the artifact
lane's `with_analysis` constructor had kept the door off), and its shape
renderer indexes line/column once per document instead of rescanning the
prefix per slice leaf (the O(n²) term behind the 0.399→3.100 µs/B
document-size growth; now flat 0.122–0.152 CPU min across 1.5 KB–281 KB).
The residual gap over tree-sitter is shape materialization (a full value
tree serialized to JSON and `JSON.parse`d, vs a lazy Tree handle): the
engine-only binding is ~0.11–0.12 µs/B CPU min on doc0/doc3 and JS
`JSON.parse` 10–23%. Follow-up: [parsanol-rs#1189](https://github.com/parsanol/parsanol-rs/issues/1189)
— PSW1 binary shaped-tree wire from the wasm binding (rs#1172 doors),
direct AST→JSON streaming, and a `to_parslet_compatible` allocation diet.
Receipt: [the wasm raw-parse receipt](../benchmarks/published/results/2026-12-30-wasm-raw-parse.md).

### Wasm tier — shape materialization (2026-12-31, rs#1189)

The rs#1189 follow-up through the same `bench/wasm-headtohead.mjs` full
run (interleaved A/B against web-tree-sitter 0.27.3 wasm; node
v24.24.0, M1 Max; shared-host loads 9.5–43.6 recorded per run):

| engine (wasm) | µs/B (wall p50 / CPU p50) | same-session vs tree-sitter |
|---|---:|---:|
| parsanol 1.8.39 + rs#1189, JSON default (`parseShape` direct AST→JSON) | 0.0625 / 0.0671 | 0.95× / 1.02× |
| parsanol 1.8.39 + rs#1189, binary-wired prototype (`parseShapeBinary` + JS PSW1 decode) | 0.0524 / 0.0542 | 0.85× / 0.88× |
| web-tree-sitter 0.27.3 wasm (`parser.parse`) | 0.0614–0.0657 / 0.0615–0.0661 | 1.0× |
| parsanol 1.8.390 before rs#1189 (`JSON.parse` of shape text) | 0.1105 / 0.1132 | 1.78× slower |

The wasm binding's `parseShape` now renders the shape JSON directly
from the shaped AST (no `serde_json::Value` tree) and a new
`parseShapeBinary` door returns the PSW1 wire encoded directly from the
AST; `to_parslet_compatible` dropped 0.037 → 0.009 µs/B native
(4.1×) with byte-identical shaped trees (corpus hashes unchanged, F4
corpus gate green). Native direct shape render: 0.030 (JSON) / 0.029
(binary) µs/B vs 0.070 baseline. The engine-only wasm binding is now
~0.047–0.048 µs/B CPU min; JS `JSON.parse` (0.0135 µs/B) is halved by
the PSW1 decoder (0.0068 µs/B), which is the binary-wired lane's ~12%
win. The ride landed: `PargRuntime.parseShape` takes the PSW1 binary
lane on the released npm **parsanol 1.8.400** (parsanol-ts#192, both
wasm tiers built from the 1.8.40 release commit). The released 1.8.400
vendor through the same runner (host load 18.9–21.0) reads **wall p50
0.052 µs/B vs web-tree-sitter wasm 0.061 (CPU 0.056 vs 0.061)** — a
~15% wall lead (1.17×; 1.09× CPU) on the full 447,801 B corpus (wall
min 0.050 vs 0.060). The 1.5 KB doc2's fixed overhead remains behind
(0.086 vs 0.071 µs/B wall p50). Receipt: [the shape-materialization
receipt](../benchmarks/published/results/2026-12-31-wasm-shape-materialization.md)
(engine candidate and prototype) and the parsanol-ts released-vendor
receipt, [benchmarks/2026-12-31-wasm-shape-binary-1-8-40.md](https://github.com/parsanol/parsanol-ts/blob/main/benchmarks/2026-12-31-wasm-shape-binary-1-8-40.md)
(npm `parsanol` 1.8.400 binary lane; also the 1.8.410 re-check).

### Wasm tier — small documents and cold start (2026-12-31, rs#1209)

Candidate engine build of rs#1209 (crate 1.8.41 on base `f50ecf9` plus
the branch; wasm 4,382,844 B sha256 `d293f8b5…`, the `wasm-headtohead.mjs`
full capture on the shared host, load 96–114; interleaved A/B against
the released 1.8.400 vendor and web-tree-sitter in the same sessions):

| axis | parsanol 1.8.400 (quiet receipt) | parsanol + rs#1209 candidate | target |
|---|---:|---:|---:|
| doc2 `PargRuntime.parseShape` wall p50 | 0.0861 µs/B (129.7 µs) | **0.0709 µs/B (106.8 µs)** vs tree-sitter 0.0709 | ≤ 0.075 µs/B — **met** |
| doc0 wall p50 | 0.0587 µs/B | **0.0510 µs/B** (tree-sitter 0.0635) | hold lead — **met** |
| doc1 / doc3 | cpu min 0.0499 / 0.0507 µs/B | cpu min **0.0556 / 0.0500** (tree-sitter 0.0611 / 0.0667) | hold lead — **met** (host-spiked wall rows) |
| warm `loadPacked` p50 | 160.9 µs | **101.4 µs** (min 90.0) | ≤ `Language.load(path)` 186.8 — **met** |
| warm `loadPacked` + first parse `{ }` p50 | 274.3 µs | **153.0 µs** (min 142.2) | ≤ 168 µs — **met** |
| cold ready p50 | 21.55 ms | not resolvable on the loaded host (capture min 26.2 vs tree-sitter min 22.4; interleaved candidate/1.8.400 min 0.645×; quiet estimate **~14–15 ms**) | ≤ 12 ms — **not met** |

The per-call wins are a double grammar hash removed (precomputed
`GrammarFacts`), the SWAR line index, the UTF-8 byte door
(`parseShapeBinaryUtf8`), a lower shape-arena capacity floor, and the
`parsanol-ts` iterative PSW1 decoder (18.4 → 15.0 µs on doc2). The load
and first-parse wins are a direct MessagePack → `Grammar` deserializer
over the packed block (no `serde_json::Value` tree, clone, or
regex-syntax class decode), a compact MessagePack reader replacing
`rmp_serde` on the load path, `runtimeEnvelopeJson` (no eager metadata
blocks), and lazy schema/source reads. Cold start's remaining terms are
structural: V8 validating the 4.38 MB module's 3.42 MB code section
(~5.5 ms quiet) and Liftoff compiling 179 KiB of walker/transform body
on the first parse; an LTO + `opt-level="s"`-deps rebuild shrank the
wasm 13% but cut cold CPU only 2.5% and regressed the warm load, so it
was rejected. Receipt: [the small-document and cold-start
receipt](../benchmarks/published/results/2026-12-31-wasm-small-doc-cold-start.md).

### Wasm tier — incremental parse session (2026-12-31, rs#1208)

The wasm binding now exposes an edit-aware parse session (parsanol-rs#1218,
released in 1.8.42): `PargArtifactJs.openSession(entry)` -> `PargSessionJs`
(`edit(offset, deleteLen, insert)` in UTF-16 string coordinates,
`parseShape()`, `parseShapeBinary()`, `stats()`), driven by the engine's
retained walker keystroke lane; shape materialization adopts the retained
raw tree into a scratch arena, so it never writes to the session's arena.
`parsanol-ts#197` wires it on `PargRuntime` (`openSession()` ->
`PargSession`, `sessionAvailable()`). The bytecode-VM `VmSession` was
rejected for this lane: its per-edit memo translation (O(carried entries))
measured edit p50 131.8 µs doc0 / 1,234.5 µs doc3 on the candidate wasm
(3.4× / 6.9× over the box). The retained session's timers use a wasm-safe
clock (`portable::clock::Clock`, mirroring `VmClock`) because
`Instant::now()` traps on wasm32-unknown-unknown.

Released-vendor capture (npm `parsanol` 1.8.420, engine 1.8.42, release
commit `e8abb4a`, wasm 4,849,881 B; `bench/wasm-headtohead.mjs` full run,
node v24.24.0, M1 Max, shared-host load 233–241; interleaved A/B against
web-tree-sitter 0.27.3 wasm):

| axis (200-edit trace) | parsanol session p50 | web-tree-sitter wasm p50 | ratio |
|---|---:|---:|---:|
| doc0 edit+parse (13 KB) | **25.1 µs wall / 26 µs CPU** | 73.2 µs wall / 75 µs CPU | **0.34×** |
| doc3 edit+parse (152 KB) | **47.7 µs wall / 54 µs CPU** | 216.3 µs wall / 219 µs CPU | **0.22×** |

Both under the box (doc0 ≤ 39 µs, doc3 ≤ 178 µs — the quiet-host
tree-sitter numbers) and 30.8× / 155.3× over a fresh parse p50 CPU;
identity 200/200 shaped trees on both documents, sampled PSW1 wires
byte-identical (21/21, 9/9), fast-path splice 200/200; the session is
within ~3.4× / 3.8× of the native keystroke lane (7.5 µs doc0 / 12.6 µs
doc3 p50, same-host 2026-12-31 — the keystroke-scale table below).
Disclosed end-to-end `edit + parseShape` p50 CPU is
855 µs / 8.85 ms — shape materialization is O(n) per call (about a fresh
parse's wire; tree-sitter's `Tree` is a lazy handle), not part of the
edit+parse box. ascii-state-match entries stay on the artifact path
(`mode: "fallback"`). Receipts: [the wasm incremental session
receipt](../benchmarks/published/results/2026-12-31-wasm-incremental-session.md)
(engine) and the parsanol-ts released-vendor receipt,
[benchmarks/2026-12-31-wasm-incremental-1-8-42.md](https://github.com/parsanol/parsanol-ts/blob/main/benchmarks/2026-12-31-wasm-incremental-1-8-42.md).

## Error recovery — corrupted JSON (61 rows, 2026-12-03 protocol)

| metric | parsanol 1.5.39 / 1.8.9 | tree-sitter 0.25 |
|---|---|---|
| suffix recovery (mean) | **97.3%** | 95.6% |
| structure recall (48 node-samples) | **97.5%** | 97.2% |
| diagnostic distance (reported-error cases, lower is better) | **±14,202 B** | ±51,208 B |
| diagnostic vs ANTLR (42 paired cases) | **±13,608 B** | ±16,231 B (ANTLR) |
| diagnostic on truncation | **±1 byte** | root-ERROR at 0 |

parsanol recovers corrupted JSON with a numeric lead in suffix coverage
(97.3% vs 95.6%) and structure recall (97.5% vs 97.2%) — both inside
the ±10% ratio band, i.e. parity under the verdict rule — and a
diagnostic-distance win of 3.61× vs tree-sitter and 1.14× vs ANTLR on
the honest 2026-11-30 protocol (clean parses score `—`, not `|0 −
site|`): its deepest-failure position tracks the corruption cause; ts's
ERROR regions start far from it, and parsanol's first error sits at or
inside ANTLR's distance on every paired case. The
shape-wire contract (member-level spans) closed the 2026-11-30 gap at
the 2026-12-15 re-score: the additive opt-in `shape_spans` side table
carries the raw-derivation extents (container delimiters, member/key/
value spans, literal leaves) while the default v2 wire stays
byte-identical — 97.5% vs tree-sitter's 97.2% (91.5% baseline; engine
side table alone 96.9%). The windowed-TED edge parsanol held at the
2026-11-18 protocol was the scorer artifact named above; the
recall/quality columns here supersede it.

Re-measured in the 2026-12-31 same-host session (engine 1.8.41; same
61-row corpus, same scorer — a deterministic quality axis, so the
numbers are identical to the 2026-12-27 session's): parsanol 97.3% /
97.5% / ±14,202 B, tree-sitter 95.6% / 97.2% / ±51,208 B, ANTLR
±16,231 B over 42 reported-error cases (paired parsanol ±13,608 B),
ANTLR's ErrorNode-accounted suffix coverage 54.2%. Verdicts: suffix
recovery parity (1.02×, inside the ±10% band), structure recall parity
(1.00×), diagnostic distance **win** vs tree-sitter (3.61×) and vs
ANTLR (1.14×).

Peak RSS on the load leg (CPython 3.10.5, the published wheel):
**parsanol 15.3–15.5 MB** vs ANTLR 4.13.2's 15.8–16.0 MB — at parity,
the criterion met (the premium over the bare-interpreter baseline is
+2.0–2.8 MB, none of it the engine).

The structure-recall row is the 1.8.9 (2026-12-15) span re-score; the
other cells are the 1.5.39 / 2026-12-03 measurements (suffix and
diagnostics unchanged across the span work).

Receipts: [the same-host head-to-head (2026-12-31)](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md),
[the same-host head-to-head (2026-12-27)](../benchmarks/published/results/2026-12-27-same-host-headtohead.md),
[recall spans (2026-12-15)](../benchmarks/published/results/2026-12-15-recall-spans.md),
[recovery and edges at the frame build](../benchmarks/published/results/2026-12-03-recovery-and-edges.md)
(supersedes [the recovery-shape receipt](../benchmarks/published/results/2026-11-18-recovery-ted-shape.md)).

## Keystroke-scale incremental editing (200-keystroke traces)

The token-width fast path (an edit strictly inside one certified leaf
is one pool write) is the **default** since 1.7.3; the incumbent deep
steps repair the leaf table item-scoped, and the table shifts by
binary search. The top two rows are the 2026-12-31 same-host
head-to-head (engine 1.8.41; both columns from that session, 2
alternating legs, wall p50 per step, identity 0 on all 400 steps per
document; host load 165–210); the rows below are the dated history.

| lane | parsanol p50 | tree-sitter p50 | identity |
|---|---|---|---|
| doc0 (13 KB) step — same-host 2026-12-31 | **7.5 µs** (cpu 7.5) | 12.9 µs | 0 |
| doc3 (152 KB) step — same-host 2026-12-31 | **12.6 µs** (cpu 12.5) | 99.6 µs | 0 |
| doc0 (13 KB) step — same-host 2026-12-27 | **10.5 µs** (cpu 10.5) | 13.5 µs | 0 |
| doc3 (152 KB) step — same-host 2026-12-27 | **30.5 µs** (cpu 29.5) | 99.7 µs | 0 |
| doc0 (13 KB) fast-path step (200/200 edits) | **9.0–13.0 µs** (cpu; 9.0 on the CI receipts runner, 13.0 on the loaded rs#1099 A/B host where the base read 13.0) | ~12 µs | 0 |
| doc3 (152 KB) fast-path step (200/200 edits) | **22.0–23.0 µs** (cpu; 22.0 CI, 31.0 → 23.0 on the rs#1099 A/B host) | 79–87 µs | 0 |
| doc0 fast-path step before the pending shift (1.8.24) | 12.2 µs | ~12 µs | 0 |
| doc3 fast-path step before the pending shift (1.8.24) | 69.0 µs | 79–87 µs | 0 |
| doc0 default step, lazy frame (pre-fast-path bake) | 26–31 µs | 11.9 µs | 0 |
| doc3 default step, lazy frame | 160–186 µs | 78.6–87 µs | 0 |
| doc3 incumbent steps after the binary-search table (1.8.6) | repair walks 29–34 µs (was 735–935) | — | 0 |

Same-host verdicts (2026-12-31): doc0 **win**, 1.73× faster than
tree-sitter (7.5 vs 12.9 µs); doc3 **win**, 7.90× faster (12.6 vs
99.6 µs); identity 0 on both sides. Same-host verdicts (2026-12-27,
engine 1.8.26): doc0 **win**, 1.28× faster than tree-sitter (10.5 vs
13.5 µs); doc3 **win**, 3.27× faster (30.5 vs 99.7 µs); identity 0 on
both sides. The quiet-window pooled interleaved A/B on the 1.8.34 line
reads doc0 **3.38 µs wall / 3.0 µs CPU** (base 4.25 / 4.0) and doc3
**~12 µs** ([the 2026-12-30
receipt](../benchmarks/published/results/2026-12-30-keystroke-step-scan-buckets.md)).
In the quiet-band history, the
dominant step on both traces is at tree-sitter's band: doc0
inside/below the ~12 µs criterion, doc3 at parity. The 1.8.7 fast-path
band (deferred frame edits, frame scratch reuse, single-pass monotone
leaf shift) took the whole-trace step p50 to **12.3 µs on doc0** (cpu
12.0, every interleaved leg at/below ts's 12.5–14.3 band) and **84.8 µs
on doc3** (at ts's 84.4 median) — 4 rotated legs, identity 0 across
1,600 edits ([the band receipt](../benchmarks/published/results/2026-12-14-deferred-frame-band.md)).
Per-trace sums (every step, fast path on): doc0 **1.3–1.4×** and doc3
**1.1–1.2×** over the switch-off build. Tree identity held at **0
failures across every trace and every receipted build** (byte-identical
to a from-scratch parse on all 200 keystrokes, all four documents). The
fast-path coverage on these traces is 184/200 (doc0) and 170/200
(doc3) — the refusals are boundary deletions, which need the item-level
splice the incumbent steps already perform. The arena-identity arc
(#798) closed as measured-out ([the receipt](../benchmarks/published/results/2026-12-14-l3-identity.md)):
doc3's incumbent deep step reads 330–360 µs p50 today (2.5–2.7× down
from the ~906–1155 µs when it was priced), and the O(1)-span primitive
measured a wash against the cache-hot descents it replaces.

The 1.8.9 memo-side diet (sliced frame compaction advanced on fast-path
steps from a watermark + one piecewise leaf-table repair pass) removed
the remaining spikes: in the interleaved process-CPU A/B (3 rotated
legs/doc, identity 0 in all 12 runs) the doc3 incumbent step read p50
**314 → 273 µs** (p95 3,443 → 742 µs; sum 24.05 → 10.40 ms, −57%), the
doc0 incumbent p50 **114 → 95 µs** (p95 455 → 175 µs; sum −40%), the
all-step sums doc3 38.49 → 30.53 ms and doc0 6.64 → 5.18 ms (both
−21–22%), and the repair table ops median 79 → 59 µs
([the memo-diet receipt](../benchmarks/published/results/2026-12-15-memo-diet.md)).

The 2026-12-16 boundary-edit fast path (the 1.8.10 train) extends the
token-width fast path to the boundary edits it refused: a whole-leaf
deletion or a boundary leaf insertion becomes one item-level splice
(`try_fastpath_boundary`) after validating the repetition-body shape, the
read-marks provenance, and the arena slot; deleted rows tombstone in
place and fresh rows append to a side list. **200/200 steps on doc0–doc3
take the fast path** (identity 0 in all 12 interleaved runs): the
former-incumbent steps read p50 **99 → 25 µs** (doc0) and **291 → 104 µs**
(doc3); all-step sums −8.2% (doc0) and −11.3% (doc3). Receipt:
[the boundary-edit fast-path receipt](../benchmarks/published/results/2026-12-16-boundary-edit-fast-path.md).

The 2026-12-21 keystroke-step diet trims four per-step maintenance
passes under the fast path: the arena's leaf index is sorted at priming
(and after compaction) so `shift_input_refs` binary-searches its cutoff
instead of scanning all 47k entries, the stored input is patched in
place instead of cloned every step, the spine item-bound edits defer to
a bounded log flushed only before a consulting step, the leaf table's
pending shifts batch at 8, and the predicate reuses the resolved row.
Interleaved process-CPU A/B (identity 0 in all 12 runs): doc0 p50
**17.0 → 14.5 µs** (−15%, all-step sum −8%), doc3 p50 **106 → 77 µs**
(−27%, sum −18%); on the same host tree-sitter read 13.9–15.4 µs
(doc0) / 110.8–113.5 µs (doc3) — doc3 is **1.38–1.41× below
tree-sitter**, doc0 at parity. The remaining step cost is the arena
span shift's ~half-document offset rewrite. Receipt:
[the keystroke-step diet](../benchmarks/published/results/2026-12-21-keystroke-diet.md).

The 2026-12-27 arena anchor shift removes the last O(document) pass in
the step: `shift_input_refs` is a PUSH onto an ordered `(cutoff, delta)`
list and the pool offsets resolve through the accessors
(`get_array`/`get_hash_items` and the additive `array_item_at`/
`array_iter_at`/`hash_values_at`/`hash_item_at`; the raw borrowing
accessors hand out unresolved pool nodes and are documented so), with
the O(moved leaves) pass running once
per eight shifts or before any store brings in a fresh node. Interleaved
process-CPU A/B (3 rotated legs/doc, identity 0 in all 12 runs, 2,400
steps): doc0 cpu p50 **12.0 → 10.0 µs** (−17%), doc3 **67 → 30 µs**
(−55%); the shift phase's own median **3.0 → 0.0 µs** (doc0) and
**34.0 → 0.0 µs** (doc3), its mean 5.6 → 1.6 and 54.2 → 13.7 µs. All-step
CPU sums are flat (doc0 3.65 → 3.66 ms, doc3 21.88 → 21.76 ms) and the
cpu p95s are flat (60 → 66 µs, 370 → 366 µs): the deferred pass is paid
by one step in eight, so the typical step — not the total — is what got
cheaper. The consumer read path (the identity walk the runner now times:
`walk_p50` in the SUMMARY line) costs one compare and at most eight
ordered steps per leaf: +3% on doc0's walk, inside the noise on doc3's.
doc3's fast-path step is now **2.6–2.9× below tree-sitter's 79–87 µs**
on the A/B host (3.6× on the CI receipts runner, which read doc0 at
9.0 µs and doc3 at 22.0 µs with identity 0 — doc0 inside its 10 µs box
outright there). Receipt:
[the arena anchor shift](../benchmarks/published/results/2026-12-27-arena-anchor-shift.md).

The 2026-12-27 keystroke-step diet (rs#1099) decomposes the fast-path
step's own bookkeeping to the nanosecond and removes its largest
pieces: the leaf table's lookup is a coarse offset-bucket index (one
256-byte bucket probe and a short in-bucket partition instead of a
12–16-probe binary search over the 4.4k/47k-row table; the
materialization pass keeps the index exact), the read-marks splice is
a push onto a pending list resolved by the queries (the per-step
O(document) array memmove is gone — 2.8 µs on doc3), the edit frame's
`PieceShift` fills breakpoint-free bucket stretches with one slice fill
each, its records stay frame-ordered so the frame-axis layout sorts
nothing and the current-axis sort runs only when a shift reordered the
records (the overflow breakpoints merge in), the re-lex borrows the
kernel spec instead of cloning its `Arc`, and the deferred-edit drain
registers one edit per fast-path step instead of two (the same one
registration per edit, uniform instead of a double hit on half the
trace). The boundary-deletion/insertion refusals (16 doc0 / 30 doc3 per
trace) all take the sibling exact boundary path (200/200 F-tier steps);
their remaining cost is the store's amortized arena-shift
materialization and the repetition-block rebuild, named in the receipt.
Interleaved process-CPU A/B (3 rotated legs/doc, identity 0 in all 12
runs, 2,400 steps, plus doc1/doc2 at identity 0): doc0 cpu p50 **13.0 →
13.0 µs** (flat on the 1 µs-quantized read; p95 92 → 80, all-step sum
5.33 → 4.91 ms, wall p50 14.17 → 12.83), doc3 **31.0 → 23.0 µs**
(−26%; p95 527 → 464; sum −2.7%). The doc0 ≤ 6 µs / doc3 ≤ 20 µs box
is **not met**: the doc3 cpu p50 moved −26% but stays above 20 on the
loaded A/B host, and the doc0 median step is a cache-cold ledger (a
dozen 0.1–1.5 µs phases) that ledger edits no longer move measurably.
Receipt:
[the keystroke-step bookkeeping](../benchmarks/published/results/2026-12-27-keystroke-bookkeeping.md).

The 2026-12-29 keystroke-step frame diet (rs#1099 round 2) attacks
the bookkeeping receipt's §7 list: the edit frame's two `PieceShift`
axes stage their breakpoint lists per registration and build the
bucket arrays lazily (at `get_framed`/`insert`/retention/compaction —
one refill per batch instead of two per registration); the per-step
deferred-edit drain is replaced by registering the log at its bound
(32) or at a consult, so the median step pays no frame work; the
read-marks query resolves spans ≤ 8 bytes byte-wise (no 1 KB stack
arrays per splice); the leaf-table index buckets shrink 256 → 64 bytes;
the own-slot coherence folds into the length write and the
next-boundary scan reuses the resolved end; the diag clocks are gated
off the fast path. An incremental composition of the axes from the
previous breakpoint list was bounded and **reverted**: collapsed
deletions break every position-local rule against the record-key
layout (see the receipt §4). Interleaved process-CPU A/B against
origin/main `f833626` (identity 0 in every run, fast-path tier 200/200
on all four documents): doc0 pooled 6 legs × 200 steps per arm wall p50
**10.4 → 7.2 µs** (cpu 10.0 → 7.0, −30%), p25 5.2 → 3.5, steps ≤ 6 µs
30% → 43%; doc3 **24/22 → 14/14 µs cpu p50** (−36% to −42%) — **under
the 20 µs box**; doc1 22 → 16 µs, doc2 4 → 3 µs cpu p50. The doc0
≤ 6 µs box is **not** met on this host: the quiet-step phase sum is
2.5 µs (lookup 0.7, pred 0.8, patch 0.5, marks 0.3, nex 0.1) and the
host (10 cores, 96 users, load 25-52 throughout) adds 2-3× scheduling
and memory interference to both arms (base read 9.2 µs when briefly
quiet, 12.3 µs an hour later, same binary). Receipt:
[the keystroke-step frame diet](../benchmarks/published/results/2026-12-29-keystroke-step-frame-lazy.md).

The 2026-12-30 keystroke-step scan and index round (rs#1099 round 3)
re-decomposes the quiet step at nanosecond granularity and lands its
two phases above the clock floor: `StringSpanSpec::scan`'s ASCII path
walks 8-byte SWAR chunks (no high bit, no quote, no escape byte, every
byte inside the interior's ASCII union; the first other chunk and the
tail fall to the existing byte loop, stop offset and `Err` position
unchanged), and the leaf-table index buckets shrink 64 → 16 bytes
(~5 rows per bucket instead of ~20; index 3.3 KB doc0 / 38 KB doc3).
Instrumented paired reads: the re-lex scan 0.38 → 0.12 µs, the bucket
probe 0.25 → 0.08 µs; quiet-step work ~1 µs. Interleaved process-CPU
A/B against origin/main `74bf4f6` (identity 0 in every run, fast-path
tier 200/200 on all four documents): doc0 pooled 10 legs × 200 steps
per arm (load 57–68) wall p50 **4.25 → 3.38 µs**, cpu p50 **4.0 →
3.0 µs** (−25%), p10 1.71 → 1.46, p25 2.17 → 1.83, steps ≤ 6 µs
56.8% → 60.3% (new won 8 of 10 paired legs); doc1 15.7 → 16.4 µs and
doc2 **1.29 → 1.04 µs** cpu p50; doc3 flat within host variance
(12.2 vs 11.6–12.9 µs at the quieter window, under the 20 µs box;
20–22 µs for **both** arms in a noisier window). The doc0 ≤ 6 µs box
is **met in the pooled A/B** (3.38 / 3.0 µs); the residual swing
(per-leg p50 2.2–6.6 µs for the unchanged base arm, the previous
receipt's 7.2 reading of this code, vs 2.9–3.0 in one quiet window) is
host state, not code. Receipt:
[the keystroke-step scan and buckets](../benchmarks/published/results/2026-12-30-keystroke-step-scan-buckets.md).

The 2026-12-30 edit-aware bytecode-VM session (rs#1155) brings the
same reuse economics to whole-document reparse sessions on the VM
path. `VmSession` carries the VM's success-only rule-call memo and its
arena across edits, recording each entry's read extent (`read_hi`):
entries wholly before the edit are kept, entries wholly after it are
re-keyed by the edit delta (pooled `InputRef` leaves move through the
arena's span shift) and entries the edit met are dropped, so the
re-run from the root replays untouched subtrees in one memo lookup per
rule call. On the 408 KB `geometric_model_schema.exp`: full VM parse
139 ms at 1.8.35 (153-155 ms at 1.8.34; the walker session edit+wire
was 0.89-0.91 s; full `ParsedTree` parse+norm+wire 228-262 ms);
**edit parse 3.1-5.4 ms (25-45×, target ≥ 10×)** — 2,720 memo hits
and 350-371 re-executed rule bodies against 1.86 M misses on a cold
session parse — with byte-identical model wire after every edit (25
edits across offset-0/middle insert, entity rename, 20 repeated
same-region edits, prepend/append), plus a 4-test tree-parity suite
(120 same-region and 600 grow/shrink edits, compaction, error
recovery). The parse step is no longer the edit's bottleneck: the
consumer's O(n) normalize+wire (77-100 + 27-34 ms) now dominates the
108-129 ms end-to-end edit; the memo translation (~2 ms) and arena
span shift (~0.8 ms) are linear bookkeeping passes. Memory: 200
pure-edit steps grow the arena 47% (no compaction);
normalize-into-the-session-arena adds ~180 k pool entries per call
and compactions bound it at ~2× live. Cold open is ~1.2-1.3× a plain
VM parse (gate-off lookups and stores). Receipt:
[the edit-aware VM session](../benchmarks/published/results/2026-12-30-incremental-vm-reuse.md).

The 2026-12-30 incremental normalize (rs#1169) extends the session to
the rest of the edit. `VmSession::normalize` runs the Parslet-compatible
transform through a `NormalizeCache` keyed by raw arena container
identity (`pool_index`, `length`, kind, `named`); untouched regions keep
their raw arena identities across an edit, so only the changed region
and its path to the root re-normalize and the untouched normalized
subtrees are shared. On the same 408 KB `geometric_model_schema.exp`
(process CPU, load 75–100; fresh full pipeline `parse_with_vm` +
`to_parslet_compatible` + `model_json` + `to_string` = 213.0 ms, wire
1,543,548 B): **edit + normalize + wire 11.6–13.7 ms best per scenario
(parse 3.1–4.4, normalize 0.07–0.52 with 720 cache hits vs 135,326 cold
misses, extract 6.7–9.3, to_string 1.6–3.8); interleaved A/B 17.3×
best / 17.0× median vs the 211.3 ms fresh pipeline (target ≥ 10× met;
best full/10 = 21.1 ms)**, with byte-identical wire after every edit
(50 edits: 25 scenario edits + the 25-edit schema sequence).
Compaction budget tightened to 1.25× live + 64k (from 2×) and the
session roots its normalized tree across compaction (plus an arena
compact fix that skips zero-length container handles): 200 same-region
edits stay bounded at ~1.9–2.4 M pool entries (2 compactions), average
4.54 ms/edit. The wire (~8.6 ms: extract 6.9 + serialize 1.7) is now
the edit's wall; previous wire bytes cannot be spliced verbatim because
the model wire embeds absolute source offsets that shift on insert/
delete (design in the receipt). Consumer note: expressir main's own
`src/normalize.rs` calls the legacy borrowed `hash_item` accessor,
which is quadratic under 1.8.35+ packed pool slots (`ParsedTree::parse`
14.8–16.1 s wall on this schema with parsanol 1.8.36; its Cargo.toml
pins 1.8.34). Receipt:
[the incremental normalize](../benchmarks/published/results/2026-12-30-incremental-normalize.md).

The 2026-12-31 wire splice (rs#1212, engine parsanol-rs#1225) closes the
edit's last wall. `ModelJsonSplice` caches one serialized fragment per
declaration keyed by its normalized arena handle, reuses untouched
declarations (offset decimals patched by the edit delta), rebuilds only
the declarations the edit touched, keeps the root/schema `source`
fields in a maintained escaped template, and translates fragment
handles across a ranked compaction through the arena's retained slot
map; the engine keeps span shifts deferred across stores
(materializing only for an offset with no stale pre-image), rebuilds
the memo table in one move pass for large-suffix (prefix) edits, and
inserts the cold normalize cache directly. On the same 408 KB schema
(1.8.41 base, process CPU, load 251–311 vs 135–200 baseline): fresh
full pipeline 166.9 ms, cold session open 185.2 ms (+11.0%, from
+41.6%), **edit + normalize + wire 4.21 ms middle insert / 2.90 ms best
same-region / 2.73 ms best 25-edit sequence / 6.81 ms offset-0 prefix
insert**, interleaved A/B **36.0× best / 35.2× median** (from 13.4×),
wire phase 0.5–1.3 ms (was 7–9 ms; 0 full emits), and the compaction
edit is **15.19 ms** (arena 10.07 + cache remap 2.33 + wire 0.40;
200/200 edits spliced, no full re-emit) with pools bounded at
1.93–2.21 M over 200 edits (avg 3.22 ms/edit). Parity is byte-identical
after every edit. Residuals: prefix edits 6.6–8.3 ms (whole-memo
re-key plus leading-trivia gap store), cold open +11.0% (carried memo
and normalize cache), dense-compaction fallback retains no map.
Receipt:
[the incremental wire splice](../benchmarks/published/results/2026-12-31-incremental-wire-splice.md).

Receipts: [the incremental wire splice (2026-12-31)](../benchmarks/published/results/2026-12-31-incremental-wire-splice.md),
[the same-host head-to-head (2026-12-31)](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md),
[the incremental normalize (2026-12-30)](../benchmarks/published/results/2026-12-30-incremental-normalize.md),
[the edit-aware VM session (2026-12-30)](../benchmarks/published/results/2026-12-30-incremental-vm-reuse.md),
[the keystroke-step scan and buckets (2026-12-30)](../benchmarks/published/results/2026-12-30-keystroke-step-scan-buckets.md),
[the keystroke-step frame diet (2026-12-29)](../benchmarks/published/results/2026-12-29-keystroke-step-frame-lazy.md),
[the same-host head-to-head (2026-12-27)](../benchmarks/published/results/2026-12-27-same-host-headtohead.md),
[the keystroke-step bookkeeping](../benchmarks/published/results/2026-12-27-keystroke-bookkeeping.md),
[the arena anchor shift](../benchmarks/published/results/2026-12-27-arena-anchor-shift.md),
[the fast-path band](../benchmarks/published/results/2026-12-14-deferred-frame-band.md),
[the keystroke-step diet](../benchmarks/published/results/2026-12-21-keystroke-diet.md),
[the token-width fast path](../benchmarks/published/results/2026-12-08-token-width-fast-path.md),
[the lazy edit frame](../benchmarks/published/results/2026-12-03-lazy-frame.md),
[the L3 measured-out closure](../benchmarks/published/results/2026-12-14-l3-identity.md),
[the memo-diet receipt](../benchmarks/published/results/2026-12-15-memo-diet.md).

## Constrained decoding (llguidance-compatible masks)

> **Honesty clause (rs#1241, 2026-12-31).** Every constrained-decoding
> receipt dated after the rs#574 whole-string regression (1.5.18,
> 2026-11-24) and up to 2026-12-31 — the 2026-11-28 head-to-head,
> 2026-12-14 trie, 2026-12-15 probe-frontier, 2026-12-16
> partial-resume, 2026-12-17 mask-gap / mask-32k, 2026-12-27 mask-engine
> / frontier-resume / residual-diet, 2026-12-29 class-leaf, 2026-12-30
> PyO3 official-cell / mask-advance, and the 2026-12-31
> mask-step-floor / persistent-parser / engine-core / same-host /
> mask-open-compile / cell-margin / multi-session concurrency receipts
> — measured a **degenerate
> mask**: the string-scan kernel did not record progress past the
> boundary, so a JSON string-interior prefix allowed only the closing
> quote (the 28-step benchmark trajectory was disallowed at 10 of its 28
> steps; the masked `string_span.json` conformance walk passed 3/9).
> Those receipts remain the record of the rounds they describe, but
> their absolute µs/token numbers exclude the string-interior work and
> are not a valid baseline for the corrected mask; rounds that targeted
> the string-interior shortcut itself (the in-string quote restriction,
> the completion certificate's string-interior quote rescan) measured
> work the corrected mask does not do. On the corrected mask (engine
> 1.8.42 + rs#1241, scratch build under the parsanol-python main
> binding — the published-wheel re-measure follows the next
> all-runtimes train, **1.8.43**): controlled per-step A/B **32k
> 1.50 µs/token** (string steps 3.08, other steps 1.17) and **128k
> 1.58 µs/token** (3.54 / 1.29), against the degenerate 0.96 / 1.13;
> official-cell legs (host load 230–330) 32k 2.46 min / 3.25 median µs
> and 128k 3.63 / 7.25 µs — a loss to xgrammar (2.4× / 2.6× on leg
> minima) and a win over llguidance (3.0× / 6.0×). Receipt:
> [the string-span fix receipt](../benchmarks/published/results/2026-12-31-mask-string-span-fix-1241.md).

Grammar-valid token masks from the checksummed artifact: validity
**200/200 (100%)** on both grammars (isbn + json); the end-to-end
constrained loop costs 5.8% of a 10 ms/token model forward pass on
isbn. The dead-end rollout (a closed brace with no live continuation)
recovers through the colon branch — FSM mask compilers cannot.
Receipt: [the mask receipt](../benchmarks/published/results/2026-11-19-constrain-mask-receipt.md).

The 2026-11-28 head-to-head (28-step json trajectory, 32k/128k vocab)
placed the stateful `SessionOracle` at ~1.27 ms/token against xgrammar
1.0–1.25 µs and llguidance 7.5 µs — the mask pipeline is the one axis
where parsanol still trails per token, and it stays published as a
loss. The 1.8.8 quotient trie (grammar-character-class edges, exact-EOF
`ProbeState` pruning, early-live subtree prunes, rolled-back probe
cache) took the **128k-vocab wall from ~6,000–8,600 → ~2,040 µs/token
(2.9–4.2×)** with the mask wire byte-identical to the stateless oracle
(289-token differential × 19 prefixes); the 32k lane is a wash on a
loaded host (~1,580–2,240 µs) — the remaining cost is the per-probe
derivation, and the suffix-only resume stays the named unbuilt lever
([the trie receipt](../benchmarks/published/results/2026-12-14-candidate-trie-mask.md),
[the head-to-head](../benchmarks/published/results/2026-11-28-constrained-headtohead.md)).

The 2026-12-15 probe-frontier round (the 1.8.9 train) cut the mask walk
from ~ms to tens of µs: a fixed-length regex HIR analysis decides the
case-folded literals (`(?i:true/false/null)`) exactly — per-position
ASCII sets, a non-ASCII fold member falling back to the real regex — and
records the exact EOF byte set instead of `mark_eof_all`, so the prefix
probe's frontier is exact (root-active children collapse from all 171
to ~24 at value start; an in-string probe restricts to the quote); an
empty/all-false ascii-atom policy no longer clears the session cache on
every fresh parser construction. Interleaved A/B on the official
`constrained_decode_bench.py`: **32k 39.12 µs/token** (was ~1,580–2,240),
**128k 78.88 µs/token** — the ≤75 µs box met at 32k, around it at 128k —
and **still 5.3× behind llguidance (7.38 µs) at 32k and 3.8× at 128k**
(xgrammar 1.17/1.54 µs). The mask wire stays byte-identical to the
stateless oracle. Receipt:
[the probe-frontier receipt](../benchmarks/published/results/2026-12-15-constrain-resume.md).

The 2026-12-16 memoized partial resume (the 1.8.10 train) built the
arena-alive probe: `SessionOracle` checkpoints the arena after retention
instead of resetting it, retains pool-backed structural successes
strictly below the boundary (`retain_output_adopt`,
`RETAINED_PERSISTENT`), and undoes probe tails with
`rollback_mark`/`rollback_tail`; a success whose derivation observed EOF
is never cached (`ProbeState::eof_events` + `skip_eof_dependent`). The
mask wire is byte-identical to the stateless oracle. Interleaved A/B:
**32k 39.23 → 24.25 µs/token (1.62×)**, **128k 45.12 → 26.94 µs/token
(1.68×)** — still ~3.3× behind llguidance at 32k and ~1.3× at 128k
(xgrammar 1.17/1.54 µs). Receipt:
[the partial-resume receipt](../benchmarks/published/results/2026-12-16-constrain-partial-resume.md).

The 2026-12-17 completion-certificate round (the 1.8.11 train) removes
the probe parse from the benchmark trajectory: the prefix parse records,
per EOF observation, the ASCII bytes that complete a terminal past the
boundary (`ProbeState::complete_ascii` / `complete_unknown`), so a
depth-1 ASCII leaf is decided by set membership — **220 probes → 0** on
the 28-step JSON trajectory (the string-interior quote resolved by a
suffix rescan); plus `Option<DenseCache>` (no 4096-slot default per
construction; probe ctor 0.75 → 0.36 µs), a probe-only `Entity` unwrap
(probe cache misses 8,789 → 5,759), arena-alive retention from step 0,
and a chunked `to_wire`. Interleaved A/B (wire byte-identical every
step, 5 legs): **32k 27.33 → 9.08 µs/token (3.01×)**, **128k 31.62 →
12.38 µs/token (2.56×)**. Official bench same host: 32k 8.50 µs vs
llguidance 7.62 (~1.15× behind, was ~3.3×); **128k 11.46 µs vs
llguidance 20.88 — ~1.8× faster than llguidance**. xgrammar (receipted
1.17/1.54) remains below. Receipt:
[the mask-gap receipt](../benchmarks/published/results/2026-12-17-constrain-mask-gap.md).

The 2026-12-17 definitive-failure retention + probe-table diet (the
1.8.12 train) profiles the post-#982 residual and cuts it: retained
definitive-failure entries remove ~35% of the spine's misses (cache
misses 34.5 → 22.3/step), an atom-indexed probe table replaces the
per-dispatch thread-local regex lookup, retention marks only the fresh
tail, the LCP prune is skipped when the growing prefix covers every
entry, and the mask wire is encoded once into a reusable buffer.
Instrumented `mask_for`: **9,042 → 7,229 ns/step (1.25×)** (parse
5,812 → 4,271, retain 750 → 520). Interleaved A/B (wire identical every
step): **32k 12.29 → 10.69 µs/token (1.15×)**, 128k 16.21 → 15.40
(1.05×) — the delta applied to the clean-host receipt puts 32k at
~7.0 µs (at/below llguidance's 7.38 receipted) and 128k at ~10.0 µs
(~2× faster than llguidance's 20.58). Receipt:
[the mask-32k receipt](../benchmarks/published/results/2026-12-17-constrain-mask-32k.md).

The 2026-12-27 mask-engine round (rs#1079's engine half, the 1.8.24
line) takes the per-step fixed costs out of the walk and the parser
construction: the root's children are indexed by byte (the ASCII
frontier visits the reachable children instead of testing all ~100; the
string-interior filter walks a prebuilt per-byte list), and every
per-step parser receives the session's tables whole — no throwaway
string-shape memo allocation, and the probe parses resolve an `Entity`
chain and their five-atom dispatch policy from precomputed tables.
Instrumented `walk` **257 → ~95 ns/step**; the spine re-derivation
(`parse`, 55% of the step) is untouched. Alternating same-host A/B (wire
byte-identical every step): **32k 2.44 → 2.27 µs/token Rust core
(1.07×)**, **128k 2.83 → 2.60 (1.09×)**; the C-ABI cell 6.08 → 5.67 µs
(32k) and 8.54 → 8.25 (128k), of which ~3.2 µs is the published
binding's per-call constant. rs#1079's ≤2 µs acceptance is **not** met:
the remainder is the boundary-spanning spine re-derivation and the
per-step retention, which need the frontier resume or the automaton
engine. Receipt:
[the mask-engine receipt](../benchmarks/published/results/2026-12-27-mask-engine.md).

The 2026-12-27 frontier-resume round (rs#1079's second engine slice)
adds the **boundary-frontier resume**: an explicit-stack evaluator for
the certified combinator class persists the parse state (frame stack +
pending leaf call) at the parse's first EOF observation — everything
decided before that point reads only bytes below the boundary, so it is
invariant under an appended token — and an extending step resumes from
it, deriving only the delta past the old boundary; a diverging prefix
(rewind, branch switch) starts cold from the root. The same leaf
evaluators and memo protocol as the recursive walker are reused, so the
probe observations and retained entries are identical; EOF-dependent
failures (dropped by the retention every step anyway) are no longer
inserted. Instrumented `parse` **1,604 → 709 ns/step (2.26×)**,
`retain` 333 → 41, dispatches per step 48 → ~29. Alternating same-host
A/B (wire byte-identical every step): **32k 2.29 → 1.08 µs/token Rust
core (2.12×)**, **128k 2.67 → 1.42 (1.88×)**; the same-process C-ABI
cell (`mask_step_into`) 4.92 → 3.44 µs (32k) and 7.60 → 4.23 (128k);
the official bench cell (installed binding 1.5.28, its ~3.2 µs
per-call constant included) 6.38 → 4.33 µs at 32k. The Rust-core
acceptance (32k ≤ 2 µs/token) is **met**; the cell-level ≤ 2 µs is not
reached on this host — the remainder is the binding constant and ~29
dispatches/step of boundary exploration plus parser
construction/teardown. Receipt:
[the frontier-resume receipt](../benchmarks/published/results/2026-12-27-mask-frontier-resume.md).

### The same-host constrained table (2026-12-27, both sides)

All three mask engines in one session on the receipt host
(`constrained_decode_bench.py`, 28-step json trajectory, 2 legs per
vocab, median µs/token; host load 102–160, recorded in the receipt):

| vocab | parsanol 1.8.26.0 (published py binding) | xgrammar 0.2.9 | llguidance 1.9.1 | verdict |
|---|---|---|---|---|
| 32k | 6.83 µs | **1.08 µs** | 12.92 µs | **loss** vs xgrammar (6.31×); **win** vs llguidance (1.89×) |
| 128k | 18.46 µs | **1.42 µs** | 31.88 µs | **loss** vs xgrammar (13.03×); **win** vs llguidance (1.73×) |

The 32k parsanol cell (6.83 µs) is at the 2026-12-17 receipted ~7.0 µs;
the 128k cell reads 18.46 µs on this loaded host (the 2026-12-17
clean-host ~10.0 µs) while llguidance reads 31.88 µs (its clean-host
20.58). xgrammar's mask stays far below — the disclosed loss. Compile
(median over legs): parsanol ~1.05 s (32k) / ~6.96 s (128k) mask_open,
xgrammar 0.46 / 0.83 s, llguidance 1.01 / 5.61 s; peak RSS: parsanol
51 / 141 MB, xgrammar 295 / 309 MB, llguidance 44 / 97 MB. Receipt:
[the same-host head-to-head](../benchmarks/published/results/2026-12-27-same-host-headtohead.md).
The current engine's same-host table (1.8.41) is under the 1.8.41
engine-core section below.
The 2026-12-27 residual-diet round (rs#1079, after the frontier resume)
bounds the step's remaining ~29 dispatches and ~290 ns of per-step parser
lifecycle before building: the verified-definitive **alternative-tail
skip** (an `Alternative` frame carries `dead_from` — the smallest branch
index whose suffix is verified definitively dead, carried by a new
`MErr::DeadFail` — and the verdict rides the persisted frontier), the
**wire buffer filled in place** (the returned `Vec<u8>` / the caller's
`&mut [u8]` is the word store; no copy-out), the **session tables moved**
through the per-step parser instead of cloned (`SessionTables` now also
carries the grammar's five analysis tables and the diagnostics
sentinels; `into_session_parts` moves them back) and the **reusable
probe box**. Dispatches/step 28.86 → 23.11 (memo-hit failures 6.64 →
0.89), the per-step parser cycle measured at 229 ns (its Arc traffic
turned out to be a small part of it), the wire pass ~40 ns at 32k /
~250 ns at 128k. Alternating same-host A/B (wire byte-identical every
step): **32k 1.08 → 1.00 µs/token Rust core (1.13×)**, **128k 1.42 →
1.17 (1.22×)**; the C-ABI 128k `mask_step_into` cell 5.98 → 4.69 µs,
32k 3.44 → 3.40 (a ~2.3 µs ctypes constant dominates the 32k cell). The
32k ≤ 0.8 µs target is **not** met: the landed levers floor at ~0.90 µs;
the next exact levers are a merged character-class-alternative leaf
(~0.11–0.15 µs) and a per-step-parser reuse design (~0.2 µs, unsafe or
a `PortableParser` refactor). A pre-existing char-boundary panic in the
stateless `TokenOracle` recovery path (non-ASCII-leading tokens) is
recorded in the receipt, not fixed here. Receipt:
[the residual-diet receipt](../benchmarks/published/results/2026-12-27-mask-residual-diet.md).

The 2026-12-29 merged class-leaf round (rs#1079, after the residual
diet) instruments the remaining step and **bounds every named lever
before building**: the merged char-class-alternative leaf and the
class-leaf repetition bulk scan land; per-step parser reuse is bounded
at ~240 ns but blocked (the `PortableParser<'a>` borrows the step's
`&str` input and the session's `&mut AstArena` — holding it across
steps is a self-referential borrow), and the wire zero-fill (83 ns),
trie walk (42 ns) and 0–42 ns fixed phases have no material exact
lever. The machine now evaluates a certified `Alternative` whose
branches all resolve to one-byte ASCII class `Re`s as **one bitmap
leaf** (the union of the branches' probe marks, the same memo entry),
and a `Repetition` whose body resolves to such a class as **one bulk
scan** reproducing the general loop's probe observations. Dispatches/
step **23.11 → 16.18** (direct 10.29 → 3.71; the ws-class branch
dispatches and Alternative frame are gone). Alternating same-host A/B
(wire byte-identical every step): **32k 1.08 → 0.83 µs/token Rust core
(1.30×)**, **128k 1.21 → 1.02 (1.18×)**; the same-process C-ABI
`mask_step_into` cell 3.50 → 3.17 µs (32k; CPU 3.19 → 2.85) and
4.31 → 3.46 (128k; CPU 4.04 → 3.12); the official bench cell (installed
1.8.26.0 binding, ~2.3 µs per-call constant) 5.90 → 4.54 µs (32k) and
7.81 → 5.63 (128k) on this loaded host (preemption spikes in one leg
per vocab). The engine-core acceptance is met with margin; the
official ≤ 2 µs cell is **not** reachable engine-side on this host —
the binding's per-call constant alone exceeds it, so the cell target
needs the compiled Python binding (an owner requirements decision).
Receipt:
[the merged class-leaf receipt](../benchmarks/published/results/2026-12-29-mask-class-leaf.md).

## Constrained decoding — the PyO3 official cell (2026-12-30)

The compiled PyO3 binding (parsanol-python#181, shipped as **parsanol
1.8.36.0**, `cp39-abi3-*` wheels) put the official
`constrained_decode_bench.py` cell inside the rs#1079 boxes on the
published wheel (5 legs per vocab, median of 28 steps per leg):

| vocab | parsanol 1.8.36.0 (PyO3) min / median | xgrammar 0.2.9 min / median | llguidance 1.9.1 min / median |
|---|---:|---:|---:|
| 32k | **1.58 / 1.62 µs** | 1.04 / 2.96 | 7.42 / 7.50 |
| 128k | **2.04 / 2.08 µs** | 1.29 / 1.33 | 20.46 / 20.67 |

32k **≤ 2 µs/token met**, 128k **≤ 3 µs/token met** (engine core
0.83 / 1.02 µs/token; the 1.8.41 engine core is 0.583 / 0.708 µs/token
— see [the engine-core section](#the-mask-engine-core-on-1841-2026-1231)).
parsanol is 4.6× faster than llguidance at 32k
and 9.9× at 128k; xgrammar stays ~1.5× ahead on the quiet legs — the
remaining ~0.75 µs is binding/wire overhead plus the core floor,
tracked in rs#1168. Receipt:
[the PyO3 official-cell receipt](../benchmarks/published/results/2026-12-30-mask-pyo3-official-cell.md).

## Constrained decoding — the incremental mask step and the cell diet (2026-12-30)

The token-delta contract of rs#1168 (this round, engine + parsanol-python
binding):

- `mask_advance(handle, token)` (C ABI `parsanol_mask_advance_into`,
  `SessionOracle::mask_advance_into`) appends the chosen token to the
  session's own prefix and returns the next-step wire — byte-identical to
  `mask_step(handle, previous_prefix + token)`; a short buffer is refused
  without advancing the prefix; `mask_step(handle, prefix)` still rewinds.
  The advance path also brought the lazy probe-scratch seeding, the O(delta)
  `rollback_tail` retention, and a resumable named-string-span scan.
- **Per-step cost is flat in the prefix length** (`parsanol-python`
  `benchmarks/pyo3_mask_flat.py`, 4,000-step JSON-string generation, 32k
  vocab, median wall per step by prefix quartile): advance **0.67 → 0.71
  µs** across the four quartiles (whole-prefix `mask_step` 0.88 → 1.29 µs;
  before the string-span resume the advance grew 1.1 → 3.3 µs). Array and
  object documents are flat too (1.58 → 1.62; 1.38 → 1.25 µs).
- **The cell moved, the ≤ 1.0 / ≤ 1.3 boxes are not met yet**: official
  `constrained_decode_bench.py` candidate legs (loaded host, load 159)
  32k min **1.50 µs** (was 1.58 on 1.8.36.0), 128k min **1.79 µs** (was
  2.04); calling-thread CPU A/B at the official call: 32k 1041 → 1000 ns
  min, 128k 1333 → 1166 ns min. What remains is the per-step engine core
  (`PortableParser` lifecycle ~240 ns, wire zero + trie walk ~125 ns) and
  the Python call frame. Receipt:
  [the incremental-mask-step receipt](../benchmarks/published/results/2026-12-30-mask-advance-contract.md).

## Constrained decoding — the persistent session parser and the published 1.8.40.0 cell (2026-12-31)

Two engine rounds closed the rs#1168 official cell:

- **rs#1190 (1.8.39)** — the shared `SessionOracle::open_wire` /
  `parse_token_wire` open path and `pub mask_for_wire_into` /
  `mask_advance_into` for in-process bindings; the precomputed
  `string_span_table` and `re_class` session tables; the boxed
  `DenseCache` edit frame; `#[inline]` on the frontier machine and its
  hot helpers. Receipt:
  [the mask-step floor receipt](../benchmarks/published/results/2026-12-31-mask-step-floor.md).
- **rs#1195 (1.8.40)** — one session-owned persistent `PortableParser`
  living for the session's lifetime (memo cache, arena borrow, tables
  and probe box kept in place; the per-step construct/teardown removed);
  a cheap machine-path step reset for the certified combinator class;
  and the `Re`-class ASCII bitmap precomputed in the session table for
  the probe's EOF mark (replacing the per-evaluation 128-byte class
  scans). Receipt:
  [the persistent-parser receipt](../benchmarks/published/results/2026-12-31-mask-step-persistent-parser.md).

Candidate build against the 1.8.40 engine (shared host, load 13–26;
official `constrained_decode_bench.py`, interleaved A/B against the
published 1.8.39.0 wheel, µs/token): 32k 0.92 vs 1.08 median; 128k 1.19
vs 1.48 median.

**Published 1.8.40.0 wheel** (PyPI cp39-abi3; fresh venv; official
bench, one subprocess per engine, median of 28 steps; shared host load
36–38 at 32k and 33–67 at 128k):

| vocab | parsanol 1.8.40.0 min / median | xgrammar 0.2.9 min / median | llguidance 1.9.1 min / median | compile (parsanol) | peak RSS (parsanol) |
|---|---:|---:|---:|---:|---:|
| 32k (8 legs) | **0.83 / 0.92 µs** | 1.00 / 1.08 | 7.38 / 7.50 | 46–52 ms | 46–49 MB |
| 128k (24 legs) | **1.12 / 1.35 µs** | 1.29 / 1.42 | 20.46 / 20.62 | 183–626 ms | 131–148 MB |

At 128k the 24 legs ran in three 8-leg blocks as the host load climbed
(33–50, 41–48, 59–67): parsanol block medians 1.375, 1.27, 1.38 µs
(xgrammar 1.42, 1.38, 1.44); 10 of the 24 legs read 1.12–1.29 µs.
xgrammar compiles faster (7.5–14 ms at 32k, 28–215 ms at 128k) and uses
more memory (237–274 MB); llguidance is 8.2× behind at 32k and ~15× at
128k. Receipt:
[the published 1.8.40.0 receipt](https://github.com/parsanol/parsanol-python/blob/main/benchmarks/receipts/2026-12-31-mask-step-1.8.40.md).

### The mask engine core on 1.8.41 (2026-12-31)

The 0.83 / 1.02 µs/token engine-core figure in the 2026-12-29 class-leaf
receipt was measured on the 1.8.32 line, before the rs#1190/rs#1195
mask rounds. Re-measured in-crate on the 1.8.41 engine (`f50ecf9`) with
the same `perf_mask_step_medians` probe (the #1091 profile, 7 invocations
at 32k / 10 at 128k): **32k 0.583 µs/token** (583 ns median; runs
583–708) and **128k 0.708 µs/token** (708 ns median; runs 708–750) —
1.43× / 1.44× below the 1.8.32-line 0.83 / 1.02 figure. Receipt:
[the engine-core receipt](../benchmarks/published/results/2026-12-31-mask-engine-core-1.8.41.md).

### The same-host constrained table (refreshed 2026-12-31 with llguidance 1.11.0, rs#1228)

All three mask engines in one session on the receipt host
(`constrained_decode_bench.py`, 28-step json trajectory, 2 legs per
vocab, median µs/token; host load 213–236, recorded in the receipt;
parsanol 1.8.41.1 published wheel, xgrammar 0.2.9, **llguidance
1.11.0** — superseding the llguidance 1.9.1 column below):

| vocab | parsanol 1.8.41.1 (published py binding) | xgrammar 0.2.9 | llguidance 1.11.0 | verdict |
|---|---|---|---|---|
| 32k | **1.02 µs** | 1.15 µs | 7.50 µs | **win** vs xgrammar (1.12×); **win** vs llguidance (7.35×) |
| 128k | **1.58 µs** | 1.62 µs | 30.06 µs | **parity** vs xgrammar (0.97×, inside the ±10% band); **win** vs llguidance (18.98×) |

Per-leg mask µs/token: 32k parsanol 0.92 / 1.12, xgrammar 1.17 / 1.12,
llguidance 7.54 / 7.46; 128k parsanol 1.33 / 1.83, xgrammar 1.83 / 1.42,
llguidance 26.75 / 33.38. Compile (wall under the loaded host): parsanol
1.88 s (32k) / 6.56 s (128k) `mask_open`, xgrammar 0.36 / 0.65 s,
llguidance 1.29 / 3.32 s; peak RSS: parsanol 51 / 142 MB, xgrammar
257 / 291 MB, llguidance 42 / 94 MB. llguidance 1.11.0 at 128k reads
30.06 µs against 21.54 µs cited for 1.9.1. (Read with the string-span
mask defect recorded in "The industry ruler" below: since 1.5.18.0 the
`json-artifact.json` mask disallows 10 of the 28 trajectory bytes and
`constrained_decode_bench.py`'s parsanol branch never checked them, so
parsanol's per-step cost here is measured on a degenerate mask.) Receipt:
[the constrained refresh](../benchmarks/published/results/2026-12-31-maskbench-constrained-refresh.md).

The previous 2026-12-31 session (llguidance 1.9.1 column 7.50 / 21.54
µs; parsanol 1.8.41.0 2.00 / 2.46 µs; host load 183–218) is preserved
in
[the same-host head-to-head](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md);
its per-leg wall detail (128k xgrammar 3.92 / 1.46 µs, parsanol
1.79 / 3.12 µs; 32k parsanol 2.17 / 1.83, xgrammar 1.12 / 1.12,
llguidance 7.46 / 7.54; compile parsanol 1.42 / 4.82 s, xgrammar
0.39 / 0.07 s, llguidance 1.06 / 2.56 s; peak RSS parsanol 54 / 145 MB,
xgrammar 232 / 260 MB, llguidance 42 / 95 MB) is the record for that
session.

The 2026-12-27 same-host session at engine 1.8.26.0 (the ctypes-binding
wheel, before PyO3) read parsanol 6.83 / 18.46 µs/token on the same
comparator pair.

## Constrained decoding — the `mask_open` compile latency (rs#1206, 2026-12-31)

`mask_open` used to compile the vocabulary twice — Python `json.dumps`
of every `(id, text)` pair (19 ms at 32k, 77 ms at 128k) and the engine
parsing it back into a `serde_json::Value` tree — and then built the
quotient trie with per-node hash maps and a dense subtree mask per
shallow subtree (18 MB at 128k). Engine parsanol-rs#1217 (`1b20669f`):
`SessionOracle::open_with_vocab`/`wire_len` (additive), a streaming
`parse_token_wire`, a single-pass hash-indexed trie build and lazy
subtree masks; binding parsanol-python#197: the compiled open reads the
`(id, text)` list straight through the CPython sequence API (wire path
kept as the fallback). Targets: **≤ 25 ms at 32k, ≤ 100 ms at 128k**.

Candidate build, `mask_open` decomposition (thread CPU, minimum over legs;
shared host load ~190):

| vocab | build | pairs list | Python wire | engine open | total |
|---|---:|---:|---:|---:|---:|
| 32k | published 1.8.40.0 | 2.3 ms | 19.0 ms | 24.6 ms | 55.1 ms |
| 32k | engine #1217 + binding #197 | 2.3 ms | — | 2.9 ms | **6.7 ms** |
| 128k | published 1.8.40.0 | 8.6 ms | 77.5 ms | 101.8 ms | 212.5 ms |
| 128k | engine #1217 + binding #197 | 8.6 ms | — | 10.9 ms | **24.9 ms** |

Engine-only (JSON-wire open, candidate engine): 5.0 ms (32k) / 19.2 ms
(128k) native; with the Python wire 25.3 / 96.6 ms — the binding change
is required for the 32k box. Official `constrained_decode_bench.py`
legs (load 100–160): candidate compile 82–120 ms (32k) / 534–868 ms
(128k) vs baseline 560–1787 / 2764–2972 ms; peak RSS 28.7–29.1 MB vs
50.6–54.2 MB (32k) and 55.6–56.1 MB vs 144.3–147.6 MB (128k). Wire
byte-identical to 1.8.40.0 across 41 prefixes at both vocabularies; the
published-wheel confirmation is in the next subsection. Receipt:
[the mask-open compile receipt](../benchmarks/published/results/2026-12-31-mask-open-compile.md).

### The published-wheel confirmation (2027-01-01, 1.8.42.0 wheel)

On the published PyPI wheel **parsanol 1.8.42.0** (engine 1.8.42,
`parsanol-1.8.42.0-cp39-abi3-macosx_11_0_universal2.whl`, sha256
`566512027ec03dc01858d5e1f6b04fefc6742ab3fa9ba13fa50274ffb045eafb`;
parsanol-py release run 53000620969, parsanol-py#197 in the line),
`mask_open` reads **9.24 ms at 32k** (box ≤ 25 ms) and **29.44 ms at
128k** (box ≤ 100 ms) calling-thread CPU, minimum over 4 interleaved
fresh-process legs (shared host load 168–200; fresh Python 3.10.5 venv,
`_native_ready()` True, xgrammar 0.2.9, llguidance 1.9.1). The published
1.8.40.0 wheel in the same window reads 57.34 / 236.49 ms (the candidate
build read 6.7 / 24.9 ms). Official `constrained_decode_bench.py` legs
(wall, load 154–171) read **9.1 ms min (32k) / 77.2 ms min (128k)**
with peak RSS **28.3–28.5 / 55.0–55.4 MB**, vs 302.7 / 818.0 ms and
52.3–53.2 / 141.6–145.5 MB on 1.8.40.0. The separate rs#1241 mask
string-span defect affects the mask contents, not `mask_open`'s compile
timing. Receipt:
[the published-wheel mask-open receipt](../benchmarks/published/results/2027-01-01-mask-open-compile-published-1.8.42.0.md).

## Constrained decoding — the official-cell margin under host load (rs#1207, 2026-12-31)

The official JSON trajectory repeats the previous step's mask on 14 of
its 28 steps, yet every step zero-filled and allocated a vocabulary-wide
wire (4 KiB at 32k, 16 KiB at 128k). Engine parsanol-rs#1224
(`c7f0e50e`): `SessionOracle::mask_for_wire_update` /
`mask_advance_wire_update` report `MaskWireUpdate::Unchanged | Changed |
Untracked` and keep the mask's nonzero words in the session
(`write_mask_wire` writes zeroes plus those words only; past 512 nonzero
words the session untracks to the direct path), and cached subtree masks
are kept sparse. Binding parsanol-python#199 (`a0886e1`): an unchanged mask returns
the cached immutable `bytes` object (no allocation, zero-fill or free);
a changed one is written by `write_mask_wire`. Targets: hold **32k
median ≤ 0.85** and **128k median ≤ 1.20 µs/token** at load 33–67.

Measured with the shared host at load 170–410 (the load 33–67
acceptance run and the published-wheel re-measure were not obtainable
this session; they follow the release train):

- Engine-only: unchanged steps 208–708 ns vs 375–834 ns direct at 128k;
  changed steps within noise of direct.
- Warm A/B (`floor_ab.py`, load ~410): 32k pass medians 625–709 vs
  708–771 ns; 128k 708–750 vs 792–958 ns; pooled wall min 291 vs 375 /
  291 vs 541 ns.
- Official-shape single-pass legs: 32k (10 legs/side, load 173–178)
  leg-median median **0.96** vs **1.06 µs** (pooled step median 1.00 vs
  1.17); 128k unchanged per-step medians **0.38–1.04** vs 0.62–1.10 µs
  with changed steps equal, leg medians noisy with preemption (1.52 vs
  1.73 at load 328–339; 1.48 vs 1.62 at load 169–172).
- Wire byte-identical to 1.8.40.0 across 41 prefixes at 32k and 128k;
  compile and peak RSS unchanged (rs#1206 win intact), session state
  +32 KiB at 128k. The first tracked build leaked one wire per changed
  step through PyO3's deferred reference pool on the fastcall path; the
  cached reference is now a raw owned pointer with direct refcounting
  (RSS flat over 40 000 alternating steps). Receipt:
  [the mask-cell margin receipt](../benchmarks/published/results/2026-12-31-mask-cell-margin.md).

## Constrained decoding — the multi-session concurrency receipt (rs#1230, 2026-12-31)

The batch-serving axis: N = 32 concurrent `SessionOracle` sessions driven
by W = 1, 2, 4, 8 worker threads over the official JSON artifact at 32k
and 128k vocabulary (28-step trajectory, fixed-duration legs, 3
interleaved rounds), against xgrammar 0.2.9 and llguidance 1.11.0
(Python 3.11, published wheel 1.8.41.1) under the same protocol. Every
leg records the host load and the process CPU (effective parallelism
`par` = CPU s / wall s): the shared host ran at load 205–650 and
delivered **0.01–0.34 cores** to the legs, so throughput is reported
with its `par` and the measured scaling ratio is the host-share ratio,
not an engine certificate.

| step, 32k (published 1.8.41.1, compiled binding) | W=1 | W=2 | W=4 | W=8 |
|---|---:|---:|---:|---:|
| masks/s (median of 3 rounds) | 27,136 | 35,729 | 92,032 | 101,814 |
| scale vs W=1 | 1.00× | 1.32× | 3.39× | 3.75× |
| advance µs (median) / CPU µs per mask | 0.79 / 1.27 | 0.79 / 1.25 | 0.75 / 1.13 | 0.75 / 1.13 |
| effective parallelism `par` | 0.03 | 0.04 | 0.11 | 0.12 |

| step, 128k (published 1.8.41.1, compiled binding) | W=1 | W=2 | W=4 | W=8 |
|---|---:|---:|---:|---:|
| masks/s (median of 3 rounds) | 15,043 | 28,582 | 48,941 | 183,608 |
| scale vs W=1 | 1.00× | 1.90× | 3.25× | 12.21× |
| advance µs (median) / CPU µs per mask | 0.96 / 1.39 | 0.96 / 1.41 | 0.96 / 1.45 | 0.92 / 1.31 |
| effective parallelism `par` | 0.02 | 0.04 | 0.08 | 0.24 |

- **No shared lock on the step path** (engine audit in the receipt):
  every stepping method takes `&mut self` over per-session state (the
  persistent parser, arena, quotient trie, root index, frontier and
  scratch buffers); the shared decoded artifact and tables are immutable
  `Arc`s; the crate's only locks are the open-path `grammar_cache`
  mutex and the VM front door, which the mask step never reaches. The
  parity pin `concurrent_sessions_match_the_serial_wire` (8 threads,
  both open paths) holds byte-identical wires to the serial reference;
  the mask wire is unchanged.
- **Per-step cost is flat from W = 1 to W = 8** at both vocabularies
  (parsanol advance 0.75–0.79 / 0.92–0.96 µs, CPU 1.13–1.45 µs; the
  ctypes C-ABI row 2.1–2.7 µs; xgrammar 1.25–1.62 µs; llguidance
  7.6–25.4 µs) — the same band as the quiet-host receipts, with no
  queueing or contention inflation. The measured wall scaling at W = 8
  (parsanol 3.75× / 12.21×, ctypes 3.54× / 4.07×, xgrammar 3.21× /
  5.29×, llguidance 5.97× / 8.75×) is exactly `par / cpu_us_per_mask`:
  the host's CPU-share grant grew with the thread count (a GIL-bound
  pure-Python control shows the same share growth), and the 1-core GIL
  ceiling was never reached.
- **What blocks more scaling:** (1) this host's load — the 1–8-thread
  grid got 0.01–0.34 cores; (2) the compiled binding holds the GIL
  across `mask_step`/`mask_advance` on GIL interpreters (the
  parsanol-python#183 report measured 1.01× on GIL 3.14 vs 3.68× on
  free-threaded 3.14t at 4 threads on a quiet host), while the ctypes
  fallback releases the GIL per call at ~1.3–1.9 µs extra per call;
  (3) the published 1.8.41.1 wheel's `mask_open` builds the vocabulary
  JSON wire in Python (GIL-held; removed by parsanol-python#197,
  rs#1206) — 1–2 s at 32k / 4–19 s at 128k per open on this host
  against xgrammar's 26–45 ms compile and llguidance's 20–55 ms
  matcher compile.
- **Engine probe** (in-crate Rust threads over `SessionOracle`, N = 16
  sessions, 200 passes, one process per leg): step 87,971 → 180,468 →
  310,793 → 864,925 masks/s at 32k and 65,448 → 189,574 → 266,439 →
  770,704 at 128k (W = 1/2/4/8; 9.83× / 11.78× at W = 8, at 0.20–0.85
  useful cores; advance median 0.625 / 0.750 µs against the engine-core
  0.583 / 0.708 µs); open 238.7 → 1,192.7 opens/s at 32k (`binding`)
  and 8.3 → 63.1 at 128k.
- Receipt: [the multi-session concurrency receipt](../benchmarks/published/results/2026-12-31-mask-concurrency.md).

## Constrained decoding — runtime grammar evolution (rs#1231, 2027-01-01)

Agentic tool calling changes the tool schema mid-generation. The engine
gains a live session update: `SessionOracle::update` / `update_wire` /
`update_wire_into` and the C ABI `parsanol_mask_update` re-target a live
`SessionOracle` to a new artifact entry over its committed prefix — the
session's retained packed vocabulary rebuilds the quotient trie for the
new grammar, the committed prefix is re-validated (a prefix the new
grammar rejects fails loudly with the byte position and the session stays
on its old grammar), and the session is primed exactly as a fresh
`mask_open(new)` stepped at that prefix: the next mask is byte-identical,
every word, to fresh open + prefix replay.

Scenario (`benchmarks/published/schema_update_bench.py`, 16 committed
tool-schema versions `tool_v00` .. `tool_v15` — version k adds a tool and
an args field): K = 15 updates, committed prefix growing along a tool call
(`trajectory`) or pinned at the tool-value opener (`tool`, the mask gains
the added tool's literal token on every update); calling-thread CPU, 5
legs (75 samples per cell); host load 272–348:

| vocab | parsanol candidate update p50 / p95 | published 1.8.41.0 reopen p50 / p95 | GramDelta (own) p50 | llguidance p50 | xgrammar p50 |
|---|---:|---:|---:|---:|---:|
| 32k | **4.23 / 7.20 ms** | 50.60 / 54.19 ms | 3.1–3.9 ms | 42–53 ms | 360–560 ms |
| 128k | **21.46–23.43 / 28.91–29.43 ms** | 203.20 / 220.74 ms | 3.1–3.9 ms | 42–53 ms | 360–560 ms |

The comparison columns are GramDelta's published first-seen grammar-update
p50 baselines (arXiv:2611.32807). At 32k the update is 10–12.5× faster
than llguidance and 85–132× faster than xgrammar, ~1.1–1.4× behind
GramDelta's own number; at 128k ~2× faster than llguidance and 15–26×
faster than xgrammar, ~5–7.5× behind GramDelta. Profile
(`schema_update_probe`): the update is the quotient-trie rebuild over the
retained vocabulary — 4.1 ms (32k) / 17.9–21.3 ms (128k) of which the
artifact JSON decode is 0.13 ms and the committed-prefix replay 10–11 µs;
the remaining gap to GramDelta is the rebuild. Candidate numbers are the
engine branch's release cdylib over the ctypes binding; the published-wheel
confirmation follows the release train. Receipt:
[the runtime-grammar-updates receipt](../benchmarks/published/results/2027-01-01-runtime-grammar-updates.md).

## Constrained decoding — forced-token / jump-forward detection (rs#1229, 2027-01-01)

The mask session now reports forced runs: `SessionOracle::mask_advance_forced_into(token, max_forced, out) -> Result<ForcedRun, usize>` (engine parsanol-rs#1245, additive) appends the token, then the tokens the grammar forces until the next branching state or the cap, writing the plain mask at the final state; `ForcedRun` carries the forced token ids, the forced byte/char prefix, the count and `truncated`. Forced detection rides on the mask builds it replaces — one ordinary build per forced state with the trie marks logged, the longest common prefix of the allowed tokens read off the marks (no extra parse; `forced_fills()` reports the builds) — and the accumulated forced bytes are tokenized greedily (canonical longest-match). The plain mask wire is byte-identical; C ABI `parsanol_mask_advance_forced_into`; binding parsanol-python#204.

MaskBench-class sample (bench-local schema→PARG emitter subset, 120 schemas / 128 instances, Llama-3.1 tokenizer, deterministic greedy model driving both engines; llguidance 1.9.1 same sample):

| metric (common 128 instances) | parsanol | llguidance 1.9.1 |
|---|---:|---:|
| emitted tokens | 5436 | 4842 |
| forced tokens | 1776 | 1180 |
| forced-token share | **32.7%** | 24.4% |
| forced bytes / bytes | 43.5% | 39.7% |
| model calls | 3660 | 3662 |
| model calls skipped vs greedy baseline (4846) | **1186 (24.5%)** | 1184 (24.4%) |

Cost, thread CPU at load 442–524: forced steps 3788 calls / 10583 mask builds (3788 call-ending + 6795 forced-state builds) / 2.454 s = 232 µs per build and 451 µs per emitted token; plain advance chain 4846 calls / 4846 builds / 2.265 s = 467 µs per call. +8.4% mask CPU for the same instances while emitting 12.2% more tokens (finer forced runs); each skipped model step costs 160 µs of extra mask CPU against a full model forward pass. The target (≥ llguidance's 12.1–12.7% MaskBench figure) is met on the sample by both engines (llguidance reads 24.4% here: the emitter subset is literal-heavy, so the same-sample llguidance run is the comparator). Receipt:
[the forced-token receipt](../benchmarks/published/results/2027-01-01-forced-tokens.md).

Note (rs#1241, see the honesty clause above): the 1.8.41.1 wheel
measured here carries the degenerate string-interior mask, so its
per-step costs are a same-both-sides concurrency measure, not the
corrected-mask cell.

## Constrained decoding — the mask ABI accepting bit (rs#1237, 2027-01-01)

The stop-token policy needed to know whether the current prefix parses
fully. Before the bit the adapters ran a full-prefix parse per step
(`ParsanolMaskSession.is_accepting()`, 16 µs min / 43–47 µs median per
step in the py#198 receipt). The engine now reports the verdict the step's
own prefix parse already produced: `SessionOracle::prefix_accepting()`
(engine parsanol-rs, additive) and the C ABI `parsanol_mask_accepting`
(`1` accepting, `0` not, null → `PARSANOL_ERROR_NULL_POINTER`), with the
mask wire unchanged (byte-identical to the stateless oracle, pinned by the
differential tests); the same round rejects an invalid `Re` terminal at
every open path with the named `PargError::InvalidRegex` instead of opening
a silently-dead session. Binding parsanol-python exposes
`parsanol._ffi.mask_accepting(handle)` on the ctypes and compiled paths.

The `constrained_decode_bench.py` 28-step document trajectory at 32768
tokens (thread CPU, 12 interleaved rounds, host load 68–102):

| per-step probe | min | per-session median | median (all) |
|---|---:|---:|---:|
| old `is_accepting()` full-prefix parse | 23.208 µs | 47.938 µs | 47.291 µs |
| `PargArtifact.parse` alone | 17.583 µs | 37.990 µs | 40.438 µs |
| `parsanol_mask_accepting` (ctypes) | 1.833 µs | 3.875 µs | **3.917 µs** |
| PyO3 `mask_accepting` (compiled) | 1.041 µs | 1.781 µs | **1.917 µs** |

Per-step probe cost removed: 47.291 → 1.917 µs median (96.0%) compiled,
3.917 µs (91.7%) ctypes; the combined compiled advance + query step is
9.271 µs median (3.000 µs min). Over the full 91-byte document (accepting
flips true at the final `}`) the old probe median is 40.687 µs against
1.666 µs compiled / 3.146 µs ctypes. Every timed step asserts parity with
a full prefix parse; the engine, C ABI and binding differential tests pin
the bit at accepting and non-accepting prefixes and the wire
byte-identical. Receipt:
[the mask-ABI accepting receipt](../benchmarks/published/results/2027-01-01-mask-abi-accepting-1237.md).

## Constrained decoding — the string-scan kernel fix (rs#1241, 2026-12-31)

The whole-string scan kernel (`as <name>`, rs#574 option A) stopped
recording progress past the boundary when it failed on the input end:
`parse_named_string_span_resumed` returned early without updating
`max_end_pos` or the probe's `early_live`, so the mask oracle treated
JSON string interiors as dead. On the bench vocabulary `{` allowed only
`[9, 10, 13, 32, 125]` (the opening quote masked out) and `{"k` only
token 34; the 28-step trajectory was disallowed at 10 steps. The fix
records `break_pos` into `max_end_pos` and sets `early_live` when a
scan crosses the boundary, extends the completion certificate to the
kernel's exact single-byte continuation set (quote, escape byte,
interior codepoints plus a non-ASCII-all flag), and removes the unsound
quote-only root filter and child prune. `constrained_decode_bench.py`
now asserts the trajectory token's allowed bit for parsanol too.

Corrected mask (tests in `parsanol/src/constrain.rs`): `{` →
`[9, 10, 13, 32, 34, 125]`; `{"k` → every id ≥ 32; the 28-step DOC
trajectory allowed at all 28 steps; the masked `string_span.json`
conformance walk 9/9. Measured on the fixed engine build (1.8.42 +
rs#1241, scratch build under parsanol-python main, host load 230–330;
the pre-fix arm is the published 1.8.41.0 wheel): controlled per-step
A/B 32k **1.50 µs/token** overall (string-interior steps 3.08 vs 0.67
degenerate; other steps 1.17 vs 1.08) and 128k **1.58 µs/token** (3.54
vs 0.88; 1.29 vs 1.25); official-cell legs 32k 2.46 min / 3.25 median
µs and 128k 3.63 / 7.25 µs (xgrammar 1.04 / 1.42 minima, llguidance
7.46 / 21.63 minima). The corrected mask loses to xgrammar (2.4× / 2.6×
on minima) and beats llguidance (3.0× / 6.0×); compile and RSS include
the rs#1206/#1207 binding wins (28–29 / 54–55 MB RSS). Wire format
unchanged; the string-interior wire bytes change (corrected), the
session and stateless oracles stay byte-identical. The published-wheel
re-measure follows the next all-runtimes train (1.8.43). Receipt:
[the mask string-span fix receipt](../benchmarks/published/results/2026-12-31-mask-string-span-fix-1241.md).

## Constrained decoding — JSON Schema and regex lowering to PARG (rs#1227, 2027-01-01)

The MaskBench front door: JSON Schema (the 2020-12 subset JSONSchemaBench
/ MaskBench uses, plus the draft-04/06/07 spellings the corpus carries)
and bare regexes lower to a checksummed PARG artifact usable by
`SessionOracle` / `mask_open` and `parse` in every runtime
(`parsanol::jsonschema`: `lower_source`, `lower`, `lower_to_json`,
`regex_to_parg`; C ABI `parsanol_jsonschema_to_parg` /
`parsanol_regex_to_parg`; wasm `jsonschemaToParg` / `regexToParg`).
Constructs outside the exact subset fail loudly with their schema
pointer; the grammar budgets are explicit (schema ≤ 128 KiB, ≤ 8,192
rules, source ≤ 2 MB).

Differential conformance against the dataset's oracle (Python
`jsonschema` 4.23.0 `validator_for` + `FORMAT_CHECKER`): the committed
158-task MaskBench sample pins 135 lowered / 23 unsupported, **482 test
instances, 0 mismatches**; the full 11306-task census
(9712 lowered, 1594 unsupported, 32603
instances) is **0 mismatches**, with the unsupported-construct table and
lowering-latency distribution in the receipt.

JSON Schema lane bench (`json_schema_lane_bench`, thread CPU, shared
host load 24.3; the census lowering pass runs 16 worker
threads): lowering the representative lane schema
154060.3 µs; `mask_open` (min of 3) **14653.7 µs at 32k**
and **40407.6 µs at 128k**; per-token mask step
`mask_for_wire_into` **1111.61 µs/token at 32k** (mean,
190 steps) and incremental `mask_advance_into`
**1102.28 µs/token**; peak RSS 201392 KiB. Corpus
lowering (census, thread CPU): mean 32.5 ms, p95 116.3 ms,
max 17774.0 ms per lowered schema. Receipt:
[the JSON Schema lowering receipt](../benchmarks/published/results/2027-01-01-jsonschema-lowering.md).

## The industry ruler (MaskBench / JSONSchemaBench) — rs#1228, 2026-12-31

The industry's constrained-decoding ruler is **JSONSchemaBench** and
its isolated mask-computation component **MaskBench**
(guidance-ai/jsonschemabench, pinned commit
`9a94995b9279ae3af3aed4b2629172790b968d14`: 11,306 JSON Schema task
files, 143,978,678 bytes, 128,256-token Llama-3.1 vocabulary, TTFM =
grammar compile, TBM = per-token `compute_mask()` + `commit_token()`,
valid/invalid instances accepted/rejected). The harness
(`benchmarks/published/maskbench_bench.py`) consumes the MaskBench task
files, replicates the upstream runner's semantics, and runs xgrammar
0.2.9, llguidance 1.11.0 and the published parsanol wheel in one
session on one host over the deterministic 200-schema sample
(`benchmarks/published/maskbench/manifest-200.json`: proportional
stratified across the 15 upstream splits, seeded sha256 ranking, every
file's blob sha1 + sha256 pinned; the dataset has no licence so the
tasks are fetched, not committed). Receipt:
[the MaskBench ruler receipt](../benchmarks/published/results/2026-12-31-maskbench-ruler.md).

MaskBench ruler, 200-schema sample, **thread CPU** (min of 2 legs;
host load 276–659 — wall printed in the receipt), µs:

| metric | llguidance 1.11.0 | xgrammar 0.2.9 | parsanol 1.8.41.1 |
|:---|---:|---:|---:|
| TBM avg | 33.2 | 117.0 | pending rs#1227 |
| TBM p50 | 15.0 | 5.12 | pending rs#1227 |
| TBM p99 | 369.9 | 933.8 | pending rs#1227 |
| TBM p100 | 1,950.8 | 15.5k | pending rs#1227 |
| TTFM avg | 983.0 | 71.5k | pending rs#1227 |
| TTFM p50 | 688.0 | 1,719.2 | pending rs#1227 |
| TTFM p99 | 6,068.9 | 2.16M | pending rs#1227 |
| TTFM p100 | 8,690.2 | 5.38M | pending rs#1227 |
| tokens | 53,367 | 59,481 | pending rs#1227 |
| schemas | 200 | 200 | pending rs#1227 |
| passing | 165 | 184 | pending rs#1227 |
| compile error | 35 | 1 | pending rs#1227 |
| validation error | 0 | 15 | pending rs#1227 |
| invalidation error | 0 | 9 | pending rs#1227 |

Validity counters and the independent schema-validity check (every text
a mask accepted re-validated with `jsonschema` Draft 2020-12 +
FORMAT_CHECKER, the validator MaskBench's data was built with):
llguidance accepted **213 texts, 213/213 schema-valid (100 %)**, 0
validation / 0 invalidation errors on the 165 schemas it compiles;
xgrammar accepted 238 texts, **214/238 schema-valid (89.92 %)**, 24
invalid instances accepted on 9 schemas and 24 valid instances rejected
on 15 schemas — the same profile upstream reports for xgrammar's
default strict mode. xgrammar's TTFM tail is real on this sample too:
one schema (`Github_easy---o9925.json`) takes 5.38 s thread CPU, every
other ≤ ~1.2 s.

The **export/grammar lane** (31 exportable PARG conformance artifacts
with embedded tests, parsanol on the artifact vs xgrammar on the
exported EBNF vs llguidance on the exported Lark) found that the
`export` text is not directly consumable by the named targets: the
xgrammar EBNF root rule must be passed as `root_rule_name`
(`<entry>_entry`), and the llguidance Lark emits bare character
classes `[\x61-\x7a]`, a literal U+10FFFF, `/` inside classes, dotted
rule names, and single-char-lexeme loops that trip llguidance's parser
item limit. With the mechanical adaptations, xgrammar passes 31/31
artifacts (99/99 tests), llguidance 27/31; parsanol itself fails two
artifacts — a mask-oracle defect on multi-token whole-string `Named`
spans (`string_span`), and the byte-level-BPE vocabulary limit (1,352
Llama-3.1 ids decode to invalid UTF-8 alone; 0 tokens of the MaskBench
sample's 115,198 are affected, non-ASCII conformance tests are).

**The same string-span defect breaks the benchmark JSON grammar.**
`benchmarks/published/json-artifact.json` declares `string = ( %x22 … %x22 )
as string`; on the published 1.8.41.1 wheel the mask at prefix `{` masks
out the key's opening `"` and at `{"k` allows no string-interior
character, so **10 of the official 28-step constrained-decoding
trajectory bytes are disallowed** (40 of 91 overall). It shipped in
1.5.18.0 (2026-11-24, commit `e9be231`, rs#574 option A) — 1.5.16.0 has
it right — and `constrained_decode_bench.py`'s parsanol branch only
asserts a non-empty mask, so earlier receipts did not catch it (the
session-vs-stateless wire differential passes because both oracles share
the kernel: `parse_named_string_span_resumed` bypasses the `max_end_pos`
update). `benchmarks/published/mask_allowance_check.py` is the regression
pin. The rs#1227 lowering emits plain rules (no `as` spans) and the
ruler harness checks the allowed bit, so the MaskBench JSON Schema lane
is not exposed. The same-host constrained table above was measured on
this mask and is published as measured.

**Honesty clause.** The host was heavily loaded throughout (load
210–659 shared with other jobs): thread CPU is the comparator, wall
numbers and per-leg stability are published, and no quiet-host number
is claimed. The ruler run is the pinned 200-schema sample, not the
full 11,306 tasks. Losses publish with the profile: xgrammar's 5.38 s
TTFM tail and its 10 % schema-invalid accepted texts, llguidance's 35
compile errors, parsanol's string-span mask defect (which reaches the
benchmark JSON grammar itself), vocabulary losses and the
export dialect gaps above.

## Shaped-tree wire — the binary wire (rs#1172, 2026-12-30)

The shaped-tree parse door now also returns a binary `PSW1` wire
(`parsanol_parg_parse_binary` / `parsanol_parg_parse_prepared_binary`;
the JSON wire stays the default). The compiled PyO3 binding decodes it
straight into Python objects, and the engine encodes it on the parser
worker. Calling-thread CPU per call on the receipt host, interleaved
legs (load 27–31):

| lane | wire JSON → binary | 1.8.36 wheel cell | binary-wire cell | acceptance |
|---|---:|---:|---:|---|
| 1k | 3,476 → **1,574 B** (0.453×) | 22.29 µs (receipt 18.36) | **11.01 µs min** (repeats 9.28–11.13) | ≤ 12 µs **met** |
| 100k | 1,061,094 → **259,124 B** (0.244×) | 6.22 ms (receipt 6.05) | **3.32 ms min** | ≤ 4.5 ms **met** |

Python-side (cell − handoff) is **5.97 µs** at 1k (≤ 8 µs met) and
3.29 ms at 100k; the in-process JSON-wire leg of the same build reads
16.6–18.9 µs / 5.77 ms. Engine-side, binary encode is 5.22 µs vs
4.44 µs JSON at 1k and 1.70 ms vs 1.58 ms at 100k, on the worker.
Receipts:
[engine wire + probe](../benchmarks/published/results/2026-12-30-shaped-wire-floor.md)
and the Python harness receipt (`parsanol-python/benchmarks/receipts/2026-12-30-shaped-wire-floor.md`).

## Ruby Thread and Ractor scaling — the GVL released around the native parse (2026-12-26)

parsanol-ruby#773: the magnus extension held Ruby's GVL for the whole
native parse, so workers serialized (0.99×/0.99×/0.77× at 2/4/8 Ractors
on a 10-core Ruby 4.1.0 host). The derivation now runs under
`rb_thread_call_without_gvl` and the Ruby tree build after it
(the Nokogiri/json idiom):

| workers, 12 parses of 8 MB through one handle | before (1.8.22.0) | after |
|---|---|---|
| 4 Threads × 3 | **0.60×** vs serial | **2.92×** |
| 2 / 4 / 8 Ractors | 0.99× / 0.99× / 0.77× (the issue's receipt) | **2.57× / 2.64× / 6.07×** |

Identical trees from every worker. Receipt:
[the GVL release](../benchmarks/published/results/2026-12-26-ruby-gvl-release.md).

## Artifact load — the packed carrier (2026-12-15)

The load lane re-baked on the published 1.8.8.0 wheel with the packed
`.pargc` carrier: one subprocess per engine, 3 rotated legs, process
CPU the comparator (host load 530–700), peak RSS (`ru_maxrss`).

| engine (on the 9 KB JSON benchmark artifact) | load CPU (min over legs) | peak RSS |
|---|---|---|
| tree-sitter 0.25 (`require`, no artifact, no checksum) | **4.6 ms** | 42.8 MB |
| ANTLR 4.13.2 (runtime + lexer + parser) | 11.0 ms | 15.8 MB |
| **parsanol 1.8.8.0 packed (`.pargc`)** | **12.3 ms** | 17.4 MB |
| parsanol 1.8.8.0 JSON | 13.1 ms | 17.6 MB |
| Lark 1.3.1 (grammar build) | 41.7 ms | 23.2 MB |

parsanol sits at **ANTLR's parity** on load (CPU and RSS), 3.4× ahead
of Lark, behind tree-sitter's verification-free `require`. The
packed-vs-JSON A/B is **a wash on this 9 KB artifact** (import-dominated);
the packed carrier's win is on real-size artifacts —
[`docs/PACKED-ARTIFACTS.md`](../docs/PACKED-ARTIFACTS.md): the 364 KB
`ieee` artifact loads at **4.44 → 0.32 ms CPU (−93%)**, load plus first
use −31–37%. parsanol's load IS the checksum verification; no
competitor performs one. Receipt:
[the load-lane receipt](../benchmarks/published/results/2026-12-15-load-lane-pargc.md).

The 2026-12-16 load-lane cut (`parsanol-python#134`, the **1.8.9.1**
wheel) took `import parsanol` from 9.03 to 2.01 ms — stdlib imports
(`pathlib`, `typing`, `json`→`re`, `threading`) were 91% of the load —
and the timed region from 10.26 → **2.94 ms CPU** (min; median 10.86 →
3.29; RSS 16.9 → 14.4 MB) on the clean-venv A/B. The official harness on
the published 1.8.9.1 wheel reads: **parsanol-packed 4.1 ms** [4.1–4.7],
parsanol-json 4.5, antlr 15.4, lark 52.0, **tree-sitter 6.2** [6.2–12.5]
(this host; absolute values differ from the 2026-12-15 receipt's host,
but parsanol-packed is now **below tree-sitter's verification-free
`require`** while still verifying the checksum — the sha256 gate is
0.055 ms and untouched). Receipt:
[the load-lane cut](../benchmarks/published/results/2026-12-16-load-lane-cut.md).

### The same-host load table (2026-12-27, both sides)

`competitor_matrix.py load-packed 2` (2 rotated legs inside each of 2
invocations, a fresh process per engine per leg; process CPU the
comparator, peak RSS `ru_maxrss`; host load 149–160).

| engine (on the 9 KB JSON benchmark artifact) | load CPU (min over legs) | peak RSS |
|---|---|---|
| **parsanol 1.8.26 packed (`.pargc`)** | **3.2 ms** | 17.9 MB |
| parsanol 1.8.26 JSON | 4.4 ms | 18.2 MB |
| tree-sitter 0.25.10 (`require`, no artifact, no checksum) | 7.8 ms | 43.8 MB |
| ANTLR 4.13.2 (runtime + lexer + parser) | 18.1 ms | 18.1 MB |
| Lark 1.3.1 (grammar build) | 55.2 ms | 26.1 MB |

Verdicts (both sides, this run): parsanol packed **win** vs tree-sitter
(2.44×), **win** vs ANTLR (5.66×), **win** vs Lark (17.25×) — 3.2 ms
CPU while still verifying the artifact checksum. Receipt:
[the same-host head-to-head](../benchmarks/published/results/2026-12-27-same-host-headtohead.md).

### The same-host load table (2026-12-31, both sides)

`competitor_matrix.py load-packed 2` (2 rotated legs inside each of 2
invocations, a fresh process per engine per leg; process CPU the
comparator, peak RSS `ru_maxrss`; host load 180–183).

| engine (on the 9 KB JSON benchmark artifact) | load CPU (min over legs) | peak RSS |
|---|---:|---:|
| tree-sitter 0.21.1 (npm `require`, no artifact, no checksum) | **5.5 ms** | 45.7 MB |
| **parsanol 1.8.41.0 packed (`.pargc`)** | **7.9 ms** | 17.2 MB |
| parsanol 1.8.41.0 JSON | 8.2 ms | 17.3 MB |
| ANTLR 4.13.2 (runtime + lexer + parser) | 15.3 ms | 16.0 MB |
| Lark 1.3.1 (grammar build) | 45.9 ms | 26.0 MB |

Verdicts (both sides, this run): parsanol packed **win** vs ANTLR
(1.94×) and vs Lark (5.81×), **loss** vs tree-sitter's verification-free
`require` (1.44× slower, 7.9 vs 5.5 ms) — the 2026-12-27 session read
3.2 vs 7.8 ms on the 1.8.26.0 ctypes-binding wheel; the 1.8.41.0
wheel's `import parsanol` loads the compiled PyO3 `_native` extension
and is heavier (inside the lane's timed region: import + load +
`entry_names`). Receipt:
[the same-host head-to-head](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md).
The fix and the published-wheel re-measure are in the next section.

### The same-host load table (2026-12-31, published 1.8.41.1 wheel)

The 1.8.41.0 loss above was the Python import, not the engine load:
`import parsanol` on 1.8.41.0 eagerly imported the PyO3 `_native`
extension (a ~14 MB dlopen the packed load never uses — it runs through
the ctypes library) and `re` (for the schema-version regex). The fix
(parsanol-py#195, merged `188c550`; wheel 1.8.41.1, #196, merged
`5d37a62`, release run 52958279964 audited on ubuntu-22.04 / macos-15 /
windows-2022) resolves `_native` and the mask dispatch entries lazily
and parses schema versions without `re`; `import parsanol` +
`from_path(.pargc)` imports neither. Engine 1.8.41 and the C ABI are
unchanged. (The 2026-12-27 3.2 ms 1.8.26.0 read came from a venv whose
editable-install `.pth` finder hooks preloaded `re` at startup; on a
clean venv the 1.8.26.0 ctypes wheel imports like 1.8.41.0 — 7.76 vs
8.12 ms total at host load ~101.)

`competitor_matrix.py load-packed 2` (three invocations per wheel,
alternating the 1.8.41.1 and 1.8.41.0 venvs in one window; 2 rotated
legs per invocation; process CPU min over legs, peak RSS `ru_maxrss`;
host load 287–312).

| engine (on the 9 KB JSON benchmark artifact) | 1.8.41.1 load CPU (min [range]) | peak RSS | 1.8.41.0, same window |
|---|---:|---:|---:|
| **parsanol 1.8.41.1 packed (`.pargc`)** | **3.8 ms [3.8–4.3]** | 15.0 MB | 9.2 ms [9.2–18.5] |
| parsanol 1.8.41.1 JSON | 4.5 ms [4.5–5.6] | 15.7 MB | 8.6 ms [8.6–17.5] |
| tree-sitter 0.21.1 (`require`, no artifact, no checksum) | 5.6 ms [5.6–8.7] | 45.2 MB | 4.7 ms [4.7–16.7] |
| ANTLR 4.13.2 (runtime + lexer + parser) | 14.4 ms [14.4–16.7] | 16.2 MB | 13.7 ms [13.7–39.3] |
| Lark 1.3.1 (grammar build) | 42.3 ms [42.3–48.7] | 23.0 MB | 47.4 ms [47.4–126.3] |

Verdicts (both sides, published 1.8.41.1, this run): parsanol packed
**win** vs tree-sitter's verification-free `require` (1.47×; the three
1.8.41.1 invocations paired 4.3 vs 5.6, 4.1 vs 7.3, 3.8 vs 8.7 ms —
tree-sitter's overall minimum in the window, from a 1.8.41.0
invocation, was 4.7 ms, still above 3.8), **win** vs ANTLR (3.79×),
**win** vs Lark (11.1×) — 3.8 ms CPU while still verifying the
checksum. The phase split on the published wheels: `import parsanol`
20.0 → 8.3 ms with the engine load (2.5 ms) unchanged at this load;
on a lower-load window the same code read 2.6 ms import + 1.0–1.2 ms
load (3.79–3.82 ms total). Receipt:
[the artifact-load receipt](../benchmarks/published/results/2026-12-31-artifact-load-1.8.41.1.md).

## Operational receipts and linearity budgets (rs#1011)

`benchmarks/receipts/run.py` is the one-command harness for operational
receipts: artifact load (small JSON artifact + large synthetic
EXPRESS-sized artifact, JSON and packed `.pargc`, fresh subprocesses with
peak RSS and cold-start allocations), full parse (JSON corpus +
EXPRESS-sized grammar), state-atom grammars, incremental edits, and error
recovery. `benchmarks/budgets.json` pins the documented regression
budgets (load ms/KB, tokens/s floors, incremental delta latency ceilings,
large-grammar linearity); CI
([`benchmark-receipts.yml`](../.github/workflows/benchmark-receipts.yml))
fails on a budget regression and publishes the JSON receipt as the
`benchmark-receipts` artifact. Dated summary:
[the 2026-12-18 receipt](../benchmarks/published/results/2026-12-18-benchmark-receipts.md).

See [`benchmarks/receipts/README.md`](../benchmarks/receipts/README.md) for
the lanes, fixture hashes, token definition and per-runtime matrix.

### Compile-time metadata off the runtime path (1.8.15, 2026-12-18)

The envelope's compile-time fields (`lint`, `source`, `docs`, `tests`)
are skipped on sealed JSON loads (raw JSON slices, decoded only on a
metadata accessor), carried as lazy blocks by packed index format 2, and
removable via `PargArtifact::strip_metadata_json` (+ the
`parg.lint-meta` sidecar, parsanol-ruby#650). On the sealed EXPRESS
artifact (1,140,235 B; ~940 KB lint) the process-CPU min-of-15 probe
reads: pre-#1009 equivalent **3.98 ms CPU / 46.3k allocs / 7.71 MB** →
skipping load **2.97 ms / 38.8k / 6.55 MB** (−25% CPU, −33% wall) →
stripped re-sealed JSON (183,638 B) **1.90 ms** → packed legacy
(1,076,587 B) **0.53 ms / 101 allocs** → packed stripped (127,409 B)
**0.065 ms / 70 allocs / 0.13 MB**. The unsealed 963 KB EXPRESS
artifact (canonical tier, metadata in the checksum payload) reads
6.36 ms; stripping it drops the load to 1.28 ms (JSON) and 0.045 ms
(packed). Documented cold-load ceilings: JSON `2 ms + 0.02 ms/KB`,
packed `0.5 ms + 0.002 ms/KB` (enforced by
`parsanol/tests/parg_load_budget.rs`, plus the small/medium/express
criterion bench `benches/artifact-load.rs`). Receipt:
[the artifact-metadata receipt](../benchmarks/published/results/2026-12-18-artifact-metadata-load.md).

### More receipts (2026-12-16 .. 2026-12-21)

These rounds landed on the 1.8.19/1.8.20 line without a section above; the files carry the measurements:

- [2026-12-16-boundary-edit-fast-path.md](../benchmarks/published/results/2026-12-16-boundary-edit-fast-path.md) — the item-level splice for boundary edits (200/200 trace steps on the fast path).
- [2026-12-18-benchmark-receipts.md](../benchmarks/published/results/2026-12-18-benchmark-receipts.md) — the load/parse/incremental/recovery budget receipt (parsanol 1.8.14).
- [2026-12-21-constrain-mask-value-free.md](../benchmarks/published/results/2026-12-21-constrain-mask-value-free.md) — the value-free constrained-decoding session parse and construction diet (rs#1040).
- [2026-12-21-keystroke-diet.md](../benchmarks/published/results/2026-12-21-keystroke-diet.md) — the incremental keystroke-step diet (#1052).
- [2026-12-27-mask-engine.md](../benchmarks/published/results/2026-12-27-mask-engine.md) — the constrained-decoding mask fixed-cost diet: the byte-indexed root walk and the session's precomputed parse tables (rs#1079).
- [2026-12-27-mask-frontier-resume.md](../benchmarks/published/results/2026-12-27-mask-frontier-resume.md) — the constrained-decoding boundary-frontier resume: the explicit-stack parse state at the first EOF observation persisted across steps (rs#1079).
- [2026-12-27-same-host-headtohead.md](../benchmarks/published/results/2026-12-27-same-host-headtohead.md) — the same-host head-to-head: every competitor and both parsanol engines measured in one session on one host, with explicit per-axis verdicts (rs#1101).
- [2026-12-27-mask-residual-diet.md](../benchmarks/published/results/2026-12-27-mask-residual-diet.md) — the constrained-decoding mask residual diet: the verified-definitive alternative-tail skip, the wire filled in place, the session tables moved (rs#1079).
- [2026-12-29-mask-class-leaf.md](../benchmarks/published/results/2026-12-29-mask-class-leaf.md) — the constrained-decoding mask step's merged class-leaf Alternative and class-leaf repetition bulk scan (rs#1079).
- [2026-12-30-mask-advance-contract.md](../benchmarks/published/results/2026-12-30-mask-advance-contract.md) — the incremental mask step (token delta, flat advance) and the PyO3 cell diet (rs#1168).
- [2026-12-31-mask-step-floor.md](../benchmarks/published/results/2026-12-31-mask-step-floor.md) — the constrained-decoding mask-step floor: the shared wire-open path, the precomputed string-shape / Re-class tables, the boxed cache edit frame and the inlined frontier machine (rs#1168, engine rs#1190).
- [2026-12-31-mask-step-persistent-parser.md](../benchmarks/published/results/2026-12-31-mask-step-persistent-parser.md) — the persistent session-owned `PortableParser`, the cheap machine-path step reset and the precomputed Re-class ASCII bitmap (rs#1168, engine rs#1195).
- [2026-12-31-mask-engine-core-1.8.41.md](../benchmarks/published/results/2026-12-31-mask-engine-core-1.8.41.md) — the constrained-decoding mask engine core on the 1.8.41 engine: 0.583 / 0.708 µs/token in-crate (rs#1213).
- [2026-12-31-same-host-headtohead-1.8.41.md](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md) — the same-host head-to-head refreshed on engine 1.8.41: every competitor and both parsanol engines in one session on one host, with explicit per-axis verdicts (rs#1213).
- [2026-12-31-mask-open-compile.md](../benchmarks/published/results/2026-12-31-mask-open-compile.md) — the constrained-decoding `mask_open` compile latency: direct vocabulary-list open, streaming wire decode, single-pass hash-indexed trie build and lazy subtree masks (rs#1206, engine rs#1217).
- [2027-01-01-forced-tokens.md](../benchmarks/published/results/2027-01-01-forced-tokens.md) — the forced-token / jump-forward step on the mask session: forced share 32.7% vs llguidance 24.4% on the same MaskBench-class sample, model calls skipped 24.5%, one mask build per forced state (rs#1229, engine rs#1245).
- [2027-01-01-mask-abi-accepting-1237.md](../benchmarks/published/results/2027-01-01-mask-abi-accepting-1237.md) — the mask ABI accepting bit: the per-step full-prefix probe (47.3 µs median at 32k) replaced by the accepting query (1.9 µs compiled / 3.9 µs ctypes), invalid regex rejected at open, mask wire unchanged (rs#1237).
- [2026-12-31-mask-cell-margin.md](../benchmarks/published/results/2026-12-31-mask-cell-margin.md) — the constrained-decoding official-cell margin: the tracked sparse mask wire (unchanged masks return the cached bytes, no wire materialisation) and sparse cached subtree masks (rs#1207, engine rs#1224).
- [2026-12-31-artifact-load-1.8.41.1.md](../benchmarks/published/results/2026-12-31-artifact-load-1.8.41.1.md) — the artifact-load lane on the published 1.8.41.1 wheel: the import/load split, parsanol-py#195's lazy `_native` and no `re`, and the same-host harness win vs tree-sitter (rs#1216).
- [2026-12-31-mask-concurrency.md](../benchmarks/published/results/2026-12-31-mask-concurrency.md) — the constrained-decoding multi-session concurrency receipt: N = 32 sessions on W = 1–8 threads over 32k/128k vocabularies, the engine audit (no shared lock on the step path), the parity pin, xgrammar 0.2.9 and llguidance 1.11.0 under the same protocol, and the host-load disclosure (rs#1230).
- [2027-01-01-mask-open-compile-published-1.8.42.0.md](../benchmarks/published/results/2027-01-01-mask-open-compile-published-1.8.42.0.md) — the constrained-decoding `mask_open` compile latency confirmed on the published 1.8.42.0 wheel: 9.24 / 29.44 ms thread CPU (box ≤ 25 / ≤ 100 ms), official harness 9.1 / 77.2 ms min (rs#1206).

## Arena memory — the EXPRESS schema and the SRL corpus (2026-12-30)

The arena memory round (rs#1170) lands every box without a per-frame
rollback (which re-parsed dropped memo entries, +23% VM steps):

| 21 KB `syntax.exp` (21,028 B) | base (a497085) | after | target |
|---|---:|---:|---:|
| VM normalized arena | 1,892,480 B (90.0x) | **406,625 B (19.3x)** | <=45x |
| VM raw arena | 951,512 B (45.2x) | **615,785 B (29.3x)** | <=30x |
| walker raw / normalized | 1,219,568 / 2,523,200 B | **694,153 / 402,465 B** | — |

| 136-file SRL corpus (9,131,341 B) | base | after | target |
|---|---:|---:|---:|
| raw arena sum | 474,362,496 B (51.9x) | **312,019,737 B (34.2x)** | <=40x |
| normalized arena sum | 550,766,656 B (60.3x) | **200,033,573 B (21.9x)** | <=35x |

The packed key+value 8-byte hash pool, the arena-shared canonical empty
arrays and empty hashes, the key-intern fix (9,538 -> 371 strings in the
walker), the direct `InputRef` spans, and an array-only in-place
bitset compaction at the VM parse end and the normalize boundary do
the work. The follow-up trims the compaction cost (bulk `copy_within`
runs, packed range stack, O(1) escape check, live-slot leaf-index
rebuild, and 35x memory-ratio / 15% dead-slot skip gates); the corpus
memory sums sit above the always-compact 5.1x / 32.6x because small
pools within 35x input skip compaction, and both still clear the boxes.
Content parity is 136/136 (raw and normalized, walker and VM);
`cargo test -p parsanol --lib --release` is 863 passed (final rebase
onto `a35b80c`, release 1.8.38 + #1188). Timing verdict: pre-rebase
interleaved A/B at load 58-89 read 21 KB schema thread-CPU total
911.7 -> 882.7 ms (-3.2%, no regression) and 136-file corpus total
6.33 -> 6.35 s (+0.27% mean, paired-leg median -1.2 ms) with user CPU
6.548 -> 6.512 s (-0.53%) — within the leg-to-leg spread. On the final
rebased tree the deterministic corpus retired instructions are
**88.68 B vs base 89.22 B (-0.61%)**; a second 4-leg A/B at load
68-99 read corpus total +3.2% / user +2.9% with a ±4% leg spread (the
two A/B rounds disagree in sign while instructions are lower than
base). The residual compaction marking pass is +0.26% instructions
pre-rebase (89.27 -> 89.50 B), offset after #1188; the earlier +3.7%
compaction regression is gone. Receipt:
[the arena-memory receipt](../benchmarks/published/results/2026-12-30-arena-memory-1170.md).

## Grammar fidelity — the ANTLR-port ledger (rs#1171, 2026-12-30)

Grammar fidelity is not a timing axis; it is the accounting of the PARG ports of
the grammars-v4 suite (plus the semalume-profile units) against the ANTLR
reference, kept in the `parsanol/grammars` ledger (`coverage/ledger.md`,
`coverage/ledger.json`). The rs#1171 round closed the last engine-fidelity
gaps with the engine change parsanol-rs#1182 (1.8.38) and two grammar-side
rounds; round 17 added the continuation-viability predicate `~`
(parsanol-rs#1222, 1.8.42; PARG frontend parsanol-ruby#816):

| round | change | ledger effect |
|---|---|---|
| parsanol/grammars#69 (round 16) | token captures inside `tokens { ... }` rule bodies bind like classic captures (engine rs#1182); the 32 semalume-profile token-layer-bound units swept | 18 improved and re-baked (bibtex 0→1/1, gherkin 2/20→20/20, moo 0/7→7/7, sql_tsql 4/20→13/20, plus asm_nasm, capnproto, clean, codeql, idl, json5, kotlin_kotlin, kql, modelica, properties, r, teal, terraform, thrift), 12 flat, 2 regressed (dylan −2, rexx −1; committed guard-lowered artifacts kept); ledger agree 3105 → 3170, mismatches 405 → 340, oracle-only 399 → 334, PARG-only 6 → 5, gap units 111 → 98 (13 cleared) |
| parsanol/grammars#70 (round 16 companion) | the 25 remaining units (18 tracked-gap possessive loop/optional or unbounded follow + 7 precedence-rewrite) | each carries a named `fidelity_gap_explicit` reason with per-unit accepted/checked counts, oracle-only counts and first examples; no new engine construct this round |
| parsanol/grammars#77 (round 17) | the engine's continuation-viability predicate `~` (`Atom::Viable`, rs#1222; PARG compiler parsanol-ruby#816): zero-width, succeeds iff the active continuation can complete the parse; the converter attaches it at the greedy loop/optional and ordered-choice decisions ALL(*) predicts over (mutually recursive rule alternatives excluded) | 12 tracked-gap units cleared and re-baked (alm 3→5/5, cowsel 8→10/10, cpl 10→11/11, creole 6→7/7, esolang_whenever 3→5/5, gtin 3→10/20 with agreement 13→20, jam 4→6/6, lcc 8→9/9, mumps 7→9/11 with agreement 9→11, pdn 1→3/3, scotty 0→1/1, vmf 0→1/1), mizar 8→9/10 (partial, re-baked); the other 12 units flat (committed artifacts kept; the no-guard baseline reproduces round 16 on all 25); ledger agree 3170 → 3195, mismatches 340 → 315, oracle-only 334 → 309, PARG-only 5 → 5, PARG accepted 2928 → 2953, gap units 98 → 86 (12 cleared). Digests re-baked for 19 non-target units whose parse tree changed under 1.8.42 (rs#1211 LR loop-tail rewind: 45 tree digests, 0 bound/outcome changes) |

Round 17 replay on the released 1.8.42 packages (rust crates.io `parsanol
1.8.42`, typescript npm `parsanol 1.8.420`, python PyPI `parsanol 1.8.42.0`,
ruby gem `parsanol 1.8.42.0`): 564 artifacts, 2,489 corpus cases, 1,862 tree
digests and 1,862 bound digests replay byte-identically across rust, python
and wasm (`node --stack-size=4000`: V8 runs wasm frames on its host stack,
~10 KB per nested probe, and pdn's example3 reaches probe depth 202); the
re-baked `~` grammars carry no embedded `test { ... }` block (the pure-Ruby
interpreter declines `~`), so `parg test` compiles and lints them and the
corpus replays exercise them. Caveat: the probe chain depth tracks the input
length (vmf's 44 KB example1 needs 1,434 nested probes — exact on the
native 64 MiB worker stack at the 2,048 cap; wasm hosts with a default
~1 MiB V8 stack reach ~100 levels).

4-runtime replay on the released 1.8.38 packages (rust crates.io `parsanol
1.8.38`, typescript npm `parsanol 1.8.380`, python PyPI `parsanol 1.8.38.0`):
564 artifacts, 2,495 corpus cases, 1,852 tree digests and 1,852 bound digests
replay byte-identically; `lite` and the grammar `parg test` over all 560
grammars are green in CI on both PRs.

Receipts (owning repo): [2026-12-30-round-16-token-captures.md](https://github.com/parsanol/grammars/blob/main/benchmarks/antlr-port/results/2026-12-30-round-16-token-captures.md),
[2026-12-30-round-16-adaptive-named-reasons.md](https://github.com/parsanol/grammars/blob/main/benchmarks/antlr-port/results/2026-12-30-round-16-adaptive-named-reasons.md)
and [2026-12-31-round-17-continuation-viability.md](https://github.com/parsanol/grammars/blob/main/benchmarks/antlr-port/results/2026-12-31-round-17-continuation-viability.md).

## Deterministic routing — the LR-lane loop rewind (rs#1211, 2026-12-31)

After the rs#1198 correctness fix (1.8.41), the LR lane refused every
repetition body it could not rewind — structured loop bodies and
non-ASCII `Ranges` classes — so the routing census fell from 61/90
conformance and 1831/2482 fleet rule sites on `LrRun` to 57/90 and
1759/2482. rs#1211 gives the machine the PEG loop's rewind: a
shift-preference conflict at a repetition tail becomes a loop-tail
attempt shift — the action's symbol id points at a synthetic
`Symbol::Ranges` sentinel entry in the LR table carrying the real
shifted symbol, the tail reduce and the body nonterminal, so the
public `LrAction`/`Symbol` shapes gain no variant. The shift tries one
iteration, and a failure before the body completes rewinds the parse
stack to the conflict state and applies the tail reduce. A completed
iteration commits, so a follower failure never rewinds a greedy loop;
ordered-choice conflicts keep the plain shift-preference commitment.
Structured body trees stay per-iteration (the class-run Span merge is
limited to span-shaped terminals), `Ranges` member misses rewind
instead of erroring, and multi-byte literal bodies wrap into one Span
body nonterminal. The classic bulk `ScanClass` run keeps priority for
an unlimited non-ASCII class-choice loop: the LR lowering refuses that
shape (`scan-class`), so the classic lowering keeps the ONE ScanClass
instruction the dispatch-shape gate pins.

| set | before (1.8.41) | after (rs#1211) |
|---|---:|---:|
| conformance | 57/90 | **63/90** |
| fleet | 1759/2482 | **1880/2482** |
| JSON | 0/5 | 0/5 |
| EXPRESS fixture | 0/128 | 0/128 |

The `loop-body` refusal class is gone (343 sites); the remaining
refusals are the documented classes (unsupported atoms / neg-lookahead,
capture-loop, unroll, ordered-choice shift/shift), and 26 fleet sites
sit on the classic `ScanClass` class-run lane for their non-ASCII
class-choice loops. Every affected rule parses byte-identically to the
reference walker (packrat differential and warm front-door parity
gates) and the F4 corpus gate and conformance suite are green. Receipt:
[2026-12-31-lr-loop-rewind-1211.md](../benchmarks/published/results/2026-12-31-lr-loop-rewind-1211.md).
## tree-sitter `grammar.json` → PARG importer — first tranche (rs#1232, 2026-12-31)

The importer at `tools/ts2parg/` reads a tree-sitter `grammar.json` (+
`node-types.json`) and emits the PARG edition-2 grammar source and, through
`parsanol parg compile`, its sealed compiled artifact; unsupported constructs
fail loudly by name (`ts2parg.py constructs`). The census over
tree-sitter-language-pack 2.4.0 (587 pinned languages, fetched 2026-12-31;
580 `grammar.json` files) lowers **267 mechanically** (45.5% of the 587
pinned, 46.0% of the 580 fetched), reports 313 unsupported with the first
named construct (`external_scanner` 265, `grammar_inheritance` 47,
`reserved_word_context` 1) and 7 unavailable upstream; ledger:
[`tools/ts2parg/coverage/ledger.md`](../tools/ts2parg/coverage/ledger.md).
The suggested JavaScript/Python/Rust tranche members declare external
scanners and cannot lower mechanically; the first tranche is JSON, Clojure,
Go, Java, Zig and C (upstream `test/corpus` cases + 3 seeded mutations each;
oracle = tree-sitter-language-pack 2.4.0 `has_error`; artifacts, per-case
corpus labels and parity in `tools/ts2parg/tranche/`):

| language | corpus | corpus agree | all cases | agree | false accept | false reject | timeout | stack |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| json | 6 | 6/6 | 24 | 24/24 | 0 | 0 | 0 | 0 |
| clojure | 110 | 109/110 | 440 | 433/440 | 4 | 3 | 0 | 0 |
| go | 69 | 44/69 | 273 | 226/273 | 3 | 44 | 1 | 0 |
| java | 109 | 70/109 | 436 | 349/436 | 1 | 86 | 15 | 289 |
| zig | 9 | 4/9 | 36 | 22/36 | 1 | 13 | 0 | 0 |
| c | 137 | 20/137 | 545 | 271/545 | 6 | 268 | 16 | 0 |

Shape where the mapping is 1:1 (JSON — no aliases, no word-keyword
extraction): 5/6 valid corpus cases have the identical named-node preorder,
6/6 after discounting tree-sitter's `comment` named extras (PARG lowering
glues trivia capture-free); the hidden supertype `_value` is dropped on both
sides. Java's 289 `stack` statuses are `SystemStackError` in the Ruby PARG
runtime on annotation and switch-pattern constructs; timeouts are 3 s wall
limits under host load 200–350. Receipt:
[2026-12-31-tree-sitter-importer.md](../benchmarks/published/results/2026-12-31-tree-sitter-importer.md).

## Reproducing

See [`benchmarks/published/README.md`](../benchmarks/published/README.md) — one
command per suite, every runner asserts full consumption before timing.
The complete matrix (every competitor, one session, one host) is one
command: `python3 benchmarks/published/same_host_headtohead.py` — the
`workflow_dispatch` recipe and the exact runner invocations live in the
[2026-12-31 same-host receipt](../benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md)
(the 2026-12-27 session's is [here](../benchmarks/published/results/2026-12-27-same-host-headtohead.md)).
