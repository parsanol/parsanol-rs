# The constrained-decoding mask engine core on 1.8.41 (2026-12-31, rs#1213)

The engine-core figures in `docs/BENCHMARKS.md` — **0.83 / 1.02 µs/token**
— were measured on the 1.8.32 line
([the 2026-12-29 class-leaf receipt](2026-12-29-mask-class-leaf.md)),
before the rs#1190 (1.8.39: shared wire-open path, precomputed session
tables, inlined frontier helpers) and rs#1195 (1.8.40: session-owned
persistent `PortableParser`, cheap machine-path step reset, precomputed
`Re`-class ASCII bitmap) mask rounds. This receipt re-measures the same
in-crate Rust core on the **1.8.41** engine (origin/main `f50ecf9`,
`Cargo.toml` 1.8.41): the engine core is now **0.583 µs/token at 32k**
and **0.708 µs/token at 128k**.

## Method (unchanged from the 2026-12-27/2026-12-29 rounds)

`parsanol/src/constrain.rs`'s opt-in `perf_mask_step_medians` probe: the
28-step `BENCH_DOC` JSON trajectory over `benchmarks/published/json-artifact.json`
(entry `main`), `SessionOracle` open + one warm pass, then `PARG1079_PASSES`
passes of per-step `mask_for_wire(&prefix)` wall times with `Instant`
(41.7 ns quantization on this host); every step's mask is asserted to
allow something; the reported number is the overall median of all
`passes × 28` samples in the invocation. Each invocation is a fresh
process.

Build — the #1091 profile used by the 2026-12-27/2026-12-29 mask rounds
(`lto = false`, `codegen-units = 16`; the workspace default is
`lto = true`, `codegen-units = 1`), rustc 1.98.0:

```sh
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo test -p parsanol --lib --release --no-run
# -> target/release/deps/parsanol-7342f63eec04734f
PARG1079_VOCAB=32768 PARG1079_STEPS=28 PARG1079_PASSES=200 \
  target/release/deps/parsanol-7342f63eec04734f perf_mask_step_medians \
  --ignored --nocapture
# 7 invocations at 32768 (PASSES 200), 10 invocations at 131072 (PASSES 60)
```

## Host (this session)

| field | value |
|---|---|
| date | 2026-12-31T16:58 local |
| engine commit (worktree HEAD) | `f50ecf98a041237662ad90ffee360070c1cacac7` (origin/main, 1.8.41) |
| engine | parsanol 1.8.41 (`parsanol/Cargo.toml`) |
| host | shared macOS 14.1.1 (23.1.0), Apple M1 Max, 10 logical cores, 64 GB |
| rustc / cargo | rustc 1.98.0 (88d9e12ae 2026-08-18) / cargo 1.98.0 (797e8a9bc 2026-08-05) (Homebrew) |
| load average during the runs (1-min) | 149.2–150.1 (`vm.loadavg` 149.19 / 151.72 / 169.92 at start; 150.13 / 151.87 / 169.86 at the 128k block; `uptime` 16:58: 147.22 / 151.41 / 170.56) — the host runs other build/agent jobs; recorded, not controlled |

## Results (in-crate Rust core, ns/token per invocation)

| vocab | runs (overall median per invocation, ns) | median | min–max | 2026-12-29 (1.8.32) | change |
|---|---|---:|---|---:|---:|
| 32k (PASSES 200) | 583, 708, 583, 583, 584, 583, 583 | **583 ns (0.583 µs)** | 583–708 | 833 ns (0.83 µs) | **1.43×** |
| 128k (PASSES 60) | 750, 750, 709, 708, 708, 708, 709, 708, 708, 708 | **708 ns (0.708 µs)** | 708–750 | 1021 ns (1.02 µs) | **1.44×** |

The 2026-12-29 comparison values are the class-leaf receipt's candidate
medians (32k 1083 → 833 ns, 1.30×; 128k 1208 → 1021 ns, 1.18×, both
against the 1.8.32 baseline on the same host class and the same
profile). The discrete readings are the 41.7 ns `Instant` tick
(583 ≈ 14 ticks, 708 ≈ 17, 750 ≈ 18); one run per vocab sits one tick or
two above the rest.

The ~250 ns / ~310 ns core reduction over the 2026-12-29 number is the
rs#1190/rs#1195 engine rounds: the per-step `PortableParser`
construct/teardown (~240–300 ns steady in the class-leaf decomposition)
was removed by the persistent session parser, the `Re`-class ASCII
bitmap and the inlined frontier helpers took the rest. It agrees with
the persistent-parser receipt's warm Python-binding A/B
([2026-12-31-mask-step-persistent-parser.md](2026-12-31-mask-step-persistent-parser.md):
candidate warm pass medians 0.750–0.833 µs at 32k and 0.916–0.959 at
128k against published 1.8.39.0 0.917–0.959 / 1.041–1.125), where the
Python cell adds the binding call (~0.15–0.25 µs) on top of this core.

## Relation to the official cell and the same-host table

- The published 1.8.40.0 wheel's official `constrained_decode_bench.py`
  cells read 0.92 µs (32k) / 1.35 µs (128k) median in the 2026-12-31
  receipt; the engine core here (0.583 / 0.708 µs) is the floor under
  that cell, the rest being the binding call, the wire fill and the
  harness.
- The fresh 2026-12-31 same-host constrained table (1.8.41.0 wheel vs
  xgrammar 0.2.9 and llguidance 1.9.1) is in
  [2026-12-31-same-host-headtohead-1.8.41.md](2026-12-31-same-host-headtohead-1.8.41.md).

## Scope and limits

- Single-arm repeat measurement of the current engine; no baseline
  binary was rebuilt for this receipt — the 2026-12-29 values are the
  class-leaf receipt's alternating A/B candidate medians.
- The probe measures the in-crate Rust core (`mask_for_wire`); the
  same-process C-ABI and Python-binding cells are in the earlier
  receipts and the same-host table.
- Shared host, load ~150 from other build/agent jobs; the readings
  still cluster within 2–3 `Instant` ticks per vocab.

Receipt path: `benchmarks/published/results/2026-12-31-mask-engine-core-1.8.41.md`.
