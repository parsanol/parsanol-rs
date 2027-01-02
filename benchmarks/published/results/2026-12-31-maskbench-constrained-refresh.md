# The same-host constrained table refresh — llguidance 1.11.0 and xgrammar 0.2.9 (rs#1228) — 2026-12-31

The constrained lane of `same_host_headtohead.py` rerun with the
refreshed competitor pins: **llguidance 1.9.1 → 1.11.0** (2026-12-17)
and **xgrammar 0.2.9** (Nov 2026), next to the published parsanol
1.8.41.1 wheel, in one session on the receipt host (2 legs per vocab,
`constrained_decode_bench.py` unchanged).  This is the lane that
refreshes the same-host table in `docs/BENCHMARKS.md`; the other lanes
were not rerun (the 2026-12-31 full-matrix receipt
`2026-12-31-same-host-headtohead-1.8.41.md` remains the record for
them, with its llguidance 1.9.1 column).  Both columns of the
constrained table below are THIS run; nothing is carried over from
another host or session.

## The host (this session)

| field | value |
|---|---|
| session start (local) | 2026-12-31T23:34:44+08:00 |
| load average at session start (1/5/15 min) | 213.05 / 223.32 / 251.63 |
| host | Ronalds-MacBook-Pro.local |
| OS | macOS 14.1.1 (23.1.0) |
| CPU | Apple M1 Max, 10 logical cores, 64.0 GB |
| rustc | rustc 1.98.0 (88d9e12ae 2026-08-18) (Homebrew) |
| cargo | cargo 1.98.0 (797e8a9bc 2026-08-05) (Homebrew) |
| python | 3.11.15 arm64 (`/Users/mulgogi/src/parsanol/scratch/rs-6-2-maskbench/venv311/bin/python`) |
| node | v24.24.0 |
| load average (1-min) during the lanes | constrained 213–236 (the host runs other build/agent jobs; recorded, not controlled) |

### Versions (pinned for this receipt)

| component | version |
|---|---|
| parsanol (published py binding, PyPI) | 1.8.41.1 |
| xgrammar (pip) | 0.2.9 |
| llguidance (pip) | 1.11.0 |
| Lark (pip) | — |
| ANTLR python3 runtime (pip) | — |
| torch (xgrammar's dependency, pip) | 2.16.0 |
| tree-sitter (rust crate, `runners/ts-rust/Cargo.lock`) | — |
| tree-sitter-json (rust crate) | — |
| tree-sitter (npm, the load lane's `require`) | — |
| tree-sitter-json (npm) | — |
| parsanol engine (this worktree, `parsanol/Cargo.toml`) | 1.8.41 (the runners build it from source) |
| parsanol engine commit (this worktree, `git rev-parse HEAD`) | `8dc2a80c1c6ec11294c0ba27b6d06455f068f2e0` — fix(portable): LR loop-tail rewind restores structured loop bodies (rs#1211) (#1220) |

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

- **constrained**: `python3 benchmarks/published/constrained_decode_bench.py --vocab-size <32768|131072> --steps 28 --json-out <scratch>/constrained-<vocab>-<leg>.json`

## Axis 1 — raw parse throughput (JSON corpus, 447,801 B)

not measured in this session.

## Axis 2 — keystroke-scale incremental editing (200-edit traces)

not measured in this session.
## Axis 3 — constrained decoding (mask µs/token, 28-step json trajectory)

`constrained_decode_bench.py` per leg (one subprocess per engine per
leg, the mask asserted to allow the trajectory's next byte at every
step); median µs/token over the legs, the leg list shown.

| vocab | engine | mask µs/token per leg | median | compile | peak RSS MB |
|---|---|---|---:|---:|---:|
| 32k | parsanol (published py binding) | 0.92, 1.12 | **1.02** | 1880.0 ms | 51 |
| 32k | xgrammar `GrammarMatcher` | 1.17, 1.12 | **1.15** | 357.5 ms | 257 |
| 32k | llguidance `LLMatcher` | 7.54, 7.46 | **7.50** | 1285.1 ms | 42 |
| 128k | parsanol (published py binding) | 1.33, 1.83 | **1.58** | 6560.0 ms | 142 |
| 128k | xgrammar `GrammarMatcher` | 1.83, 1.42 | **1.62** | 654.5 ms | 291 |
| 128k | llguidance `LLMatcher` | 26.75, 33.38 | **30.06** | 3318.6 ms | 94 |

**Verdict (32k, parsanol vs xgrammar): win** — 1.12× faster (1.02 vs 1.15).
**Verdict (32k, parsanol vs llguidance): win** — 7.35× faster (1.02 vs 7.5).
**Verdict (128k, parsanol vs xgrammar): parity** — 0.97× of the competitor, inside the ±10% band (1.58 vs 1.62).
**Verdict (128k, parsanol vs llguidance): win** — 18.98× faster (1.58 vs 30.1).

## Axis 4 — artifact load (process CPU, one process per engine)

not measured in this session.
## Axis 5 — error recovery quality (61-row corrupted-JSON corpus)

not measured in this session.

## Not measured in this session

- Only the constrained lane was run (`--lanes constrained`); the parse,
  keystroke, load and recovery lanes are not measured here.

## Reproducing — the one command

```sh
# one venv with every python competitor at the receipt's pins
# (llguidance 1.11.0 needs Python >= 3.11; xgrammar 0.2.9 pulls torch)
python3.11 -m venv /tmp/maskbench-venv
/tmp/maskbench-venv/bin/pip install -r benchmarks/published/requirements-maskbench.txt
python3 benchmarks/published/same_host_headtohead.py --lanes constrained --legs 2 \
  --python /tmp/maskbench-venv/bin/python \
  --out benchmarks/published/results/2026-12-31-maskbench-constrained-refresh.md \
  --json-out /tmp/constrained-refresh.json
```

## Failures

none — every runner completed and every assertion held.
