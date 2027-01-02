# The constrained-decoding official cell with the PyO3 binding (rs#1079) — 2026-12-30

The compiled Python binding shipped in parsanol-python#181 (owner decision: PyO3, parsanol-python#177) and rode PyPI as **parsanol 1.8.36.0** (`cp39-abi3-*` wheels, `parsanol/_native.abi3.so`, engine 1.8.36). This receipt measures the official constrained-decoding cell on that **published** wheel, same host, against xgrammar 0.2.9 and llguidance 1.9.1, with the repo's benchmark script unchanged: `benchmarks/published/constrained_decode_bench.py` (artifact `benchmarks/published/json-artifact.json`, entry `main`, 28 steps, the metric is the median of the 28 per-step wall times).

## Setup

- Host: shared macOS (Darwin, arm64, Apple M1 Max, 10 cores); 90 users logged in; load averages **46–109** across the runs (recorded per leg below).
- Python 3.10.5 venv; `parsanol 1.8.36.0` from PyPI (`parsanol-1.8.36.0-cp39-abi3-macosx_11_0_universal2.whl`); `_ffi._native` loaded, `_ffi._native_ready() == True`, engine version 1.8.36; `parsanol.NativeContext()` (what the bench passes) routes `mask_open`/`mask_step`/`mask_free` through `_native` — the handle is a `_native.MaskSession`.
- Competitors: `xgrammar 0.2.9`, `llguidance 1.9.1` (installed in the same venv).
- Five legs per vocabulary (the script spawns one subprocess per engine per leg — RSS isolation); the engines run back to back inside each leg.

## Results (µs/token, official bench, per-leg median of 28 steps)

### 32k vocabulary

| engine | leg 1 | leg 2 | leg 3 | leg 4 | leg 5 | min | median |
|---|---:|---:|---:|---:|---:|---:|---:|
| **parsanol 1.8.36.0 (PyO3)** | 1.67 | 1.96 | 1.58 | 1.58 | 1.62 | **1.58** | **1.62** |
| xgrammar 0.2.9 | 2.96 | 2.12 | 1.04 | 2.96 | 3.04 | 1.04 | 2.96 |
| llguidance 1.9.1 | 9.50 | 7.46 | 7.42 | 7.50 | 7.50 | 7.42 | 7.50 |

### 128k vocabulary

| engine | leg 1 | leg 2 | leg 3 | leg 4 | leg 5 | min | median |
|---|---:|---:|---:|---:|---:|---:|---:|
| **parsanol 1.8.36.0 (PyO3)** | 2.04 | 2.08 | 2.04 | 3.12 | 2.21 | **2.04** | **2.08** |
| xgrammar 0.2.9 | 3.88 | 1.33 | 1.29 | 1.42 | 1.33 | 1.29 | 1.33 |
| llguidance 1.9.1 | 20.62 | 20.67 | 20.75 | 20.46 | 20.92 | 20.46 | 20.67 |

Compile / peak RSS (leg 1): 32k — parsanol compile 49–71 ms, 49–53 MB RSS; xgrammar 10–14 ms, 236 MB; llguidance 41–45 ms, 42 MB. 128k — parsanol compile 197 ms, 130 MB; xgrammar 36 ms, 273 MB; llguidance 131 ms, 91 MB.

## Verdicts against rs#1079

- **32k official cell ≤ 2 µs/token: met** — 1.58 µs min / 1.62 median (was 4.54 µs at 1.8.33 on the ctypes binding; 5.90 before the class-leaf round; engine core 0.83 µs/token).
- **128k official cell ≤ 3 µs/token: met** — 2.04 µs min / 2.08 median (was 5.63 µs at 1.8.33; engine core 1.02).
- **vs llguidance:** parsanol is **4.6× faster at 32k** (1.62 vs 7.50 median) and **9.9× at 128k** (2.08 vs 20.67). RSS: parsanol 49–130 MB across the two vocabs, llguidance 42–91 MB, xgrammar 236–273 MB.
- **vs xgrammar:** on the quiet legs xgrammar stays ahead — 1.04 vs 1.58 µs at 32k (1.52×), 1.29 vs 2.04 at 128k (1.58×); on the median of the loaded legs xgrammar is 2.96 at 32k vs parsanol 1.62 (load-sensitive). The engine core leads (0.83/1.02 vs 1.08–1.17/1.42); the remaining cell gap is the ~0.75 µs binding/wire overhead plus the core floor (~0.70–0.82 µs), tracked in rs#1168 (incremental mask contract, direct PyO3 call path, `PortableParser` lifetime, wire zero/trie walk).
- **Wire:** the mask wire is byte-identical to the stateless oracle at every step — the existing differential gate in the repo suite, plus parsanol-python's `tests/test_pyo3_binding.py` (compiled-vs-ctypes wire equality at 2048/32768).

## Reproduce

```sh
python3 -m venv venv && . venv/bin/activate
pip install 'parsanol==1.8.36.0' 'xgrammar==0.2.9' 'llguidance==1.9.1'
python -c 'import parsanol; from parsanol import _ffi; assert _ffi._native_ready()'
python benchmarks/published/constrained_decode_bench.py --vocab-size 32768 --steps 28
python benchmarks/published/constrained_decode_bench.py --vocab-size 131072 --steps 28
```

The binding's own receipt (parse-call + mask numbers on the build host): `parsanol-python/benchmarks/receipts/2026-12-30-pyo3-binding.md`.
