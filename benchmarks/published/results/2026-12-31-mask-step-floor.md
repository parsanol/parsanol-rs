# The constrained-decoding mask-step floor (rs#1168) — 2026-12-31

Status: **the published-wheel acceptance boxes (≤ 1.0 µs/token at 32k,
≤ 1.3 µs/token at 128k on the official cell) are NOT met yet.** The work
is staged on two branches that need a release train before a published
wheel can be measured:

- engine: `parsanol-rs` PR #1190 (`feat/1168-floor`, commit `8fb1e10`):
  shared wire-open path, precomputed `string_span_table` / `re_class`
  tables, boxed edit frame in `DenseCache`, inlined hot parser helpers.
- binding: `parsanol-python` branch `feat/1168-floor` (commit `0167170`,
  based on `b9517e0`, engine pin still 1.8.38 — the binding needs the
  engine release that contains #1190 and calls the engine's Rust session
  directly: `SessionOracle::open_wire` / `mask_for_wire_into` /
  `mask_advance_into`, raw `METH_FASTCALL` dispatch entries,
  `PyUnicode_AsUTF8AndSize` fast path, no per-step mutex).

Everything below was measured on the shared macOS host (Darwin arm64,
Apple M1 Max, load averages 45–85 during the runs, recorded per block),
with `benchmarks/published/constrained_decode_bench.py` and its
`json-artifact.json` unchanged, against `xgrammar 0.2.9` and
`llguidance 1.9.1` in one Python 3.10.5 venv. The published baseline is
**parsanol 1.8.37.0** from PyPI (`_ffi._native_ready() == True`, engine
1.8.37); the candidate is the binding branch built against the engine
branch (engine 1.8.38 + #1190, `_ffi._native_ready() == True`).

## Official bench script (one fresh subprocess per engine, median of 28 steps)

µs/token (`mask_us_per_token` from the script):

| run | vocab | load | parsanol | xgrammar | llguidance |
|---|---:|---:|---:|---:|---:|
| 1 | 32768 | 51–67 | **1.17** | 1.08 | 7.46 |
| 2 | 32768 | 49–67 | **1.08** | 1.08 | 8.79 |
| 3 | 32768 | 47–67 | **1.17** | 1.17 | 7.83 |
| 4 | 131072 | 47–67 | **1.75** | 1.42 | 20.54 |
| 5 | 131072 | 45–67 | **1.50** | 1.67 | 21.50 |

Compile / peak RSS (same runs): 32k — parsanol 47–51 ms / 46–53 MB,
xgrammar 8–20 ms / 237–240 MB, llguidance 34–58 ms / 40–42 MB;
128k — parsanol 200–233 ms / 139–146 MB, xgrammar 26–28 ms / 270–272 MB,
llguidance 138–144 ms / 93–96 MB.

## Interleaved A/B against the published 1.8.37.0 wheel

`floor_ab.py` on the same venv: one fresh subprocess per leg like the
official script, `mask_step(handle, prefix, context=ctx)` on the official
28-step trajectory. "cold" = a single 28-step pass per fresh process
(the official cell's shape); "warm" = the pass median over 20 passes.

| vocab | pass | published 1.8.37.0 | engine #1190 + binding branch | speed-up |
|---|---:|---|---|---:|
| 32768 | cold | 1458 / 1500 / 1541 / 1625 (min / med-of-mins **1458 / 1520**) | 1042 / 1084 / 1084 / 1125 (**1042 / 1084**) | 1.40× |
| 32768 | warm | 1084 / 1125 (**1084**) | 833 / 875 (**833**) | 1.30× |
| 131072 | cold | 1708 / 1709 / 1750 (**1708 / 1709**) | 1292 / 1375 / 1416 (**1292 / 1375**) | 1.32× |
| 131072 | warm | 1333 / 1333 (**1333**) | 1083 / 1084 (**1083**) | 1.23× |

(ns/token, wall `perf_counter_ns` pass medians; loads 45–85 across the runs.)

Steady-state warm passes are inside both boxes (0.83–0.88 µs at 32k,
1.08 µs at 128k). The official cell is a **cold single pass in a fresh
process**, where the same work costs ~25–40 % more (first-pass branch /
instruction-cache / predictor warm-up, and the harness's per-step
`sum(1 for b in out if b)` loop evicting the engine's working set between
measured steps).

## What the engine PR changed (wire byte-identical)

- Shared `SessionOracle::open_wire` / `parse_token_wire` (the C ABI's open
  path) and `pub mask_for_wire_into` / `mask_advance_into` for in-process
  bindings.
- `string_span_table` (`string_shape::detect` per `Named` body at open) and
  `re_class` (`CharacterPattern` / decoded Unicode class per `Re` atom at
  open): the step path indexes instead of locking the shared memo or
  hashing pattern strings per dispatch.
- Boxed the incremental edit frame/compaction out of `DenseCache`
  (~1 KB moved per step becomes ~200 B), `#[inline]` on
  `parse_mask_frontier` (its one hot caller inlines the machine — the same
  shape a fat-LTO build produced, without an LTO build-profile change),
  `#[inline(always)]` on `machine_finish`, `#[inline]` on
  `set_ascii_state_match_atoms` / `into_session_parts` /
  `reset_diagnostics`, and `Copy` `Frame`/`FrameKind` (frontier snapshot
  copies become memcpy).

Verification: `cargo test -p parsanol --lib --release` 853 passed /
0 failed / 1 ignored (all stateless-wire differential tests included);
`cargo test -p parsanol --test mask_ffi --release` 7 passed;
`cargo fmt --all -- --check` clean.

## What remains, and the honest floor bound

The per-step phase budget measured with the temporary probe (warm,
32k, excluding timer overhead): `parse_mask_frontier` ~500 ns (cold
pass ~840–970 ns), per-step `PortableParser` construction + teardown
~300 ns (`new_session_step_parser` + `into_session_parts` + the ~90-field
struct and its drop glue), trie walk ~100 ns, prefix retention ~70 ns,
filter/certificate ~70 ns, probe-box reset ~35 ns; the Python binding
call floor is ~125 ns (`_native.engine_version()`) plus ~50–100 ns for
the `MaskStep` borrow, `PyBytes` allocation and return.

- To reach **≤ 1.0 µs/token at 32k on the official cold cell**, the step
  needs another ~150–250 ns: the remaining candidates are a persistent
  session-owned `PortableParser` (remove the ~300 ns/step
  construct/destroy), a slimmer binding call path, or a smaller
  per-step wire/trie write. On a quiet host the 32k cold median is
  already ~1.04–1.08; the shared-host noise (load 45–85) adds ~5–15 %.
- To reach **≤ 1.3 µs/token at 128k on the cold cell**, ~100–200 ns is
  missing (best cold leg measured 1.29 µs; median 1.38; official script
  1.50–1.75 including the harness's cache evictions).
- No further work that merely moves cost into `mask_open` was applied:
  the cold-pass gap is micro-architectural warm-up, not lazy
  compilation (the session tables, regex/class tables and frontier are
  all built at open).

## Reproduce

```sh
# published baseline
venv/bin/python benchmarks/published/constrained_decode_bench.py --vocab-size 32768
# candidate (parsanol-python feat/1168-floor src, built against
# parsanol-rs feat/1168-floor via tmp/engine)
PYTHONPATH=/path/to/parsanol-python/src venv/bin/python benchmarks/published/constrained_decode_bench.py --vocab-size 32768
```
