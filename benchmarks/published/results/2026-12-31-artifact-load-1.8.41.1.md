# The artifact-load lane on the published 1.8.41.1 wheel (rs#1216; parsanol-py#195, #196)

The 2026-12-31 same-host head-to-head on the 1.8.41.0 wheel read
parsanol's packed artifact load at **7.9 ms** process CPU against
tree-sitter's verification-free `require` at **5.5 ms** (1.44× loss;
[that receipt](2026-12-31-same-host-headtohead-1.8.41.md)). This receipt
splits the load lane's timed region, records the fix
([parsanol-py#195](https://github.com/parsanol/parsanol-py/pull/195),
wheel 1.8.41.1 [parsanol-py#196](https://github.com/parsanol/parsanol-py/pull/196)),
and re-measures on the **published 1.8.41.1 wheel**.

**Result.** On the published 1.8.41.1 wheel,
`competitor_matrix.py load-packed 2` reads parsanol-packed **3.8 ms**
[3.8–4.3 over three invocations] process CPU against tree-sitter
**5.6 ms** [5.6–8.7] in the same interleaved rounds (win, 1.47×), ANTLR
14.4 ms (win, 3.79×) and Lark 42.3 ms (win, 11.1×), while still
verifying the artifact checksum. The same window reads the 1.8.41.0
wheel at 9.2 ms [9.2–18.5] — the A/B runs are interleaved on one host.

## Where the load lane's CPU went

Interleaved fresh-process phase split (`time.process_time_ns` around
the load lane's exact snippet — `import parsanol;
PargArtifact.from_path(<json path>); list(entry_names())` — with no
stdlib module importing `re` before the timer; 15 rotated legs;
process CPU ms, medians) on the 2026-12-31 host:

| phase | 1.8.41.0 wheel (load ~213) | 1.8.41.1 code (load ~213) | 1.8.41.0 wheel (load ~101) | 1.8.41.1 code (load ~101) | 1.8.26.0 wheel, clean venv (load ~101) |
|---|---:|---:|---:|---:|---:|
| `import parsanol` | 7.16 | **2.55** | 7.07 | **2.83** | 6.66 |
| `PargArtifact.from_path(.pargc)` | 1.17 | 1.18 | 1.04 | 1.01 | 0.97 |
| `entry_names()` | 0.003 | 0.004 | 0.004 | 0.004 | 0.004 |
| **total** | **8.45** | **3.79** | **8.12** | **3.82** | **7.76** |

The engine load is not the regression: `from_path(.pargc)` — ctypes
dlopen of `libparsanol` (9.45 MB) + `parsanol_parg_artifact_load` (the
sha256 gate and the packed-header checks) + small-envelope decode — is
1.0–1.2 ms on both 1.8.41 wheels in every window, and 0.97–1.39 ms on
the 1.8.26.0 ctypes wheel. The import was:

- **`_ffi` imported the PyO3 extension eagerly.**
  `from . import _native` dlopened `_native.abi3.so` (13.85 MB) at
  package import (~1 ms CPU cold, ~5 ms at host load ~300). The load
  lane never calls it: the packed load runs through the ctypes
  `libparsanol.dylib`. A `python -X importtime` on the 1.8.41.0 wheel
  attributes 13.5 ms self-time (instrumented) to `parsanol._native`.
- **`artifact.py` imported `re` for the schema-version regex**
  (`^(\d+)\.(\d+)\.(\d+)\Z`); `re` pulls `enum`/`functools`/`sre_compile`
  etc. (3.3–3.7 ms standalone on this host). This was present in
  1.8.26.0 too: measured on a clean interpreter the 1.8.26.0 wheel's
  import is 6.66–7.65 ms, the same shape as 1.8.41.0's.

The 2026-12-27 same-host receipt read 3.2 ms packed on 1.8.26.0 because
its interpreter (`scratch/same-host/venv-sys/bin/python`) preloads `re`
at startup: that venv carries editable-install `.pth` finders
(leptris/pyenprot/unidpp) that import `re` before user code
(`"re" in sys.modules` at startup is `True`). With `re` already loaded,
1.8.26.0's import is 2.23 ms and the timed region 3.25 ms — the same
mechanism this fix now gives every clean interpreter. On a clean venv
the 1.8.26.0 ctypes wheel and the 1.8.41.0 wheel load at the same speed
(7.76 vs 8.12 ms total, load ~101).

## What changed (parsanol-py#195 → 188c550; wheel 1.8.41.1 #196 → 5d37a62)

- `_ffi.py`: `_native` is imported on first use (`_get_native()`, cached
  into the module globals); `_ffi._native`, `_ffi.mask_step` and
  `_ffi.mask_advance` resolve through the module `__getattr__` (PEP 562)
  and cache. `mask_step`/`mask_advance` still resolve to the extension's
  vectorcall dispatchers (`_native.mask_step_dispatch` /
  `mask_advance_dispatch`) when exported — no Python frame is added to
  the mask step. Tests that set `_ffi._native = None` or call
  `_native_eligible` behave as before.
- `artifact.py`: the schema-version check is a `str.split(".")` +
  `str.isdecimal()` check (exactly three decimal-digit components,
  Unicode decimal digits accepted, trailing newline rejected — the same
  accept/reject set as the regex, pinned by a parity test).
- Tests: `tests/test_load_gate.py`
  (`test_the_load_leg_imports_neither_re_nor_the_native_extension`,
  `test_the_native_binding_and_mask_entries_resolve_lazily`) and
  `tests/test_schema_version.py`
  (`test_the_schema_version_parser_matches_the_regex_it_replaced`).
- No engine change: engine 1.8.41 and the C ABI are untouched
  (`parsanol-rs-version.txt` `7b451c8…` kept).
- Published: parsanol-py `release.yml` run
  [52958279964](https://github.com/parsanol/parsanol-py/actions/runs/52958279964)
  on main `5d37a62` — wheels → publish → audit (ubuntu-22.04, macos-15,
  windows-2022) all success; `parsanol==1.8.41.1` on PyPI.
- Wheel measured:
  `parsanol-1.8.41.1-cp39-abi3-macosx_11_0_universal2.whl`
  (8,885,607 B, sha256 `2e8dcc384d0df0348b3b3dc978de22bd02870cef05e2ef9fa946aaa3a7b083f5`).

## Phase split on the published wheels (loaded host, 12:59–13:02 UTC, load 287–348)

15 interleaved fresh-process legs (`ab_load2.py`), process CPU ms,
medians; each arm the published wheel from PyPI:

| variant (published wheel, venv) | import | load (`.pargc`) | `entry_names()` | total |
|---|---:|---:|---:|---:|
| **1.8.41.1** (venv with lark 1.3.1 / antlr4 4.13.2) | **8.29** | 2.46 | 0.010 | 10.76 |
| 1.8.41.0 (same venv shape) | 20.04 | 2.52 | 0.010 | 22.69 |
| 1.8.41.1 (clean venv) | 7.88 | 2.86 | 0.010 | 10.69 |
| 1.8.26.0 (clean venv, ctypes wheel) | 18.19 | 2.47 | 0.010 | 20.65 |

Second 9-leg interleaved pass in the same window: 1.8.41.1 import 7.81 /
load 2.54 / total 10.28; 1.8.41.0 import 20.33 / load 2.60 / total 22.95.

The absolute numbers are inflated by the host load (the same split at
load ~101 read 7.07 → 2.83 ms import and at load ~213 7.16 → 2.55);
the ratio holds in every window — the import is ~2.5× lighter and the
load phase is unchanged (1.0–1.2 ms at load ≤213, 2.5–2.9 ms at load
≥287). The `native` column `ab_load2.py` prints is the extension's
availability (read after the timer); `"parsanol._native" in sys.modules`
right after `import parsanol` and after `from_path` is `False`.

## The same-host harness on the published 1.8.41.1 wheel

`competitor_matrix.py load-packed 2` (2 rotated legs per invocation,
fresh process per engine per leg, process CPU min over legs, peak RSS
median `ru_maxrss`), three invocations per wheel alternating
1.8.41.1/1.8.41.0 venvs in one window. Host: Apple M1 Max (arm64),
10 cores, 64 GB, macOS 14.1.1 (Darwin 23.1.0), CPython 3.10.5 arm64,
node v24.24.0, tree-sitter npm 0.21.1 + tree-sitter-json; **host load
287–312** during the six invocations (the host runs other build/agent
jobs: recorded, not controlled). Inputs: `benchmarks/published/json-artifact.json`
9,228 B sha256 `0e2de279…1c5bff66`; its `.pargc` sibling 7,784 B sha256
`1250d996…0a8f9f714` packed by the 1.8.41.1 wheel, byte-identical to
the 1.8.41.0 pack.

| engine | 1.8.41.1 rounds: load CPU min [range] | peak RSS | 1.8.41.0 reference, same window |
|---|---:|---:|---:|
| **parsanol 1.8.41.1 packed (`.pargc`)** | **3.8 ms [3.8–4.3]** | 15.0 MB | 9.2 ms [9.2–18.5] |
| parsanol 1.8.41.1 JSON | 4.5 ms [4.5–5.6] | 15.7 MB | 8.6 ms [8.6–17.5] |
| tree-sitter 0.21.1 (`require`, no artifact, no checksum) | 5.6 ms [5.6–8.7] | 45.2 MB | 4.7 ms [4.7–16.7] |
| ANTLR 4.13.2 (runtime + lexer + parser) | 14.4 ms [14.4–16.7] | 16.2 MB | 13.7 ms [13.7–39.3] |
| Lark 1.3.1 (grammar build) | 42.3 ms [42.3–48.7] | 23.0 MB | 47.4 ms [47.4–126.3] |

Per-invocation pairs on the 1.8.41.1 rounds (packed vs tree-sitter, same
invocation): 4.3 vs 5.6; 4.1 vs 7.3; 3.8 vs 8.7.

Verdicts (both sides, published 1.8.41.1, this window): parsanol packed
**win** vs tree-sitter's verification-free `require` (1.47×; 3.8 vs
5.6 — also below the 2026-12-31 receipt's tree-sitter 5.5 ms), **win**
vs ANTLR (3.79×), **win** vs Lark (11.1×). The 1.8.41.0 reference in
the same window reproduces the loss (9.2 vs 4.7 = 1.96×; the 2026-12-31
refresh read 7.9 vs 5.5 = 1.44× at load 180–183).

## The lower-load window (pre-publish copy, byte-identical Python modules)

The published wheel's Python modules are byte-identical to the
`candidate` package copy measured before the release (`_ffi.py`,
`artifact.py`, `_json_lite.py`, `bindings.py`, `canonical.py`,
`__init__.py` compared), so the earlier lower-load windows apply to the
same code:

- **load ~101** (10:05 UTC), 15 interleaved legs: 1.8.41.0 import 7.07 /
  load 1.04 / total 8.12; 1.8.26.0 clean 6.66 / 0.97 / 7.76; fix copy
  2.83 / 1.01 / 3.82.
- **load ~134** (09:56 UTC), 15 interleaved legs: 1.8.41.0 import 8.12 /
  load 1.02 / total 9.07; 1.8.26.0 clean 7.65 / 1.39 / 9.14; fix copy
  3.54 / 1.09 / 4.78.
- **load ~205** (09:50 UTC), official harness, 3 alternating rounds per
  arm (1.8.41.0 wheel vs the fix copy): packed 7.8 / 7.3 / 9.2 ms vs
  **5.2 / 3.5 / 3.4 ms**; tree-sitter 7.5 / 4.6 / 5.9 vs 6.2 / 7.1 /
  4.7 ms; fix-copy RSS 15.2–15.4 MB vs 16.5–17.0 MB.

## Residual

- `import parsanol` still costs ~2.5–2.8 ms at low host load (ctypes
  ~1.0–1.2 ms + the package's own module bodies, `_json_lite` and
  canonical/bindings definitions; `python -X importtime` totals 6.0 ms
  instrumented). `parsanol.__version__` lazily imports
  `importlib.metadata` (which pulls `re`) on first access — not on the
  load leg.
- The load phase is the ctypes dlopen + checksum/packed-header check;
  unchanged by this fix.
- The loaded-host numbers (3.8 ms packed, tree-sitter 5.6 ms) sit above
  the lower-load window (3.4 ms packed, tree-sitter 4.6–7.5 ms); the
  tree-sitter row moves with host load too (4.6–8.7 ms across windows).
- No verification was removed: the engine still checksums the packed
  file (0.055 ms) and refuses a flipped byte.

## Reproduce

- Phase split: `python3 ab_load2.py 15 benchmarks/published/json-artifact.pargc
  p18411=<venv-18411 python> p18410=<venv-1.8.41.0 python> ...`
  (fresh subprocess per leg, rotated; the child imports nothing that
  pulls `re` before the timer).
- Official lane: `python3 benchmarks/published/competitor_matrix.py
  load-packed 2` with `parsanol==1.8.41.1` installed and
  `NODE_PATH` pointing at a directory holding `tree-sitter` and
  `tree-sitter-json`; alternated with a venv holding `parsanol==1.8.41.0`.
- Wheel: `pip install parsanol==1.8.41.1` (PyPI, release run 52958279964).
