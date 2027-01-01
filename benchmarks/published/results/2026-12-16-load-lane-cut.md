# The load lane: cutting the 12.3 ms artifact load (rs#974; parsanol-python#134, wheel 1.8.9.1)

The load-lane receipt (`2026-12-15-load-lane-pargc.md`, rs#957) read
parsanol 1.8.8.0 packed at 12.3 ms process CPU on the 9 KB JSON benchmark
artifact, behind tree-sitter's verification-free `require` (4.6 ms) and
at ANTLR parity (11.0 ms). This receipt decomposes that load on the
1.8.9.0 wheel, records the cuts, and measures the floor with the same
rotated process-CPU protocol.

## Protocol

- **Artifact**: `parsanol-rs/benchmarks/published/json-artifact.json`
  (9,228 B); its `.pargc` sibling (7,442 B) packed by the 1.8.9.0 engine
  (`PargArtifact.pack`).
- **Timed region**: the exact `competitor_matrix.py load-packed`
  `parsanol-packed` snippet — `import parsanol;
  PargArtifact.from_path(<json path>); list(entry_names())` — with
  `time.process_time_ns()` around it, fresh subprocess per sample,
  `is_packed` asserted.
- **Host**: clean CPython 3.10.5 venv (`--without-pip`, no site
  customizations; this is the regime where the original 12.3 ms was
  captured — pathlib/typing/json are cold at interpreter start). Host
  load average ~100 throughout; process CPU is the comparator.
- **Arms**: `before` = published `parsanol==1.8.9.0` wheel from PyPI
  (extracted); `after` = the 1.8.9.1 source (published as `parsanol==1.8.9.1`, parsanol-python#134); both load the same vendored
  1.8.9.0 engine dylib (identical md5). 3 rotated legs x 3 samples per
  arm (9 samples), min / range / median reported.
- **Decomposition**: separate fresh-process harness timing each step of
  `from_path` with `process_time_ns` (9 samples, min), using each arm's
  own envelope decoder (`json.loads` before, `_json_lite.loads` after).

## Decomposition of the 12.3 ms (process CPU ms, min of 9)

| step | before (1.8.9.0 wheel) | after (1.8.9.1) |
|---|---|---|
| `import parsanol` | **9.031** | **2.008** |
| file read (JSON + `.pargc` sibling stat/read) | 0.051 | 0.048 |
| first lib load (dlopen + ctypes bind) | 0.673 | 0.639 |
| `load_packed` (engine sha256 + envelope checks) | 0.059 | 0.055 |
| `envelope_json` (ctypes + string decode) | 0.024 | 0.022 |
| decode small envelope | 0.037 | 0.033 |
| `_adopt` (edition + default entry) | 0.002 | 0.002 |
| `entry_names()` | 0.001 | 0.001 |
| **sum of steps** | **9.878** | **2.808** |

`import parsanol` was 91% of the load. Its pieces on the clean 3.10
interpreter: `pathlib` ~4-5 ms (imported by `artifact.py` at module load
and by `_ffi._candidate_paths` on first lib load), `typing` ~4.8 ms
(imported by `bindings.py` for a `TYPE_CHECKING` import that never
runs under `from __future__ import annotations`), `json` ~3.9 ms (nearly
all of it `re` through `json.decoder`/`json.scanner`, pulled in only to
`loads` one envelope), `threading` ~2.3 ms (for two `Lock()`s), and the
module definitions. The engine's verification itself is 0.055 ms.

## What changed

- `artifact.py`: no `pathlib` on the load leg — `from_path` uses
  `os.fspath`/`open`/`os.stat` (same sibling/staleness semantics).
- `bindings.py`: `TYPE_CHECKING = False` instead of importing `typing`.
- `_ffi.py`: `_thread.allocate_lock` (builtin, preloaded) instead of
  `threading.Lock` for the two caches; `_candidate_paths` via `os.path`.
- `_json_lite.py` (new): `loads` over CPython's own C scanner
  (`_json.make_scanner`/`scanstring`, 0.03 ms to import) with the
  stdlib decoder's container wrapper; non-str input, malformed text, or a
  Python without `_json` falls back to stdlib `json.loads` (same accepted
  inputs, same `JSONDecodeError`); `dumps` lazily imports `json`.
  All package `json.loads`/`json.dumps` call sites use it.
- `canonical.py`: `math` deferred into `ruby_json_float`.
- `__init__.py`: `bindings_artifact`/`canonical_gate`/`writer` exports
  resolve lazily (PEP 562; `__dir__` preserved); `__version__`/`TestRun`
  unchanged.
- `tests/test_load_gate.py`: regression tests pin the import diet
  (no `typing`/`threading`/`json`/lazy modules), lazy export resolution,
  and `_json_lite` parity/fallback.

No public API change; no new dependency; engine untouched.

## A/B result (3 rotated legs x 3 samples, process CPU ms)

| arm | CPU min [range] | median | wall min | median RSS |
|---|---|---|---|---|
| before-packed (1.8.9.0 wheel) | 10.26 [10.26-13.29] | 10.86 | 10.38 | 16.9 MB |
| **after-packed (1.8.9.1)** | **2.94 [2.94-4.22]** | **3.29** | **2.94** | **14.4 MB** |
| before-json (1.8.9.0 wheel) | 10.03 [10.03-12.00] | 10.67 | 10.05 | 17.2 MB |
| after-json (1.8.9.1) | 3.31 [3.31-4.23] | 3.51 | 3.31 | 14.9 MB |

**-71% CPU on the packed lane** (min 10.26 -> 2.94 ms; median 10.86 ->
3.29) and on the JSON lane (10.03 -> 3.31); RSS -2.5 MB from the stdlib
imports no longer pulled (`pathlib`/`typing`/`re`/`threading`). Section
split (interleaved, 9 samples): `import parsanol` 8.73 -> 2.06 ms,
`from_path` 0.89 -> 0.83 ms, `entry_names()` 0.002 -> 0.003 ms, timed
region min 9.62 -> 2.89 ms. The published-1.8.9.0 baseline here reads
10.26 ms vs the 12.3 ms 1.8.8.0 receipt (different run/host load); the
before/after arms are interleaved on one host, so the cut is measured on
the same terms.

## The official harness on the published 1.8.9.1 wheel

`python3 benchmarks/published/competitor_matrix.py load-packed 3` with
`parsanol==1.8.9.1` installed (this host, process CPU min over 3 rotated
legs): parsanol-packed **4.1 ms** [4.1-4.7], parsanol-json 4.5, antlr
15.4, lark 52.0, tree-sitter 6.2 [6.2-12.5]. The absolute values differ
from the 2026-12-15 receipt's host (tree-sitter 4.6, antrl 11.0, lark
41.7 there); on the same terms, parsanol-packed's position changed:
**below tree-sitter's verification-free `require`** (12.3 -> 4.1 ms on
the official harness).

## The floor (after)

2.94 ms = `ctypes` import ~0.98 ms + `_json_lite`/module definitions
~1.0 ms + dlopen/ctypes bind ~0.64 ms + everything else (file read,
engine sha256 over 7.4 KB + small-envelope decode, envelope decode,
entry_names) ~0.2 ms. The dominant remainder is the stdlib FFI import
(`ctypes`) and the dlopen of the 6.8 MB dylib — not verification, not
the artifact body. `packed` vs `JSON` is now 2.94 vs 3.31 ms (packed is
ahead by 0.37 ms here, both sitting on the same floor); the packed
carrier's body win on real-size artifacts (364 KB `ieee`: 4.44 -> 0.32
ms) is unchanged and cited, not re-measured.

## The verification trade, stated plainly

The load IS the verification: the engine computes one sha256 over the
7.4 KB packed file plus envelope checks in **0.055 ms** (2% of the old
load, 2% of the new floor) and refuses a flipped byte anywhere. The JSON
lane additionally runs the engine's JSON verification (or the Python
canonical mirror under `verify="mirror"`). Nothing on this path was
weakened or skipped: the sha256 gate stays, and at 9 KB removing it
would save at most 0.06 ms — an honest floor does not justify it. The
competitor load rows without a verification gate (tree-sitter's
compiled-C `require`, ANTLR's import, Lark's grammar build) are not
comparable on provenance: on the official harness (same host, 1.8.9.1)
parsanol-packed's 4.1 ms is below tree-sitter's 6.2 ms while still
verifying the artifact bytes; the clean-venv A/B above reads 2.94 ms
for the same tree.

## Reproduce

- Official lanes: `python3 benchmarks/published/competitor_matrix.py load-packed 3`
  with `parsanol==1.8.9.1` installed (the matrix in the section above).
- Clean-venv before/after A/B: fresh subprocess samples of the same
  `parsanol-packed` snippet over the 1.8.9.0 wheel vs the 1.8.9.1 source
  (scratch harness; the protocol is stated in the header).
- Tests: 113 passed, 13 skipped (`PARSANOL_CORPUS_DIR` set; skips are
  the pre-existing explicit-policy/old-library/real-ABI cases), baseline
  wheel 110 passed, 13 skipped. Full suite exercises `_json_lite` over
  every fixture envelope and the corpus conformance set.
