# The boundary-frontier resume for the 32k mask step (rs#1079)

The 2026-12-27 mask-engine receipt (`2026-12-27-mask-engine.md`) took
the fixed-cost slice out of the mask step and left the residual named:
the boundary-spanning spine re-derivation (`parse`, 55% of the step: 48
dispatches per step, the retained memo only replaying below the
boundary) and the per-step retention (`retain`, 12%, the per-dropped
entry slot vacate plus probe-chain repair). This round builds the
**explicit-stack boundary-frontier resume** (route B of the 2026-12-21
receipt) and lands the exact skip of the EOF-dependent failure inserts.

Measured against the same host, same profile, alternating legs, wire
byte-identical at every step: the **in-crate Rust core 32k 2.29 →
1.08 µs/token (2.12×)**, 128k 2.67 → 1.42 (1.88×); the same-process
C-ABI cell 32k 4.92 → 3.44 µs (1.43×) and 128k 7.60 → 4.23 (1.80×).
The Rust-core acceptance (32k ≤ 2 µs/token) is **met**; the official
`constrained_decode_bench.py` cell (installed binding 1.5.28, its
~3.2 µs per-call constant included) is 6.38 → 4.33 µs, so the
cell-level ≤ 2 µs is not reached on this host.

## 1. What is resumed, and why it is exact

The session's per-step prefix parse discards every structural memo
entry ending at the boundary: a success ending at the input end is not
cached (`skip_eof_dependent`, rs#972/#1040), and an EOF-touched failure
is inserted and dropped by the retention (`rs#988`). Every step
therefore re-derives the same chain of combinatorial atoms from the root
down to the input end — the spine — plus its already-completed siblings
(cache hits).

`PortableParser::parse_mask_frontier` (`portable/parser/mask_frontier.rs`)
is an explicit-stack evaluator for the certified combinator class
(`leaf_certificate`: `Str`/`Re`/`Sequence`/`Alternative`/`Repetition`/
`Named`/`Entity`/`Cut`/`Ignore`/`Constant`, value-free, strict). It
calls the **same leaf evaluators** as the recursive walker (`parse_str`,
`parse_re`, `parse_repetition_bulk`, `parse_named_string_span`) and
reproduces the walker's memo protocol (`get_ca`, the success-insert
skip, the definitive-failure mark, the consume_all re-check, the
`mark_eof_all` consume_all tail) — so the probe observations and the
retained memo are the walker's exactly.

The persisted state (`MaskFrontier`) is the frame stack plus the pending
leaf call **at the moment of the parse's first EOF observation**
(`ProbeState::eof_events` 0 → 1). Everything decided before that point
reads only bytes strictly below the boundary — an atom's outcome
depends on the input ending there only if its derivation records an EOF
observation, and all such observations happen in the leaf evaluations —
so the state is invariant under an appended token. A step whose prefix
extends the previous one (`lcp == last_text.len()`) resumes from the
saved stack and pending leaf and derives only the delta past the old
boundary; a diverging prefix (a rewind, a branch switch — or a frontier
captured under another prefix: `MaskFrontier::at_len`) discards it and
starts cold from the root, as does `SessionOracle::extends` (which
re-seeds `last_text` outside the step).

The gate (`SessionOracle::machine_eligible`) requires the
`leaf_certificate` class, a probe policy byte with no
`no_cache`/dynamic/state-write/capture-write atom (so every atom takes
the memo lane or the direct-terminal lane the machine implements), and
every alias chain resolving off the `Entity` wrapper (the machine
dispatches the resolved atom, as the probe path does). Grammars outside
the gate keep the recursive walker path bit-for-bit (lookahead, state,
capture, trivia, custom, dynamic).

Two further exact cuts, inside the machine's memo protocol:

1. **EOF-dependent failure insert skip.** With
   `retain_definitive_failures` on, the prefix retention drops every
   failure whose derivation observed EOF (an extension can turn it into
   a match). The machine does not insert them: the retention's per-drop
   slot vacate and probe-chain repair run on an empty dropped set.
2. Nothing else in the memo semantics moved: successes still insert
   only when EOF-neutral and ending below the input end, and definitive
   failures are still marked `RETAINED_PERSISTENT_BIT` and kept.

## 2. The decomposition (instrumented, same instrumentation both sides)

A temporary env-gated instrumentation build (`PARG_CONSTRAIN_STATS` /
`PARG_CONSTRAIN_TRACE`, plus a `PARG_MASK_MACHINE=0` toggle that ran the
walker in the same binary; all removed before landing): the 28-step JSON
byte trajectory at 32k, 3 passes, per-step medians (ns).

| phase | walker (same binary) | frontier resume + skip | change |
|---|---|---|---|
| `lcp` (setup) | 41 | 41 | — |
| `ctor` | 167 | 125 | — |
| `parse` (spine re-derivation) | 1,604 | 709 | 2.26× |
| `into` (cache hand-back + `last_text`) | 167 | 166 | — |
| `retain` | 333 | 41 | 8.1× |
| `walk` (trie walk, certificate path) | 125 | 125 | — |
| **sum** | **2,437** | **1,207** | 2.02× |

The machine trace (`PARG_CONSTRAIN_TRACE=1`, per-step call lists):
**48 → ~29 dispatches per step** (median ~29; 9 on the in-string /
in-number steps, 40–65 on the alternative-rich steps), the 7–13
memo-hit calls per step being the outer alternative retries. The
remaining `parse` is the boundary exploration itself — the terminals at
the input end whose observations are the mask — plus those outer
retries.

## 3. Numbers

Host: shared macOS, load average ~100–150; two dylibs built from the
same profile (`--release`, `lto = false`, `codegen-units = 16`, the
#1091 profile). Baseline = origin/main `27f3d13` (engine 1.8.25),
candidate = this branch.

**In-crate Rust core** (`perf_mask_step_medians`, alternating baseline
/ candidate test binaries, the 28-step trajectory, 7 passes at 32k / 5
at 128k per invocation; each invocation's overall median, ns/token):

| vocab | baseline runs | candidate runs | medians | speedup |
|---|---|---|---|---|
| 32k | 2292, 2333, 2291, 2291 | 1083, 1083, 1083, 1125 | 2291 → **1083** | **2.12×** |
| 128k | 2666, 2875, 2583 | 1417, 1417, 1417 | 2666 → **1417** | **1.88×** |

**Same-process C-ABI A/B** (`ab1079b.py`: two cdylibs in one process,
argtypes bound once, leg order alternating, the wire asserted
byte-identical at every step of every leg; 5 legs; wall
`perf_counter_ns`, CPU `thread_time_ns`):

| cell | baseline (µs/token) | candidate (µs/token) | speedup |
|---|---|---|---|
| 32k `mask_step_into` wall | 4.92 (4.98, 4.89, 4.94, 4.88, 4.92) | **3.44** (3.44, 3.83, 3.33, 3.77, 3.10) | 1.43× |
| 32k `mask_step_into` CPU | 4.60 | 3.17 | 1.45× |
| 128k `mask_step_into` wall | 7.60 (7.85, 7.60, 6.33, 6.12, 22.73†) | **4.23** (5.90, 5.17, 4.21, 4.23, 4.06) | 1.80× |
| 128k `mask_step_into` CPU | 7.33 | 3.92 | 1.87× |
| 32k `mask_step` wall (allocating ABI) | 5.64 (16.25†, 5.29, 5.69, 5.40, 5.64) | **4.17** (11.98†, 4.15, 4.89, 4.10, 4.17) | 1.36× |
| 32k `mask_step` CPU | 5.33 | 3.88 | 1.38× |

† one leg per side was preempted by the host (16–23 µs) and is
included in the leg list; the medians are unaffected. The `step_into`
cell carries a ~2.3 µs Python/ctypes constant (the `parsanol_ctx`
round trip); the deltas agree with the in-crate numbers (1.08 vs 2.29
µs of engine core).

**Official `constrained_decode_bench.py` parsanol cell** (installed
binding 1.5.28, `PARSANOL_CDYLIB` per side, three interleaved runs,
28 steps):

| vocab | baseline runs | candidate runs | medians |
|---|---|---|---|
| 32k | 8.12, 6.38, 5.92 | 4.88, 4.17, 4.33 | 6.38 → **4.33** |
| 128k | 9.58, 11.71, 9.75 | 6.38, 7.12, 6.67 | 9.75 → **6.67** |

The installed 1.5.28 binding re-assigns `argtypes`/`restype` per call
and re-encodes the prefix (~3.2 µs of the cell, receipted in rs#1040);
the published 1.8.23+ binding takes the `mask_step_into` ABI, whose
same-process cell is the 3.44 µs row above.

## 4. Exactness gates

- Wire identity: zero byte differences across every A/B leg × 28 steps
  × both vocab sizes (the A/B harness asserts it at every step), in
  both the `mask_step_into` and `mask_step` cells, and in the official
  bench runs.
- New differential pin `the_frontier_resume_matches_stateless_across_rewinds_and_branches`:
  the 40-step JSON trajectory compared to the stateless oracle at every
  step (a resumed step must equal it), a cold `SessionOracle` per step
  compared to the same prefix (a resumed step equals a cold root-start
  parse), then mid-document rewinds and branch switches (divergent
  prefixes drop the frontier; the frontier re-arms; a repeated prefix —
  a resumed replay — agrees).
- New differential pin `the_frontier_resume_matches_the_recursive_walker`:
  one session on the frontier path and one session with the resume gate
  disabled (the recursive walker) must emit the same wire at every
  step of the 40-step trajectory, with the escape / `\uXXXX` /
  non-ASCII vocabulary, and across rewinds and branch switches.
- `the_root_indexed_walk_matches_the_stateless_wire` now also asserts
  the session takes the frontier path and resumes on the trajectory.
- Every existing differential pin (session vs stateless, generation
  walk, quotient trie, fixed-regex frontier, completion certificate,
  partial resume, definitive-failure retention, ordered choice,
  lookahead control) unchanged and green; `mask_ffi` green.

## 5. Gates

- `cargo test --release -p parsanol --lib`: **795 passed**, 0 failed,
  1 ignored (the opt-in perf harness).
- `cargo test --release -p parsanol --test mask_ffi`: **6 passed**.
- `limited-cargo test -p parsanol --lib`: **795 passed**, 0 failed, 1
  ignored (the memory-limited debug run).
- `cargo fmt --all -- --check`: green.
- `cargo clippy -p parsanol --all-targets -- -D warnings`: green, and
  green with `--no-default-features`, `--features logging` and
  `--features wasm` (rustc 1.98 locally; CI's 1.101 lints are the
  authority).
- `cargo check -p parsanol --no-default-features --features wasm`:
  green. `cargo doc --no-deps`: green.
- No public API change (all additions are `pub(crate)`/private:
  `MaskFrontier`, `parse_mask_frontier`, three private `SessionOracle`
  fields); no new dependencies.

## 6. Status against rs#1079

- **Rust core: 32k 1.08 µs/token (≤ 2 µs met).** The receipted
  clean-host competitor rows are llguidance 7.38 / 20.58 µs and
  xgrammar 1.17 / 1.54 µs; the 32k engine core (1.08 µs, this host) is
  now at xgrammar's receipted 32k row (a same-host comparison only —
  this host ran load 100–150; the competitor rows are from the clean
  host). The published-binding cell (4.33 µs with the installed 1.5.28
  constant, or 3.44 µs on the `mask_step_into` ABI) is ~2× below
  llguidance's 7.38 at 32k and ~5× below at 128k (same-host deltas).
- **The official cell's ≤ 2 µs is not reached.** The remaining pieces on
  this host: the ~3.2 µs installed-binding per-call constant (lives in
  parsanol-python, py#163/#165 shipped the typed-ctypes cache and
  `mask_step_into` path in 1.8.23), then the engine's own residual:
  ~29 dispatches/step of boundary exploration + the 7–13 outer
  alternative retries per step (a verified-definitive alternative-tail
  skip is the next exact lever), the per-step parser construction +
  teardown (~290 ns: the `PortableParser` Arc traffic), the trie walk
  (~125 ns) and the wire copy (~100–150 ns).

## Status

Branch `perf/mask-frontier-resume` (worktree `rs-1079-frontier`), rebased
onto origin/main `02ad2e6` (the 1.8.25 engine-compat train; its only
change over `27f3d13` is `ENGINE-COMPAT.json`, so the A/B baseline
binary at `27f3d13` is the same engine code). Changed files:
`parsanol/src/constrain.rs`, `parsanol/src/portable/parser/mod.rs`,
`parsanol/src/portable/parser/mask_frontier.rs` (new),
`docs/BENCHMARKS.md`, this receipt.
