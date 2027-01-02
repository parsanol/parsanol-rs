# The constrained-decoding `mask_open` compile latency on the published 1.8.42.0 wheel (rs#1206) — 2027-01-01

Status: **confirmed on the published PyPI wheel**. Targets: `mask_open`
**≤ 25 ms at 32k** and **≤ 100 ms at 128k**.

**Result.** On the published PyPI wheel **parsanol 1.8.42.0** (engine
1.8.42), `mask_open` compiles a 32k-token vocabulary in **9.24 ms** and
a 128k-token vocabulary in **29.44 ms** calling-thread CPU (minimum over
4 interleaved fresh-process legs; shared host load 168–200). Both boxes
pass with margin: **2.7× inside the 25 ms box at 32k, 3.4× inside the
100 ms box at 128k**. In the same interleaved window the published
1.8.40.0 wheel reads **57.34 ms / 236.49 ms** (6.2× / 8.0× slower); the
earlier candidate-build receipt read 6.7 / 24.9 ms against a 55.1 /
212.5 ms baseline
([the candidate receipt](2026-12-31-mask-open-compile.md)).

The change landed in engine parsanol-rs#1217 (squash
`1b20669f67cc968d1efff430dc159791f84ca76a`; engine 1.8.42 release
commit `e8abb4a2b21e4dab083aa6170a16d710d2bee3cb`, tag
`parsanol-v1.8.42`) and binding parsanol-python#197. Both are in the
1.8.42.0 PyPI wheel from parsanol-py release workflow run
[53000620969](https://github.com/parsanol/parsanol-py/actions/runs/53000620969)
(attempt 3, parsanol-py main `a211c42`; wheel uploaded
2026-12-31T18:55:08Z). 1.8.42.1 (parsanol-py#203) was not yet on PyPI
when this was measured (PyPI latest was 1.8.42.0); it is the same
engine 1.8.42 line with the same binding path.

What changed (direct vocabulary-list open, streaming wire decode,
single-pass hash-indexed trie build, lazy subtree masks) and its
engine-only decomposition are recorded in
[the candidate receipt](2026-12-31-mask-open-compile.md).

## Wheel measured

- `parsanol-1.8.42.0-cp39-abi3-macosx_11_0_universal2.whl` —
  9,190,962 B, sha256
  `566512027ec03dc01858d5e1f6b04fefc6742ab3fa9ba13fa50274ffb045eafb`
  (matches the PyPI JSON digest; downloaded from files.pythonhosted.org
  and installed from that wheel — no source tree, no `PYTHONPATH`).
- Fresh Python 3.10.5 venv (`pip install --only-binary --no-deps`);
  `parsanol.__version__` 1.8.42.0, `parsanol.engine_version()` 1.8.42,
  `parsanol._ffi._native_ready()` True. Competitors in the same venv:
  xgrammar 0.2.9, llguidance 1.9.1 (same versions as the baseline
  receipt).
- Host: shared macOS arm64 (Apple M1 Max); measured 2026-12-31
  18:56–19:02 UTC; host load averages 168–200 during the thread-CPU legs
  and 154–171 during the official-harness legs. The host was heavily
  loaded, so wall-clock numbers are inflated; as in the candidate
  receipt, the acceptance metric is calling-thread CPU
  (`time.thread_time_ns`), not wall time.
- Harness: `benchmarks/published/constrained_decode_bench.py` and
  `json-artifact.json` from parsanol-rs main `813fad8b`, unmodified
  (last changed `c09bb4a2` and `ecaa856a`).

## Published-wheel `mask_open` compile (thread CPU)

Fresh subprocess per leg, the official harness's exact call expression
(`mask_open(wire, "main", [(i, tok) for ...], context=ctx)`), timed
with `time.thread_time_ns()`, 4 legs per wheel and vocabulary,
interleaved old/new leg by leg:

| vocab | wheel | `mask_open` thread CPU, min of 4 legs | all 4 legs (ms) | box | verdict |
|---|---:|---:|---|---:|---|
| 32768 | published 1.8.40.0 | 57.34 ms | 57.34, 58.85, 60.92, 64.87 | — | baseline |
| 32768 | published 1.8.42.0 | **9.24 ms** | 9.24, 10.45, 10.80, 13.07 | ≤ 25 ms | **PASS** |
| 131072 | published 1.8.40.0 | 236.49 ms | 236.49, 237.40, 242.61, 246.35 | — | baseline |
| 131072 | published 1.8.42.0 | **29.44 ms** | 29.44, 30.56, 30.98, 31.18 | ≤ 100 ms | **PASS** |

Per-leg host load: 32k old 199–200, new 195–200; 128k old 169–195, new
168–186. The same-window 1.8.40.0 baseline reproduces the earlier
55.1 / 212.5 ms (slightly higher under this window's load); the
published wheel sits a few ms above the candidate build's 6.7 / 24.9 ms
and far inside the box.

### Decomposition (same window, thread CPU)

| vocab | wheel | pairs list | Python wire (`_vocab_wire_text`) | engine open (native) | total, harness-shape first open |
|---|---:|---:|---:|---:|---:|
| 32768 | 1.8.40.0 | 2.30 ms | 20.40 ms (built by `mask_open`) | 29.3 ms (wire path) | 57.34 ms |
| 32768 | 1.8.42.0 | 1.79 ms | not called | 3.26 ms (direct list) | **9.24 ms** |
| 131072 | 1.8.40.0 | 7.50 ms | 85.97 ms (built by `mask_open`) | 110.6 ms (wire path) | 236.49 ms |
| 131072 | 1.8.42.0 | 7.97 ms | not called | 13.05 ms (direct list) | **29.44 ms** |

- Pairs list: min over 3 reps within each leg, min over 4 legs.
- Python wire: `_vocab_wire_text` alone, min over 3 reps (its
  `_vocab_wire_len` companion adds ~3 / 7 ms: the combined wire helper
  read 23.3 / 93.2 ms on 1.8.40.0). On 1.8.42.0 the helper is still
  exposed for the fallback/ctypes path but `mask_open` does not call it
  (the installed `_ffi.py` calls `native.mask_open(artifact_json, entry,
  vocab, None)` directly; timed only for reference at 19.6 / 86.0 ms).
- Engine open: `_native.mask_open` with a prebuilt pairs list (direct
  path, 1.8.42.0) or prebuilt wire (wire path, 1.8.40.0), min of 3 warm
  reps; through `_ffi.mask_open` with a prebuilt list the open reads
  2.91 / 12.05 ms (1.8.42.0) and 50.96 / 206.66 ms (1.8.40.0, wire +
  len + native).
- The decomposition items are measured separately from the cold
  first-open total; the gap is the fresh-process first-open allocation
  cost. Pre-warming the one-time native loads (`ctx.load()` 1.08 ms +
  `_get_native()` 1.44 ms CPU at load ~95) before the timer reads
  10.2 / 30.9 ms on single legs at load ~92 — the total is not the
  lazy `_native` import.

## Official `constrained_decode_bench.py` legs on the published wheels

Unmodified `benchmarks/published/constrained_decode_bench.py --steps 28`
(one subprocess per engine, 4 interleaved legs per wheel and
vocabulary; host load 154–171). `compile` is the harness's own wall
`perf_counter` timing, min and median over the 4 legs:

| vocab | wheel | parsanol compile (min; all 4 legs, ms) | parsanol peak RSS | xgrammar 0.2.9 compile min | llguidance 1.9.1 compile min |
|---|---:|---:|---:|---:|---:|
| 32768 | published 1.8.40.0 | 302.7 ms (302.7, 545.3, 602.3, 645.3) | 52.3–53.2 MB | 14.0 ms | 318.3 ms |
| 32768 | published 1.8.42.0 | **9.1 ms** (9.1, 9.2, 41.6, 78.1) | **28.3–28.5 MB** | 11.2 ms | 177.5 ms |
| 131072 | published 1.8.40.0 | 818.0 ms (818.0, 980.4, 1191.8, 1888.7) | 141.6–145.5 MB | 64.4 ms | 548.4 ms |
| 131072 | published 1.8.42.0 | **77.2 ms** (77.2, 98.0, 120.7, 123.4) | **55.0–55.4 MB** | 154.3 ms | 597.6 ms |

The harness's positive content assertions held on every leg (the 28
mask steps returned a non-empty, non-zero mask wire). Mask-step medians
(µs/token, per-leg median of 28 steps, min/median over legs): 1.8.42.0
32k 1.00 / 1.19, 128k 1.38 / 2.40; 1.8.40.0 32k 1.12 / 1.58, 128k
1.71 / 1.73. Competitor compile medians in these loaded legs: xgrammar
112.3 ms (32k) / 165.2 ms (128k), llguidance 361.5 / 737.0 ms. The
separate rs#1241 mask string-span defect affects the mask contents, not
`mask_open`'s compile path or timing; the numbers here are unaffected.

## Verification

- Wheel sha256 equals the PyPI JSON digest; installed version 1.8.42.0,
  `engine_version()` 1.8.42, `_native_ready()` True.
- The installed `_ffi.mask_open` takes the direct vocabulary-list path
  (`native.mask_open(artifact_json, entry, vocab, None)`), with
  `_vocab_wire_text` only on the fallback/ctypes path — confirmed by
  reading the installed `_ffi.py` and by the timing (engine open
  3.26 ms vs the 20.4 ms wire helper at 32k).
- The change-level verification (crate tests, clippy, semver-checks, the
  mask-wire parity comparison against 1.8.40.0) is recorded in
  [the candidate receipt](2026-12-31-mask-open-compile.md); no engine
  change was made in this confirmation, which adds the published-wheel
  measurement.
- Harness and artifact unmodified from origin/main `813fad8b`.

## Reproduce

```sh
python3.10 -m venv venv-1842 && venv-1842/bin/pip install \
  parsanol==1.8.42.0 xgrammar==0.2.9 llguidance==1.9.1
venv-1842/bin/python benchmarks/published/constrained_decode_bench.py \
  --vocab-size 32768
venv-1842/bin/python benchmarks/published/constrained_decode_bench.py \
  --vocab-size 131072
```
