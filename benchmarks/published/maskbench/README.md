# The MaskBench ruler inputs (rs#1228)

MaskBench is the isolated mask-computation benchmark inside
[guidance-ai/jsonschemabench](https://github.com/guidance-ai/jsonschemabench)
(released 2025-01-21 with JSONSchemaBench, arXiv:2501.10868). Its
`maskbench/data/` folder holds **11,306 JSON Schema task files** (143,978,678
bytes) at the pinned commit below; each task is

```json
{"description": "...", "meta": {...}, "schema": {...},
 "tests": [{"valid": true, "data": ...}, {"valid": false, "data": ...}]}
```

and the upstream runner (`maskbench/maskbench/runner.py`) measures **TTFM**
(time to compile the grammar for the schema) and **TBM** (per-token mask
computation + token commit) over the MaskBench tokenizer
(`unsloth/Meta-Llama-3.1-8B-Instruct`, 128,256 ids), counting valid
instances accepted and invalid instances rejected.

## Pinned source

| field | value |
|---|---|
| repository | `https://github.com/guidance-ai/jsonschemabench` |
| commit | `9a94995b9279ae3af3aed4b2629172790b968d14` ("Add GRID engine to MaskBench (#15)") |
| path | `maskbench/data/` |
| files / bytes | 11,306 / 143,978,678 |
| licence | the repository carries **no LICENSE file** |

Because the dataset has no licence grant, this repository does not
redistribute the task files. It commits only the deterministic selection
manifest (`manifest-200.json`, sha256
`93ddb41b016d02f12c0e0bacbb2e1f46ea94ec2837a11fcd3463856e4a81cd0d`)
and a fetch recipe.

## The deterministic sample (`manifest-200.json`)

* 200 of the 11,306 task files (2,420,587 bytes), **proportional
  stratified by split** — the 15 upstream splits, allocation by largest
  remainder with at least one schema per split: BFCL 18, Github_easy 34,
  Github_hard 22, Github_medium 35, Github_trivial 8, Github_ultra 3,
  Glaiveai2K 30, Handwritten 3, JME 2, JsonSchemaStore 9, Kubernetes 19,
  MCPspec 1, Snowplow 7, Synthesized 7, WashingtonPost 2;
* inside each split, files are ordered by
  `sha256("<seed>:<filename>")` ascending and the first k taken, with
  seed `parsanol/maskbench-6-2/2026-12-31`;
* every selected file records its **git blob sha1**, byte size and
  **sha256**; the manifest also records the full-dataset inventory
  (11,306 files, 143,978,678 bytes) at the pinned commit.

Why a sample: the upstream README quotes ~80 minutes for xgrammar at
40-way parallelism on a 96-thread host (llama.cpp ~20 min, Outlines
~130 min); a single-threaded pass over all 11,306 tasks is tens of hours,
and the ruler's own table records `xgrammar` TTFM tail events of minutes
(one sample task takes ~9.5 minutes to compile alone on the receipt host).

## Fetch and run

```sh
# select (rebuilds manifest-200.json; needs the GitHub API or a saved tree)
python3 benchmarks/published/maskbench_sample.py select --n 200 \
    --out benchmarks/published/maskbench/manifest-200.json

# download + verify the 200 files (or --from-clone <jsonschemabench checkout>)
python3 benchmarks/published/maskbench_sample.py fetch \
    --manifest benchmarks/published/maskbench/manifest-200.json \
    --out-dir ~/src/parsanol/scratch/rs-6-2-maskbench/sample/data

# the tokenizer (public mirror of the MaskBench default tokenizer)
curl -sL https://huggingface.co/unsloth/Meta-Llama-3.1-8B-Instruct/resolve/main/tokenizer.json -o tokenizer.json
curl -sL https://huggingface.co/unsloth/Meta-Llama-3.1-8B-Instruct/resolve/main/tokenizer_config.json -o tokenizer_config.json
curl -sL https://huggingface.co/unsloth/Meta-Llama-3.1-8B-Instruct/resolve/main/config.json -o config.json
# tokenizer.json sha256 6b9e4e7fb171f92fd137b777cc2714bf87d11576700a1dcd7a399e7bbe39537b
# config.json    sha256 073b48b1c601acd5e592000aaf13131055f26bb22e8fc71befced9b9213b6799

# run the harness (see benchmarks/published/maskbench_bench.py)
python3 benchmarks/published/maskbench_bench.py --lane maskbench \
    --data-dir <sample/data> \
    --manifest benchmarks/published/maskbench/manifest-200.json \
    --tokenizer-dir <tokenizer dir> \
    --engines xgrammar,llguidance --legs 2 --out-json results.json
python3 benchmarks/published/maskbench_report.py --results results.json \
    --data-dir <sample/data> \
    --manifest benchmarks/published/maskbench/manifest-200.json
```

The receipt is
[`../results/2026-12-31-maskbench-ruler.md`](../results/2026-12-31-maskbench-ruler.md).
