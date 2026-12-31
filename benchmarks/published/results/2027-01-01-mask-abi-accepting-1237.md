# The mask ABI accepting bit (rs#1237) — 2027-01-01

Status: **engine PR open** (this PR, base main at the 1.8.43 release); binding
PR parsanol-python follows the engine merge, pinned to its merge commit.
Engine: `SessionOracle::prefix_accepting`
(`parsanol/src/constrain.rs`) + C ABI `parsanol_mask_accepting`.

Host: shared macOS arm64 (Apple M1 Max), load averages 68–102 during the
runs. Every step cost below is **thread CPU** (`time.thread_time_ns`);
wall clock on this host measures the scheduler. Modes interleaved per
round, one fresh session per mode per round.

## What changed

Engine (parsanol-rs, additive):

1. `SessionOracle::prefix_accepting(&self) -> bool` reports whether the
   session's current prefix parses completely — the grammar's accepting
   state at the prefix of the session's latest step (`mask_for`,
   `mask_for_wire*`, `mask_advance_into`, `mask_advance_forced_into`,
   `extends`; `update` / `adopt_update` carry the candidate's verdict). The
   step's own prefix parse already produced the verdict
   (`MaskStepOutcome.prefix_ok`), so the query runs no parse and adds no
   per-step cost. A freshly opened session reports `false`.
2. C ABI `parsanol_mask_accepting(const ParsanolMask *mask) -> c_int`: `1`
   accepting, `0` not, `PARSANOL_ERROR_NULL_POINTER` on a null handle with
   the last error set. Exported from `parsanol-ffi`.
3. The mask wire is unchanged (byte-identical to the stateless oracle;
   pinned by the engine and binding differential tests).
4. Binding parsanol-python: `parsanol._ffi.mask_accepting(handle)`
   on the ctypes cdylib path (`parsanol_mask_accepting`) and the compiled
   PyO3 path (`MaskSession.accepting` / the `mask_accepting` pyfunction).
5. Also in the same round: an invalid `Re` pattern is rejected at every
   open path (`SessionOracle::new` / `open_wire` / `open_with_vocab`,
   `parsanol_mask_open`) with the named `PargError::InvalidRegex` instead
   of opening a silently-dead session.

## Cost removed

The adapters' stop-token policy ran a full-prefix parse per step before
the bit existed: `ParsanolMaskSession.is_accepting()` (a `PargArtifact.parse`
of the decoded prefix). The table reads that old per-step probe against
the cost of the query that replaces it. `query_ctypes` is the cdylib
`parsanol_mask_accepting` call on a ctypes handle; `query_compiled` is
the PyO3 `MaskSession.accepting`/`mask_accepting` call. `parse_only` is
the same full-prefix `PargArtifact.parse` alone.

### 28-step cell — the `constrained_decode_bench.py` trajectory prefix

Walk: first 28 bytes of the JSON document (one byte token per step),
32768-token vocabulary (256 single-byte tokens + `zzNNNNNN` fillers),
28 steps × 12 rounds = 336 samples per mode. Host load 75.6 / 92.8 / 101.6
at start and end of the run.

| per-step probe (thread CPU) | min | per-session median | median (all) | wall median (all) |
|---|---:|---:|---:|---:|
| `adapter_probe` — old `is_accepting()` full parse | 23.208 µs | 47.938 µs | **47.291 µs** | 250.959 µs |
| `parse_only` — the full-prefix `PargArtifact.parse` alone | 17.583 µs | 37.990 µs | 40.438 µs | 221.084 µs |
| `query_ctypes` — `parsanol_mask_accepting` (ctypes) | 1.833 µs | 3.875 µs | **3.917 µs** | 3.458 µs |
| `query_compiled` — PyO3 `mask_accepting` | 1.041 µs | 1.781 µs | **1.917 µs** | 1.500 µs |

| per-step total (advance + query, thread CPU) | step median (all) | query median (all) | total min | total median (all) | per-session median |
|---|---:|---:|---:|---:|---:|
| `query_ctypes` | 15.812 µs | 3.917 µs | 7.125 µs | 19.709 µs | 20.520 µs |
| `query_compiled` | 7.042 µs | 1.917 µs | 3.000 µs | 9.271 µs | 8.677 µs |

Per-step probe cost removed: **47.291 → 1.917 µs median (45.374 µs,
96.0%)** on the compiled path and **47.291 → 3.917 µs (43.374 µs, 91.7%)**
on the ctypes path; on the minimum **23.208 → 1.041 µs** compiled /
**1.833 µs** ctypes (95.5% / 92.1%). The remaining query cost is the
binding/ABI call floor (~1–2 µs compiled, ~2–4 µs ctypes). The combined
compiled step (mask advance + query) is 9.271 µs median (3.000 µs min)
against the old probe alone at 47.291 µs median.

### 91-step cell — the full document (the accepting flip included)

Same walk, all 91 bytes of the document, 91 steps × 12 rounds = 1092
samples per mode. Host load 68.0 / 90.6 / 100.8 at start and end. The
only accepting prefix is the final byte (`}`); the old adapter's
`is_accepting()` caches the terminated-step verdict computed during
`accept_tokens`, so its 0.667 µs min is the cached read, not a parse.

| per-step probe (thread CPU) | min | per-session median | median (all) | wall median (all) |
|---|---:|---:|---:|---:|
| `adapter_probe` — old `is_accepting()` | 0.667 µs (cached, terminated step) | 42.166 µs | **40.687 µs** | 262.438 µs |
| `parse_only` — full-prefix `PargArtifact.parse` alone | 12.166 µs | 42.499 µs | 40.230 µs | 304.042 µs |
| `query_ctypes` | 1.583 µs | 3.083 µs | **3.146 µs** | 2.708 µs |
| `query_compiled` | 1.000 µs | 1.562 µs | **1.666 µs** | 1.209 µs |

| per-step total (advance + query, thread CPU) | step median (all) | query median (all) | total min | total median (all) | per-session median |
|---|---:|---:|---:|---:|---:|
| `query_ctypes` | 15.812 µs | 3.146 µs | 5.875 µs | 20.084 µs | 18.021 µs |
| `query_compiled` | 6.208 µs | 1.666 µs | 2.875 µs | 8.688 µs | 8.146 µs |

Per-step probe cost removed: **40.687 → 1.666 µs median (39.021 µs,
95.9%)** compiled and **40.687 → 3.146 µs (37.541 µs, 92.3%)** ctypes;
minimum parse 12.166 µs → query 1.000 / 1.583 µs.

## Parity

Every timed step in every mode asserts the query/verdict against a full
prefix parse (`PargArtifact.parse` of the decoded prefix) — on the
28-step and 91-step walks the verdicts agree at every step (false until
the final `}` of the 91-step walk, true after it). The engine's
differential test (`prefix_accepting_matches_a_full_prefix_parse_rs1237`)
pins the bit against `PargArtifact::parse_shape` at every incremental
advance step of `{"key": 1}` (accepting flips true exactly at the
complete document), at twelve whole-prefix probes, and after forced-token
steps; the C ABI test
(`c_mask_accepting_matches_a_full_prefix_parse_rs1237`) does the same
through `parsanol_mask_accepting`, and the binding test
(`tests/test_mask_accepting.py`) pins compiled-vs-ctypes parity. The mask
wire is unchanged: the Rust tests compare it byte-for-byte with the
stateless `MaskEmitter` at accepting and non-accepting steps.

## Caveats

- One host, one 32768-token vocabulary; thread CPU only (wall clock
  measured the scheduler at load 68–102).
- The trajectory is the deterministic JSON-document byte walk of
  `constrained_decode_bench.py` (28-step prefix; 91-step full document),
  not an LLM rollout.
- `adapter_probe` and `parse_only` measure the same full-prefix parse from
  different wrappers; their median gap (47.3 vs 40.4 µs in the 28-step
  cell) is mode order and host noise, not a property of the probe.
- The engine was built from the branch content before the 1.8.43 release
  bump (release cdylib + abi3 PyO3 extension; the run reports engine
  version 1.8.42, the code is identical to this branch); the
  published-wheel confirmation follows the next all-runtimes train.

## Reproduce

```
PYTHONPATH=<parsanol-python>/src python3 benchmarks/published/mask_accepting_bench.py \
  --artifact benchmarks/published/json-artifact.json --entry main \
  --vocab-size 32768 --steps 28 --sessions 12
PYTHONPATH=<parsanol-python>/src python3 benchmarks/published/mask_accepting_bench.py \
  --artifact benchmarks/published/json-artifact.json --entry main \
  --vocab-size 32768 --steps 91 --sessions 12
```
