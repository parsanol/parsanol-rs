# Receipt: load / parse / incremental / recovery — 2026-12-18 (parsanol 1.8.14)

- commit: `7188475dedff55e34d04dbe40afaeba6b23faff4` (worktree had uncommitted harness changes)
- rustc: `rustc 1.98.0 (88d9e12ae 2026-08-18) (Homebrew)`
- machine: macOS-14.1.1-arm64-arm-64bit (arm64)
- issue: parsanol/parsanol-rs#1011
- method: process CPU (getrusage) comparator, min-of-N; load is fresh-subprocess; parse rounds=5; load legs=5; recovery=doc0 (13 KB) + doc2 (1.5 KB) cases — all classes and depths over two document sizes; use --full-recovery for all 60 cases; tokens: JSON lexical tokenizer / fixture lexical tokens (see README)

## Fixtures (sizes + sha256)

| fixture | bytes | sha256 |
|---|---:|---|
| json_artifact | 9,228 | `0e2de279ef9fea17…` |
| express_sized artifact | 224,043 | `bcbf5dc918039490…` |
| express_sized input | 113,793 | `546b0d375a19670c…` |
| express_sized half input | 56,003 | `cba9cefa8621579f…` |
| state_atoms artifact | 1,547 | `15a258b9eb2daa23…` |

Full hashes and the JSON corpus/corrupted corpus aggregates are in the JSON receipt.

## Artifact load (fresh subprocess per sample)

| artifact | format | bytes | CPU min ms | ms/KB | peak RSS MB (median) | cold allocs | alloc bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| json_artifact | json | 9,228 | 0.19 | 0.021 | 1.7 | 1,580 | 191,371 |
| json_artifact | pargc | 7,442 | 0.07 | 0.010 | 1.6 | 288 | 48,980 |
| express_sized | json | 224,043 | 3.91 | 0.018 | 8.2 | 64,783 | 7,662,384 |
| express_sized | pargc | 160,049 | 0.19 | 0.001 | 1.9 | 70 | 327,877 |

## Full parse (VM, min-of-N process-CPU total per document)

| lane | engine | bytes | tokens | CPU ms (total min) | µs/byte | tokens/s |
|---|---|---:|---:|---:|---:|---:|
| json_corpus | vm | 447,801 | 38,554 | 9.17 | 0.0205 | 4,206,197 |
| express_sized (full) | vm | 113,793 | 20,483 | 9.73 | 0.0855 | 2,105,355 |
| express_sized (half) | vm | 56,003 | 10,241 | 4.60 | 0.0821 | 2,226,788 |

## State-atom grammar (walker)

| entry | atoms | input bytes | tokens | CPU ms (min) | tokens/s |
|---|---:|---:|---:|---:|---:|
| counter | 17 | 88,890 | 7,500 | 8.82 | 850,244 |
| stack | 13 | 12,800 | 3,600 | 0.75 | 4,806,409 |

## Large-grammar linearity

- EXPRESS-sized artifact: 224,043 B, 128 rules, 6214 atoms
- full/half parse time ratio: 2.12 (bytes ratio 2.03)
- per-byte ratio full/half: 1.04
- load ms/KB: json_artifact json 0.021, packed 0.010; express json 0.018, packed 0.001

## Incremental edits (retained tree, identity-checked)

| trace | steps | fast-path | CPU p50 µs | CPU p95 µs | wall p50 µs | wall p95 µs | wall max µs | fresh p50 µs | identity failures |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| doc0 | 200 | 200/200 | 16.0 | 76.0 | 16.1 | 90.0 | 70414.9 | 1043.9 | 0 |
| doc3 | 200 | 200/200 | 99.0 | 424.0 | 102.6 | 813.6 | 181243.1 | 220569.3 | 0 |

## Error recovery (corrupted JSON corpus)

- cases: 30; clean parses: 5; mean suffix coverage: 94.7%; mean diagnostic distance: 1250 B over 25 reported-error cases
- recovery throughput (process CPU): 1.52 MB/s, 138,235 tokens/s

## Per-engine matrix (best effort; missing runtimes skipped)

| runtime | status | version | load JSON ms | JSON tokens/s | EXPRESS tokens/s | note |
|---|---|---|---:|---:|---:|---|
| rust | ok | 1.8.14 | 0.19 | 4,206,197 | 2,105,355 | measured by this harness (VM parse lane; process-CPU load) |
| python | ok | 1.5.28.0 | 18.85 | 3,847 | 7,768 | one round; JSON artifact for corpus, EXPRESS artifact for input |
| ruby | ok | 1.8.14.1 | 484.02 | 9,809 | 6,508 | one round; JSON artifact for corpus, EXPRESS artifact for input |
| typescript | skipped | — | — | — | — | import parsanol: Cannot find package 'parsanol' imported from /Users/mulgogi/src/parsanol/worktrees/rs-1011/[eval1] |
| wasm | skipped | — | — | — | — | module @parsanol/wasm not installed: Cannot find package '@parsanol/wasm' imported from /Users/mulgogi/src/parsanol/worktrees/rs-1011/[eval1] |

## Regression budgets (`benchmarks/budgets.json`)

gate: PASS — 2026-12-18

| metric | direction | limit | measured | headroom | result |
|---|---|---:|---:|---:|---|
| `load.json_artifact.json.ms_per_kb` | max | 0.25 | 0.02064 | 1111% | PASS |
| `load.json_artifact.pargc.ms_per_kb` | max | 0.25 | 0.01018 | 2355% | PASS |
| `load.express_sized.json.ms_per_kb` | max | 0.25 | 0.01786 | 1300% | PASS |
| `load.express_sized.pargc.ms_per_kb` | max | 0.05 | 0.001196 | 4079% | PASS |
| `load.json_artifact.json.peak_rss_mb` | max | 64 | 1.703 | 3658% | PASS |
| `load.express_sized.pargc.peak_rss_mb` | max | 64 | 1.891 | 3285% | PASS |
| `parse.json_corpus.vm.tokens_per_second` | min | 1e+06 | 4.206e+06 | 321% | PASS |
| `parse.json_corpus.vm.peak_rss_mb` | max | 512 | 74.47 | 588% | PASS |
| `parse.express_sized.vm.tokens_per_second` | min | 5e+05 | 2.105e+06 | 321% | PASS |
| `parse.express_sized.vm.peak_rss_mb` | max | 512 | 67.77 | 656% | PASS |
| `parse.state_atoms.counter.walker.tokens_per_second` | min | 2e+05 | 8.502e+05 | 325% | PASS |
| `parse.state_atoms.stack.walker.tokens_per_second` | min | 1e+06 | 4.806e+06 | 381% | PASS |
| `linearity.express_parse_full_over_half_ratio` | max | 3 | 2.115 | 42% | PASS |
| `linearity.express_parse_us_per_byte_ratio` | max | 2 | 1.041 | 92% | PASS |
| `incremental.doc0.cpu_p50_us` | max | 120 | 16 | 650% | PASS |
| `incremental.doc0.cpu_p95_us` | max | 800 | 76 | 953% | PASS |
| `incremental.doc0.identity_failures` | max | 0 | 0 | — | PASS |
| `incremental.doc3.cpu_p50_us` | max | 600 | 99 | 506% | PASS |
| `incremental.doc3.cpu_p95_us` | max | 3000 | 424 | 608% | PASS |
| `incremental.doc3.identity_failures` | max | 0 | 0 | — | PASS |
| `recovery.corrupted_json.suffix_coverage_mean` | min | 0.9 | 0.9473 | 5% | PASS |
| `recovery.corrupted_json.diag_distance_mean_bytes` | max | 5000 | 1250 | 300% | PASS |
| `recovery.corrupted_json.bytes_per_second` | min | 3e+05 | 1.516e+06 | 405% | PASS |
| `recovery.corrupted_json.tokens_per_second` | min | 3e+04 | 1.382e+05 | 361% | PASS |

## Reproduce

```
python3 benchmarks/receipts/run.py --build
```

Receipt JSON: `benchmarks/receipts/2026-12-18.json`.
