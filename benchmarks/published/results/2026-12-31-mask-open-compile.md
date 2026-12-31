# The constrained-decoding `mask_open` compile latency (rs#1206) — 2026-12-31

Status: **engine merged, binding PR open** (parsanol-rs#1217, merge commit
`1b20669f67cc968d1efff430dc159791f84ca76a`; parsanol-python#197 pins it).
Targets: `mask_open` **≤ 25 ms at 32k** and **≤ 100 ms at 128k**. Met on
the candidate build (shared host, load 100–190, thread-CPU minimum over
legs); the published-wheel confirmation follows the release train and the
binding ride.

Host: shared macOS arm64 (Apple M1 Max), load averages 100–190 during the
runs; `benchmarks/published/constrained_decode_bench.py` and `json-artifact.json`
unchanged. Baseline: **parsanol 1.8.40.0** from PyPI (`_native_ready() ==
True`, engine 1.8.40) in a Python 3.10.5 venv with xgrammar 0.2.9 and
llguidance 1.9.1. Candidate: the parsanol-python source tree built against
the engine branch (now main).

## What changed

On 1.8.40.0, `mask_open` compiles the vocabulary twice: Python
`json.dumps` (`_vocab_wire_text`) builds the JSON wire for every `(id,
text)` pair and the engine parses it back into a `serde_json::Value` tree
(`parse_token_wire`) before building the quotient trie through per-node
hash maps, a recursive flatten and a dense subtree mask per shallow
subtree (18 MB of masks at 128k).

### Engine (parsanol-rs#1217)

1. **`SessionOracle::open_with_vocab` / `SessionOracle::wire_len`**
   (additive public API): open a session from an already-decoded
   vocabulary and report its mask wire length; `open_wire` keeps the JSON
   wire and both share the entry resolution (`resolve_session_entry`).
2. **Streaming wire decode** (`parse_token_wire`): per-item `serde`
   visitors straight into `(id, text)` (no `Value` tree, no ordered map
   per item); error strings, duplicate refusal and the id sort unchanged;
   an already-ordered id run skips the sort.
3. **Single-pass hash-indexed trie build** (`QuotientTrie::build`): one
   open-addressing `(parent, key)` index, counting passes and one DFS
   pre-order; insertion-order node layout, no per-node `HashMap`, no
   recursion.
4. **Lazy subtree masks** (`mark_subtree`): a 64+-token subtree's dense
   mask is built on first mark and cached on the node (a
   certificate-resolved trajectory never touches them).

### Binding (parsanol-python#197)

The compiled `_native.mask_open` reads the Python list of `(id, text)`
pairs directly through the CPython sequence API into the engine's `Token`
list (validation identical to the wire path; any list outside the fast
shape raises `_VocabFallback` and the wire path runs unchanged); the wire
length comes from `SessionOracle::wire_len` instead of the Python max-id
pass.

## Numbers

`mask_open` decomposition, thread CPU, minimum over legs (host load ~190):

| vocab | build | pairs list | Python wire | engine open | total |
|---|---:|---:|---:|---:|---:|
| 32k | published 1.8.40.0 | 2.3 ms | 19.0 ms | 24.6 ms | **55.1 ms** |
| 32k | candidate (engine + binding) | 2.3 ms | — | 2.9 ms | **6.7 ms** |
| 128k | published 1.8.40.0 | 8.6 ms | 77.5 ms | 101.8 ms | **212.5 ms** |
| 128k | candidate (engine + binding) | 8.6 ms | — | 10.9 ms | **24.9 ms** |

Engine-only (the JSON-wire path a wheel without the binding change takes,
candidate engine): native open 5.0 ms (32k) / 19.2 ms (128k); with the
Python wire 25.3 / 96.6 ms (+ pairs 2.3 / 8.6) — the binding change is
required for the 32k ≤ 25 ms box.

Candidate instrumented phases at 128k (after the hash-indexed trie):
vocabulary extraction 4.5–6.3 ms, trie walk 3.7–5.7 ms, finish 0.9–1.3 ms,
open other ~0.3 ms; the pairs list comprehension (~8.6 ms at 128k, ~2.3 ms
at 32k) is the harness's own.

Official `constrained_decode_bench.py` (one subprocess per engine, 3 legs
per side, same session, load 100–160): candidate compile **82–120 ms**
(32k) / **534–868 ms** (128k) vs baseline **560–1787 ms** / **2764–2972
ms** (xgrammar's own compile read 12–692 ms in those windows: the host was
loaded; the quiet-host baseline receipt reads 46–52 ms / 183–626 ms).
Peak RSS candidate **28.7–29.1 MB** vs 50.6–54.2 MB at 32k and
**55.6–56.1 MB** vs 144.3–147.6 MB at 128k.

## Verification

- `cargo test -p parsanol --lib constrain::tests`: 30 passed / 0 failed
  (25 existing — all stateless-wire differential tests included — plus
  `parse_token_wire_keeps_the_value_walk_answers`,
  `the_quotient_trie_build_matches_the_token_sets`,
  `the_lazy_subtree_masks_match_the_token_sets`).
- `cargo clippy -p parsanol --lib --tests -- -D warnings` clean;
  `rustfmt --check` clean; `cargo semver-checks --baseline-rev
  origin/main -p parsanol` green (additive API only).
- Mask wire byte-identical to the published 1.8.40.0 wheel across 41
  prefixes at 32k and 128k (sha256 of each wire compared).
- Compiled-binding tests against this engine: `tests/test_pyo3_binding.py`
  26 passed (incl. the new awkward-vocabulary parity test),
  `tests/test_mask_step_diet.py` + `tests/test_vllm_processor.py` 23
  passed.

## Reproduce

```sh
# published baseline
venv/bin/python benchmarks/published/constrained_decode_bench.py --vocab-size 32768
# candidate (parsanol-python src tree built against the pinned engine)
PYTHONPATH=/path/to/parsanol-python/src venv/bin/python \
  benchmarks/published/constrained_decode_bench.py --vocab-size 32768
```
