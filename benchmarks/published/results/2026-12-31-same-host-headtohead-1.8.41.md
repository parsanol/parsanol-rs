# The same-host head-to-head (2026-12-31, rs#1101 — parsanol engine 1.8.41)

Every competitor in `docs/BENCHMARKS.md` measured on the receipt host in
one session, next to both parsanol engines, with the engines' legs
alternating wherever the lane allows. Both columns of every table below
are THIS run; nothing is carried over from another host or session.

## The host (this session)

| field | value |
|---|---|
| session start (local) | 2026-12-31T17:04:27+08:00 |
| load average at session start (1/5/15 min) | 184.38 / 162.03 / 166.96 |
| host | Ronalds-MacBook-Pro.local |
| OS | macOS 14.1.1 (23.1.0) |
| CPU | Apple M1 Max, 10 logical cores, 64.0 GB |
| rustc | rustc 1.98.0 (88d9e12ae 2026-08-18) (Homebrew) |
| cargo | cargo 1.98.0 (797e8a9bc 2026-08-05) (Homebrew) |
| python | 3.10.5 arm64 (`/Users/mulgogi/src/parsanol/scratch/same-host-1213/venv/bin/python`) |
| node | v24.24.0 |
| load average (1-min) during the lanes | parse 164–184, keystroke 165–210, constrained 183–218, load 180–183, recovery 180–205 (the host runs other build/agent jobs; recorded, not controlled) |

### Versions (pinned for this receipt)

| component | version |
|---|---|
| parsanol (published py binding, PyPI) | 1.8.41.0 |
| xgrammar (pip) | 0.2.9 |
| llguidance (pip) | 1.9.1 |
| Lark (pip) | 1.3.1 |
| ANTLR python3 runtime (pip) | 4.13.2 |
| torch (xgrammar's dependency, pip) | 2.14.1 |
| tree-sitter (rust crate, `runners/ts-rust/Cargo.lock`) | 0.25.10 |
| tree-sitter-json (rust crate) | 0.24.8 |
| tree-sitter (npm, the load lane's `require`) | 0.21.1 |
| tree-sitter-json (npm) | 0.24.8 |
| parsanol engine (this worktree, `parsanol/Cargo.toml`) | 1.8.41 (the runners build it from source) |
| parsanol engine commit (this worktree, `git rev-parse HEAD`) | `f50ecf98a041237662ad90ffee360070c1cacac7` — docs(benchmarks): grammar-fidelity ledger section (rs#1171) and the wasm released-vendor receipt link (#1205) |

### Inputs (byte-identical for every engine; sha256)

| input | bytes | sha256 |
|---|---:|---|
| `benchmarks/published/json-artifact.json` | 9,228 | `0e2de279ef9fea17…` |
| `benchmarks/published/corpora/json/doc0.json` | 13,290 | `69c6abb5402f4cd5…` |
| `benchmarks/published/corpora/json/doc1.json` | 281,181 | `c73531b2156ddc88…` |
| `benchmarks/published/corpora/json/doc2.json` | 1,507 | `99fa4bbb8ab4a6ac…` |
| `benchmarks/published/corpora/json/doc3.json` | 151,823 | `10c811836ae6d30d…` |
| `benchmarks/published/corpora/traces/doc0-trace.json` | 10,766 | `62a577f78e46f94e…` |
| `benchmarks/published/corpora/traces/doc3-trace.json` | 11,027 | `09042d40d5e0b2e0…` |

### Harness — the exact invocations (no competitor code changed)

- **parse**: `python3 benchmarks/published/bench.py corpora/json json-artifact.json main 15`
- **keystroke**: `benchmarks/published/runners/parsanol/target/release/run_parsanol incremental json-artifact.json corpora/traces/<doc>-trace.json corpora/json/<doc>.json ; benchmarks/published/runners/ts-rust/target/release/run_ts incremental corpora/traces/<doc>-trace.json corpora/json/<doc>.json`
- **constrained**: `python3 benchmarks/published/constrained_decode_bench.py --vocab-size <32768|131072> --steps 28 --json-out <scratch>/constrained-<vocab>-<leg>.json`
- **load**: `python3 benchmarks/published/competitor_matrix.py load-packed 2`
- **recovery**: `runners/parsanol/target/release/run_parsanol recovery corpora/json-corrupted ; runners/ts-rust/target/release/run_ts recovery corpora/json-corrupted ; python3 score_recovery.py corpora/json-corrupted/manifest.json <parsanol-rows> <ts-rows> ; python3 competitor_matrix.py recovery-antlr corpora/json-corrupted corpora/json-corrupted/manifest.json <parsanol-rows>`

## Axis 1 — raw parse throughput (JSON corpus, 447,801 B)

One `bench.py` pass per leg (min-of-15 per document inside a pass),
2 legs back to back, every engine in the same
passes; µs/byte, the row is the min over the legs and the leg list is
shown. Full consumption asserted by every runner before timing.

| engine | µs/byte (min) | legs | vs parsanol VM |
|---|---:|---|---|
| **parsanol VM (rust)** | **0.017** | 0.017, 0.017 | 1.0× |
| tree-sitter (rust binding, C automaton) | 0.031 | 0.031, 0.031 | 1.88× the VM's µs/B |
| parsanol interpreter (rust, compiled front door) | 0.016 | 0.016, 0.017 | 1.00× the VM's µs/B |
| Lark LALR (python) | 1.794 | 4.530, 1.794 | 108.61× the VM's µs/B |
| ANTLR 4.13 (python3 target) | 10.249 | 22.355, 10.249 | 620.32× the VM's µs/B |

**Verdict (VM vs tree-sitter): win** — parsanol's VM reads 0.017 µs/B
against tree-sitter's 0.031 on the same host and passes: 1.88× faster (0.0165 vs 0.0311).

**Verdict (interpreter vs tree-sitter): win** — 1.89× faster (0.0165 vs 0.0311).

**Verdict (VM vs Lark): win** — 108.61× faster (0.0165 vs 1.79).

**Verdict (VM vs ANTLR): win** — 620.32× faster (0.0165 vs 10.2).

## Axis 2 — keystroke-scale incremental editing (200-edit traces)

Whole 200-edit trace per leg, the engine order alternating per leg,
tree identity asserted per step by both runners (the incremental tree
must equal a from-scratch parse). Wall p50 per step (µs); parsanol's
process-CPU p50 is shown alongside (the tree-sitter runner reports wall
only — its harness is unmodified).

| doc | engine | step p50 wall (µs) per leg | median | p95 (median) | cpu p50 (median) | identity failures |
|---|---|---|---:|---:|---:|---:|
| doc0 (13,290 B) | parsanol | 8.1, 6.8 | **7.5** | 106 | 7.5 | 0 / 400 steps |
| doc0 (13,290 B) | tree-sitter | 12.7, 13.2 | **12.9** | 55 | — | 0 / 400 steps |
| doc3 (151,823 B) | parsanol | 12.7, 12.5 | **12.6** | 882 | 12.5 | 0 / 400 steps |
| doc3 (151,823 B) | tree-sitter | 99.9, 99.2 | **99.6** | 1544 | — | 0 / 400 steps |

**Verdict (doc0): win** — parsanol 7.5 µs vs tree-sitter 12.9 µs wall p50: 1.73× faster (7.46 vs 12.9).
**Verdict (doc3): win** — parsanol 12.6 µs vs tree-sitter 99.6 µs wall p50: 7.90× faster (12.6 vs 99.6).

## Axis 3 — constrained decoding (mask µs/token, 28-step json trajectory)

`constrained_decode_bench.py` per leg (one subprocess per engine per
leg, the mask asserted to allow the trajectory's next byte at every
step); median µs/token over the legs, the leg list shown.

| vocab | engine | mask µs/token per leg | median | compile | peak RSS MB |
|---|---|---|---:|---:|---:|
| 32k | parsanol (published py binding) | 2.17, 1.83 | **2.00** | 1422.5 ms | 54 |
| 32k | xgrammar `GrammarMatcher` | 1.12, 1.12 | **1.12** | 386.4 ms | 232 |
| 32k | llguidance `LLMatcher` | 7.46, 7.54 | **7.50** | 1063.9 ms | 42 |
| 128k | parsanol (published py binding) | 1.79, 3.12 | **2.46** | 4816.5 ms | 145 |
| 128k | xgrammar `GrammarMatcher` | 3.92, 1.46 | **2.69** | 70.3 ms | 260 |
| 128k | llguidance `LLMatcher` | 20.50, 22.58 | **21.54** | 2560.0 ms | 95 |

**Verdict (32k, parsanol vs xgrammar): loss** — 1.78× slower (2 vs 1.12).
**Verdict (32k, parsanol vs llguidance): win** — 3.75× faster (2 vs 7.5).
**Verdict (128k, parsanol vs xgrammar): parity** — 0.91× of the competitor, inside the ±10% band (2.46 vs 2.69).
**Verdict (128k, parsanol vs llguidance): win** — 8.76× faster (2.46 vs 21.5).

## Axis 4 — artifact load (process CPU, one process per engine)

`competitor_matrix.py load-packed` (2 rotated legs inside each
invocation, a fresh process per engine per leg; the timed region is
the engine's own import + artifact/grammar load; process CPU is the
comparator on a loaded host, peak RSS is `ru_maxrss`).

| engine | load CPU ms (min) | per invocation | wall ms (min) | peak RSS MB |
|---|---:|---|---:|---:|
| parsanol packed (`.pargc`) | **7.9** | 8.6, 7.9 | 7.9 | 17.2 |
| parsanol JSON artifact | **8.2** | 8.2, 11.9 | 8.4 | 17.3 |
| ANTLR 4.13 (runtime + lexer + parser) | **15.3** | 19.0, 15.3 | 18.9 | 16.0 |
| Lark (grammar build) | **45.9** | 60.8, 45.9 | 538.1 | 26.0 |
| tree-sitter (`require`, no artifact, no checksum) | **5.5** | 5.5, 7.1 | 4.4 | 45.7 |

**Verdict (parsanol packed vs tree-sitter): loss** — 1.44× slower (7.9 vs 5.5).
**Verdict (parsanol packed vs antlr): win** — 1.94× faster (7.9 vs 15.3).
**Verdict (parsanol packed vs lark): win** — 5.81× faster (7.9 vs 45.9).

## Axis 5 — error recovery quality (61-row corrupted-JSON corpus)

The deterministic quality axis (no timing): `run_parsanol recovery`
and `run_ts recovery` over the committed corrupted corpus, scored by
`score_recovery.py` (suffix recovery excludes truncation; recall over
the node-samples; diagnostic distance over reported-error cases),
and ANTLR via `competitor_matrix.py recovery-antlr`.

| metric | parsanol | tree-sitter | ANTLR |
|---|---|---|---|
| suffix recovery (mean) | **97.3%** | 95.6% | 54.2% |
| structure recall (node-samples) | **97.5%** | 97.2% | — |
| diagnostic distance (reported-error cases, lower is better) | **±14,202 B** (48) | ±51,208 B (48) | ±16,231 B (42) |
| diagnostic vs ANTLR (paired, 42 cases both reported) | **±13,608 B** | — | ±16,231 B |

**Verdict (suffix recovery vs tree-sitter): parity** — 1.02× of the competitor, inside the ±10% band (97.3 vs 95.6).
**Verdict (structure recall vs tree-sitter): parity** — 1.00× of the competitor, inside the ±10% band (97.5 vs 97.2).
**Verdict (diagnostic distance vs tree-sitter): win** — 3.61× faster (1.42e+04 vs 5.12e+04).
**Verdict (diagnostic distance vs ANTLR): win** — 1.14× faster (1.42e+04 vs 1.62e+04).

## Not measured in this session

- **The wasm tier in node** (the issue's optional lane): not run — the
  published `@parsanol/wasm` artifact has no same-tier competitor harness
  in this repository (the node tree-sitter binding is reference-only:
  `run_tree_sitter.js` throws `Invalid argument` on inputs ≥ ~150 KB, so
  the corpus's doc1/doc3 are outside its range).

## Reproducing — the one command

```sh
# 1. build the two rust runners (the parsanol runner builds the engine
#    from this worktree's parsanol/ crate; tree-sitter's rust binding is
#    resolved by runners/ts-rust/Cargo.toml and recorded in its Cargo.lock)
(cd benchmarks/published/runners/parsanol && cargo build --release)
(cd benchmarks/published/runners/ts-rust && cargo build --release)
# 2. one venv with every python competitor at the receipt's pins
python3 -m venv /tmp/headtohead-venv
/tmp/headtohead-venv/bin/pip install -r benchmarks/published/requirements-headtohead.txt
#    bench.py resolves ANTLR's interpreter at the README's documented path
python3 -m venv benchmarks/published/runners/antlr/.venv
benchmarks/published/runners/antlr/.venv/bin/pip install antlr4-python3-runtime==4.13.2
# 3. tree-sitter's node binding for the load lane (NODE_PATH; no repo install)
mkdir -p /tmp/headtohead-node && cd /tmp/headtohead-node && npm init -y \
  && npm install tree-sitter@0.21.1 tree-sitter-json@0.24.8
# 4. the matrix
python3 benchmarks/published/same_host_headtohead.py \
  --python /tmp/headtohead-venv/bin/python \
  --node-path /tmp/headtohead-node/node_modules \
  --legs 2 \
  --out benchmarks/published/results/2026-12-31-same-host-headtohead-1.8.41.md \
  --json-out /tmp/same-host-headtohead.json
```

The `workflow_dispatch` recipe (`.github/workflows/same-host-headtohead.yml`)
runs exactly these steps on a self-hosted quiet host and uploads the
receipt as the `same-host-headtohead` artifact; it is never scheduled —
a quiet host is part of the method.

## Failures

none — every runner completed and every assertion held.
