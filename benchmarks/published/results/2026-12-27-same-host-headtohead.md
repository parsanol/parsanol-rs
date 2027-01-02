# The same-host head-to-head (2026-12-27, rs#1101)

Every competitor in `docs/BENCHMARKS.md` measured on the receipt host in
one session, next to both parsanol engines, with the engines' legs
alternating wherever the lane allows. Both columns of every table below
are THIS run; nothing is carried over from another host or session.

## The host (this session)

| field | value |
|---|---|
| session start (local) | 2026-12-27T18:39:18+08:00 |
| load average at session start (1/5/15 min) | 196.82 / 217.73 / 266.08 |
| host | Ronalds-MacBook-Pro.local |
| OS | macOS 14.1.1 (23.1.0) |
| CPU | Apple M1 Max, 10 logical cores, 64.0 GB |
| rustc | rustc 1.98.0 (88d9e12ae 2026-08-18) (Homebrew) |
| cargo | cargo 1.98.0 (797e8a9bc 2026-08-05) (Homebrew) |
| python | 3.10.5 arm64 (`/Users/mulgogi/src/parsanol/scratch/same-host/venv-sys/bin/python`) |
| node | v24.14.0 |
| load average (1-min) during the lanes | parse 126–206, keystroke 102–126, constrained 102–160, load 149–160, recovery 119–149 (the host runs other build/agent jobs; recorded, not controlled) |

### Versions (pinned for this receipt)

| component | version |
|---|---|
| parsanol (published py binding, PyPI) | 1.8.26.0 |
| xgrammar (pip) | 0.2.9 |
| llguidance (pip) | 1.9.1 |
| Lark (pip) | 1.3.1 |
| ANTLR python3 runtime (pip) | 4.13.2 |
| torch (xgrammar's dependency, pip) | 2.7.1 |
| tree-sitter (rust crate, `runners/ts-rust/Cargo.lock`) | 0.25.10 |
| tree-sitter-json (rust crate) | 0.24.8 |
| tree-sitter (npm, the load lane's `require`) | 0.21.1 |
| tree-sitter-json (npm) | 0.24.8 |
| parsanol engine (this worktree, `parsanol/Cargo.toml`) | 1.8.26 (the runners build it from source) |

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
| **parsanol VM (rust)** | **0.021** | 0.024, 0.021 | 1.0× |
| tree-sitter (rust binding, C automaton) | 0.032 | 0.032, 0.032 | 1.49× the VM's µs/B |
| parsanol interpreter (rust, compiled front door) | 0.024 | 0.032, 0.024 | 1.11× the VM's µs/B |
| Lark LALR (python) | 5.575 | 20.587, 5.575 | 261.15× the VM's µs/B |
| ANTLR 4.13 (python3 target) | 5.349 | 25.387, 5.349 | 250.53× the VM's µs/B |

**Verdict (VM vs tree-sitter): win** — parsanol's VM reads 0.021 µs/B
against tree-sitter's 0.032 on the same host and passes: 1.49× faster (0.0213 vs 0.0318).

**Verdict (interpreter vs tree-sitter): win** — 1.34× faster (0.0237 vs 0.0318).

**Verdict (VM vs Lark): win** — 261.15× faster (0.0213 vs 5.58).

**Verdict (VM vs ANTLR): win** — 250.53× faster (0.0213 vs 5.35).

## Axis 2 — keystroke-scale incremental editing (200-edit traces)

Whole 200-edit trace per leg, the engine order alternating per leg,
tree identity asserted per step by both runners (the incremental tree
must equal a from-scratch parse). Wall p50 per step (µs); parsanol's
process-CPU p50 is shown alongside (the tree-sitter runner reports wall
only — its harness is unmodified).

| doc | engine | step p50 wall (µs) per leg | median | p95 (median) | cpu p50 (median) | identity failures |
|---|---|---|---:|---:|---:|---:|
| doc0 (13,290 B) | parsanol | 11.5, 9.6 | **10.5** | 73 | 10.5 | 0 / 400 steps |
| doc0 (13,290 B) | tree-sitter | 12.8, 14.2 | **13.5** | 48 | — | 0 / 400 steps |
| doc3 (151,823 B) | parsanol | 30.2, 30.8 | **30.5** | 503 | 29.5 | 0 / 400 steps |
| doc3 (151,823 B) | tree-sitter | 98.4, 100.9 | **99.7** | 549 | — | 0 / 400 steps |

**Verdict (doc0): win** — parsanol 10.5 µs vs tree-sitter 13.5 µs wall p50: 1.28× faster (10.5 vs 13.5).
**Verdict (doc3): win** — parsanol 30.5 µs vs tree-sitter 99.7 µs wall p50: 3.27× faster (30.5 vs 99.7).

## Axis 3 — constrained decoding (mask µs/token, 28-step json trajectory)

`constrained_decode_bench.py` per leg (one subprocess per engine per
leg, the mask asserted to allow the trajectory's next byte at every
step); median µs/token over the legs, the leg list shown.

| vocab | engine | mask µs/token per leg | median | compile | peak RSS MB |
|---|---|---|---:|---:|---:|
| 32k | parsanol (published py binding) | 4.88, 8.79 | **6.83** | 1054.7 ms | 51 |
| 32k | xgrammar `GrammarMatcher` | 1.08, 1.08 | **1.08** | 459.9 ms | 295 |
| 32k | llguidance `LLMatcher` | 7.62, 18.21 | **12.92** | 1005.0 ms | 44 |
| 128k | parsanol (published py binding) | 18.08, 18.83 | **18.46** | 6956.7 ms | 141 |
| 128k | xgrammar `GrammarMatcher` | 1.38, 1.46 | **1.42** | 831.8 ms | 309 |
| 128k | llguidance `LLMatcher` | 42.62, 21.12 | **31.88** | 5607.0 ms | 97 |

**Verdict (32k, parsanol vs xgrammar): loss** — 6.31× slower (6.83 vs 1.08).
**Verdict (32k, parsanol vs llguidance): win** — 1.89× faster (6.83 vs 12.9).
**Verdict (128k, parsanol vs xgrammar): loss** — 13.03× slower (18.5 vs 1.42).
**Verdict (128k, parsanol vs llguidance): win** — 1.73× faster (18.5 vs 31.9).

## Axis 4 — artifact load (process CPU, one process per engine)

`competitor_matrix.py load-packed` (2 rotated legs inside each
invocation, a fresh process per engine per leg; the timed region is
the engine's own import + artifact/grammar load; process CPU is the
comparator on a loaded host, peak RSS is `ru_maxrss`).

| engine | load CPU ms (min) | per invocation | wall ms (min) | peak RSS MB |
|---|---:|---|---:|---:|
| parsanol packed (`.pargc`) | **3.2** | 4.1, 3.2 | 3.2 | 17.9 |
| parsanol JSON artifact | **4.4** | 4.4, 5.0 | 7.8 | 18.2 |
| ANTLR 4.13 (runtime + lexer + parser) | **18.1** | 18.5, 18.1 | 86.5 | 18.1 |
| Lark (grammar build) | **55.2** | 66.9, 55.2 | 1576.3 | 26.1 |
| tree-sitter (`require`, no artifact, no checksum) | **7.8** | 7.8, 8.5 | 12.5 | 43.8 |

**Verdict (parsanol packed vs tree-sitter): win** — 2.44× faster (3.2 vs 7.8).
**Verdict (parsanol packed vs antlr): win** — 5.66× faster (3.2 vs 18.1).
**Verdict (parsanol packed vs lark): win** — 17.25× faster (3.2 vs 55.2).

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
  --out benchmarks/published/results/2026-12-27-same-host-headtohead.md \
  --json-out /tmp/same-host-headtohead.json
```

The `workflow_dispatch` recipe (`.github/workflows/same-host-headtohead.yml`)
runs exactly these steps on a self-hosted quiet host and uploads the
receipt as the `same-host-headtohead` artifact; it is never scheduled —
a quiet host is part of the method.

## Failures

none — every runner completed and every assertion held.
