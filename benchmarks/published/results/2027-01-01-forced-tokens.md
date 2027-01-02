# Forced-token / jump-forward detection on the mask session (rs#1229) — 2027-01-01

Status: **engine PR open** (parsanol-rs#1245, base main after the 1.8.42
release); binding PR parsanol-python#204. Engine: `SessionOracle`
(`parsanol/src/constrain.rs`) + C ABI
`parsanol_mask_advance_forced_into`.

Host: shared macOS arm64 (Apple M1 Max), load averages 200–520 during
the runs (oversubscribed: the release rebuild took 42 min, the
128-instance simulation 2 min wall for 9.3 s user CPU). Every step cost
below is **thread CPU** (`clock_gettime(CLOCK_THREAD_CPUTIME_ID)`); wall
clock on this host measures the scheduler.

## What changed

Engine (parsanol-rs#1245, additive):

1. `SessionOracle::mask_advance_forced_into(token, max_forced, out) ->
   Result<ForcedRun, usize>`: appends `token` to the session's own prefix
   (`""` = the state at the current prefix), then appends the tokens the
   grammar forces — until the next branching state or `max_forced`
   tokens — and writes the plain mask at the final state.
   `ForcedRun { tokens, text, count, truncated }`: the forced token ids in
   append order, the forced byte/char prefix they cover (`text` =
   concatenation of their texts = the bytes the session prefix grew by),
   the count (model steps skippable before the next branching state), and
   whether the cap stopped the run (resume with `""` from the returned
   state). A short buffer is refused with `Err(wire_len)` without
   advancing the prefix.
2. Detection is charged against the mask builds it replaces: the forced
   loop runs the ordinary `fill_mask_words_step` once per forced state
   with the trie marks logged (`MaskMark`), reads the allowed set's
   longest common prefix off the marks (`forced_lcp_into`: LCA of the
   marked nodes, truncated at a non-singleton class edge), appends the
   LCP bytes and repeats. No extra parse; `SessionOracle::forced_fills()`
   reports the builds a session's forced steps ran.
3. Canonical tokenization: the forced bytes accumulate across states and
   are tokenized greedily (longest vocabulary token first; a token may
   span several forced states). A forced prefix that stops matching a
   vocabulary token ends the run at the last emitted token, with the
   prefix rewound there and the mask built at that state.
4. C ABI `parsanol_mask_advance_forced_into(mask, text, len, max_forced,
   out_buf, out_cap, out_len, out_result)`: wire via `out_buf`/`out_len`,
   run JSON `{"tokens","text","count","truncated"}` via `out_result`
   (freed by `parsanol_parg_free`), `PARSANOL_ERROR_BUFFER_TOO_SMALL`
   sizing without advancing the prefix.
5. Binding parsanol-python#204: `mask_advance_forced(handle, token=None,
   max_forced=256) -> (mask, forced_ids, forced_text, truncated)` on both
   the compiled `MaskSession.advance_forced` path and the ctypes
   `parsanol_mask_advance_forced_into` fallback.

Limits: the forced prefix is the LCP of the allowed token texts, so a
multi-character character-class edge stops it, an accepting or aborted
state forces nothing, and an over-accepted (half-matched) token in the
allowed set can shorten the LCP below the grammar's true forced byte
prefix (always sound: every valid continuation starts with it).

## Corpus and method

- MaskBench (`guidance-ai/jsonschemabench` `maskbench/data`, 11,306 task
  files). The engine's JSON Schema lowering is rs#1227 (not in this PR),
  so the bench carries a small schema→PARG emitter (objects with all
  properties required and `additionalProperties: false`, arrays, strings,
  numbers, booleans, null, enums/consts, `{}`); every other schema is
  skipped and counted: 458 of 11,306 task files emitted, 491 valid
  instances. Deterministic stride sample: **120 schemas / 128 instances**
  (BFCL_simple 126, Github 114, BFCL_java 87, BFCL_parallel 83,
  BFCL_javascript 30, WashingtonPost wikidata tasks 7 — the emitted
  distribution; the sample follows it).
- Vocabulary: the Llama-3.1-8B-Instruct tokenizer, 126,895 tokens after
  dropping empty and invalid-UTF-8 decodes. Instances: MaskBench's regular
  JSON serialization (`json.dumps(data, ensure_ascii=False)`).
- "Model": a deterministic greedy sampler — the longest vocabulary token
  that is a prefix of the remaining instance text — the same sampler
  drives both engines. parsanol: `forced_tokens_probe` (release,
  `mask_advance_forced_into`, `max_forced = 1024`). llguidance 1.9.1: its
  own `grammar_from_json_schema`, the real tokenizer, `compute_ff_tokens`
  / `try_consume_tokens`. Common accepted set: 128/128 instances on both
  engines (0 failures).

## Forced-token share (common 128 instances)

| metric | parsanol (rs#1229) | llguidance 1.9.1 |
|---|---:|---:|
| emitted tokens | 5436 | 4842 |
| forced tokens | 1776 | 1180 |
| **forced-token share** | **32.7%** | **24.4%** |
| forced bytes / total bytes | 6795 / 15625 = **43.5%** | 6211 / 15625 = 39.7% |
| model calls | 3660 | 3662 |
| model calls skipped vs greedy baseline (4846) | **1186 (24.5%)** | 1184 (24.4%) |

The issue's target is at or above llguidance's 12.1–12.7% MaskBench
figure. On this sample both engines exceed it (llguidance itself reads
24.4% here — the emitter subset is literal-heavy), so the same-sample
llguidance run is the comparator. Our forced-token share is higher
(32.7% vs 24.4%) and our forced byte share higher (43.5% vs 39.7%): our
run ends only when the allowed-token LCP empties, and our canonical
tokenization leaves more tokens inside forced runs (3.8 forced bytes per
token vs llguidance's 5.3). The skipped model calls coincide (1186 vs
1184): the same branching decisions.

## Cost — charged against the step it replaces

Thread CPU, same host (load 442–524 during the run):

| | forced step (`mask_advance_forced_into`) | plain advance (`mask_advance_into`) |
|---|---:|---:|
| calls | 3788 (128 initial + 3660 model tokens) | 4846 (greedy token chain) |
| mask builds (fills) | 10583 (`forced_fills` = 3788 call-ending + 6795 forced-state builds) | 4846 |
| thread CPU total | 2.454 s | 2.265 s |
| thread CPU per mask build | **232 µs** | 467 µs |
| thread CPU per emitted token | **451 µs** (5436 tokens) | 467 µs (4846 tokens) |

- Every forced character state costs one ordinary mask build — the build
  the decoder would otherwise have made at that state; there is no extra
  parse (the marks are read off the build itself). `forced_fills` equals
  calls + forced states exactly (3788 + 6795 = 10583; no cap truncation,
  no rewind refill in this run).
- A forced-state build is cheaper than a plain advance call (232 µs vs
  467 µs): the allowed set at a forced state is one token, while every
  plain advance call sits at a branching state with a dense mask.
- Total mask CPU is +8.4% over the plain advance chain for the same
  instances (2.454 s vs 2.265 s), while emitting 12.2% more tokens (the
  forced runs are finer-grained than the greedy baseline); per emitted
  token the forced path is 451 µs vs 467 µs.
- End to end: the decoder skips **1186 model forward passes** (3660 model
  calls vs the 4846-token greedy baseline) at a mask-side premium of
  0.189 s total — **160 µs of extra mask CPU per skipped model step**;
  each skipped step is a full model forward pass (ms-scale on real
  hardware), which is the saving.
- `open_wire` (session open, 126,895-token vocabulary): 5.30 s thread CPU
  for the 120 schemas (44 ms/schema), outside the step cost.

## Caveats

- The sample is the bench-local emitter's subset (120 of 458 eligible
  schemas), not the full MaskBench corpus; forced shares are not
  comparable to the published full-corpus table — the same-sample
  llguidance run is the comparator.
- The "model" is a deterministic greedy tokenizer, not an LLM.
- Single leg; thread CPU only (wall total 124 s measured the scheduler,
  user CPU 9.3 s).
- The forced-token share is sensitive to the vocabulary: with vocabulary
  tokens that cover whole forced spans the share drops toward the
  llguidance figure; the byte share is tokenization-independent.

## Reproduce

```
cargo build --release -p parsanol --example compile_parg --example forced_tokens_probe
python3 benchmarks/published/forced_tokens_bench.py \
  --maskbench-data <jsonschemabench>/maskbench/data \
  --tokenizer <llama3-tokenizer>/tokenizer.json \
  --compiler target/release/examples/compile_parg \
  --probe target/release/examples/forced_tokens_probe \
  --work-dir <work-dir>
```

The script writes the job/instance/vocab files, compiles the artifacts
through the engine's own `compile_source`, runs the probe, runs the
llguidance comparator and prints the common-instance analysis.
