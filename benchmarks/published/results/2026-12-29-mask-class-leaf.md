# The mask step's merged class-leaf round (rs#1079)

The 2026-12-27 residual-diet receipt
(`2026-12-27-mask-residual-diet.md`) left the in-crate Rust core at
**1.00 µs/token** (32k) / **1.17** (128k) after the verified-definitive
tail skip, the in-place wire and the moved session tables, and named the
next exact levers: a **merged character-class-alternative leaf**
(~0.11–0.15 µs) and a **per-step parser reuse** (~0.2 µs, unsafe or a
`PortableParser` refactor). This round instruments that step on the
receipt host, **bounds every remaining named lever against the
acceptance before building**, and lands the two whose floor is material
and whose exactness is provable and pinned: the **merged class-leaf
Alternative** and the **class-leaf repetition bulk scan**.

Measured same-host alternating A/B, wire byte-identical at every step:
the **in-crate Rust core 1.08 → 0.83 µs/token (32k, 1.30×)** and
**1.21 → 1.02 (128k, 1.18×)**; the same-process C-ABI
`mask_step_into` cell 3.50 → 3.17 µs (32k, CPU 3.19 → 2.85) and
4.31 → 3.46 (128k, CPU 4.04 → 3.12). Dispatches/step **23.11 → 16.18**
(direct 10.29 → 3.71). The engine core acceptance (32k ≤ 2 / 128k ≤ 3
µs/token) is met with margin; the **official ≤ 2 µs cell is not
reachable engine-side on this host**: the Python/ctypes per-call
constant alone is ~2.3 µs (same-process `mask_step_into`) / ~3.2 µs
(installed binding), so the cell target needs the compiled Python
binding — an owner requirements decision (§6).

## 1. The decomposition (measured first)

Temporary env-gated counters and phase timers (removed before landing;
the same build for every row). Host: shared macOS, 10 cores, Apple M1
Max; load average 43–52 across the runs. `Instant` quantizes to
41.7 ns on this host; the ten phase guards' `add_phase` drop adds
~25 ns per guard, inflating the instrumented `mask_for_wire` median to
1541 ns against the uninstrumented baseline's 1000–1041 ns — read the
shares and the exact counts, not the absolute instrumented total.

### 1.1 Steady-step phase medians (ns; the 27 steady steps of one 28-step pass)

| phase | median | mean | notes |
|---|---:|---:|---|
| setup (LCP, seal/prune, arena) | 0 | 15 | the cold divergent-prefix step pays a 12.6 µs prune once (step 0) |
| probe box | 41 | 22 | reusable `Box<ProbeState>` |
| parser ctor + config | 125 | 134 | 2.5 KB `PortableParser` build |
| prefix parse (frontier machine) | 625 | 651 | 23.11 dispatches/step |
| into + `last_text` | 167 | 158 | tables moved back; prefix copied |
| retain | 42 | 43 | |
| marks | 41 | 23 | base rollback mark + arena checkpoint |
| filter | 41 | 25 | root filter + completion certificate |
| trie walk | 42 | 74 | 7.86 nodes/step, 0 probe parses |
| wire alloc + zero | 83 | 70 | 4 KiB at 32k |
| `mask_for_wire` total (instrumented) | 1541 | 1556 | uninstrumented baseline 1000–1041 |

### 1.2 Dispatches per step (exact counts, 56 measured steps, 32k)

| dispatch class | per step |
|---|---:|
| total | 23.11 |
| direct terminal | 10.29 |
| memo lane (hits 1.86 / misses 10.96) | 12.82 |
| leaf evaluations (non-direct) | 2.07 |
| trie walk nodes (completion-certificate resolved) | 7.86 |
| probe parses | 0.00 |
| frontier snapshots | 0.64 |

The `ws` cluster is **8.05 dispatches/step (35%)**: atom 6 (`Repetition`
over the class `Alternative`) 1.79, atom 5 (the `Alternative`) 0.96,
atoms 1–4 (the four one-byte class `Re` branches) 1.43 + 1.29 × 3 =
5.30. The four branch patterns are all single-byte ASCII classes on the
`probe_fixed::start_set` path; the analysis verifies every probe path
agrees over all 256 bytes before merging (see §2.1).

### 1.3 The floor of each lever (computed before building)

| lever | measured evidence | floor | built? |
|---|---|---|---|
| **(a) merged char-class-alternative leaf** | 5.30 direct branch dispatches + 0.96 `Alternative` frame evals per step; parse 625 ns ÷ 23.11 dispatches = 27 ns/dispatch; branch direct-terminal leaf ≈ 25–35 ns incl. frame unwind | **~130–190 ns/step** | **yes** |
| **(b) class-leaf repetition bulk scan** | after (a): atom 6 (`Rep ws*`) 1.79 + body `Alternative` 0.96 dispatches/step + per-iteration Rep frame push/pop | **~60–110 ns/step** | **yes** |
| (c) per-step parser reuse | ctor 125 + into/`last_text` 167 = 292 ns steady (real ≈ 240 after timer self-cost); `PortableParser<'a>` borrows the step's `input: &'a str` and the session's `&'a mut AstArena`, so holding it across steps is a self-referential borrow — unsafe or a parser lifetime refactor; the reachable slices (tables moved, probe box) landed in #1107 | ~240 ns, **blocked** | no |
| (d) wire alloc + zero | 83 ns median (4 KiB zero + alloc at 32k); the full-width zero is the wire contract; dirty-span bookkeeping (record every trie mark's span) can at most halve it | ~40 ns | no |
| (e) trie walk | 42 ns median; 7.86 nodes/step all resolved by the certificate (0 probes); each node is a bitmap OR | <30 ns | no |
| (f) setup / retain / marks / filter / probe box | 0–42 ns each steady (41.7 ns quantization); only the cold rewound-prefix prune costs (12.6 µs, once per rewind — not a per-step lever) | — | no |

With (a) + (b) the floor on this host is **~0.70–0.82 µs at 32k**; the
measured result is **0.83 µs** (§3).

## 2. What landed

### 2.1 The class-leaf table (`constrain.rs`, `portable/parser/mod.rs`)

`class_leaf_table` analyzes each `Re` atom once per session into a
`ClassLeaf` ASCII bitmap iff **every probe path agrees its semantics is
exactly a one-byte ASCII membership test**:

- `CharRanges::from_pattern` decodes the pattern as one Unicode class
  (or a singleton literal) with no non-ASCII members (`ascii_only()`);
- the session's fixed-regex analysis, when present, has length 1 with
  `start_set() == (bitmap, false)`;
- a `CharacterPattern` fast path, when present, matches exactly the
  bitmap across all 256 bytes (so no non-ASCII byte can match through
  it).

An `Alternative` whose branches all resolve (through the probe alias
table) to such `Re`s gets the **union** of their bitmaps. The table
rides in `SessionTables.probe_class_leaf` and moves through the
per-step parser with the other session tables; a new
`PROBE_MERGED_CLASS` policy bit marks the merged `Alternative` atoms in
`probe_policy` so the machine's dispatch test is one byte compare.
The recursive walker is unchanged and remains the semantic reference
for every differential pin.

### 2.2 The merged class-leaf `Alternative` in the machine
(`portable/parser/mask_frontier.rs`)

An `Alternative` with a class-leaf entry (policy bit set, memo lane
miss) evaluates as one bitmap test instead of the branch dispatch
sequence:

- below the input end: a matching byte yields `Ok(pos + 1)` (or the
  consume_all check exactly as the direct-terminal lane rejects it);
  any other byte is `Err(Fail)`;
- at the input end: `mark_eof_set(bitmap, false)` +
  `mark_complete_ascii(bitmap)` — the union of the branches' marks
  (every branch records the same pair, §2.1);
- the snapshot is taken at the first EOF observation with the pending
  call being this merged atom (re-executed as the union test on the
  next extension);
- the atom's own memo entry is written by the same `machine_finish`
  (a success when EOF-neutral and not at the end, a retained failure
  otherwise) — the memo state is the frame path's own.

Why exact: each eligible branch matches exactly the bitmap bytes below
the input end leaving the probe state untouched otherwise, and at the
input end increments `eof_events` and records the same
`(mark_eof_set, mark_complete_ascii)` pair; the ordered choice over
one-byte branches is the union; `eof_events` only enters equality tests
(`eof_now == eof_entry`), which are invariant under the count change.

### 2.3 The class-leaf repetition bulk scan

A `Repetition` whose body resolves (through the probe alias table) to
a class leaf — the `ws*` `Repetition` over the class `Alternative`,
the `\uXXXX` hex repetition, the number digit/sign repetitions — runs
as **one bulk scan** (`machine_class_repetition_bulk`) instead of the
general loop: a maximal run over the bitmap, clipped to `max`; the
probe observations match the general loop's (the body leaf is evaluated
once at the input end unless the loop stopped at `max`: the union
`mark_eof_set(bitmap, false)` + `mark_complete_ascii(bitmap)`), the
outcome mirrors `rep_finish` (min, consume_all) and the failure path
updates `max_end_pos` for the successful iterations exactly as the loop
did. The raw-body `Re` case the pre-existing `CharacterPattern` bulk
branch handles is excluded, so that branch keeps its own pinned
observations. Diagnostics `frontier.class_leaves` and
`frontier.class_rep_bulks` count the two paths (asserted by the new
pin).

## 3. Numbers

Host: shared macOS 14.1.1, Apple M1 Max (10 cores), rustc 1.98.0;
load average 43–52 across the A/B. Baseline = origin/main `f833626`
(v1.8.32), candidate = this branch; both `--release`, `lto = false`,
`codegen-units = 16`, alternating legs, carrier wires asserted
byte-identical at every step of every leg.

**In-crate Rust core** (`perf_mask_step_medians`, alternating baseline /
candidate binaries, 7 invocations per side at 32k, 10 at 128k;
`PARG1079_PASSES` 200 / 60; ns/token):

| vocab | baseline runs | candidate runs | medians | speedup |
|---|---|---|---|---|
| 32k | 1083, 1083, 1000, 1000, 1083, 1167, 1042 | 833, 917, 833, 792, 875, 833, 958 | 1083 → **833** | **1.30×** |
| 128k | 1208, 1167, 1291, 1167, 1208, 1167, 1208, 1209, 1291, 1334 | 1125, 1250, 1042, 959, 1000, 1000, 1250, 1042, 1000, 958 | 1208 → **1021** | **1.18×** |

**Same-process C-ABI A/B** (`ab1079b.py`, wire asserted byte-identical
every step):

| cell | baseline (µs/token) | candidate (µs/token) | speedup |
|---|---|---|---|
| 32k `mask_step_into` wall, 15 legs | 3.50 | **3.17** | 1.10× |
| 32k `mask_step_into` CPU, 15 legs | 3.19 | **2.85** | 1.12× |
| 32k `mask_step_into` all-step median, 15 legs | 3.71 | **3.42** | 1.08× |
| 128k `mask_step_into` wall, 15 legs | 4.31 | **3.46** | 1.25× |
| 128k `mask_step_into` CPU, 15 legs | 4.04 | **3.12** | 1.29× |
| 128k `mask_step_into` all-step median, 15 legs | 4.33 | **3.88** | 1.12× |
| 32k `mask_step` (allocating ABI) wall, 9 legs | 4.33 | **3.71** | 1.17× |
| 32k `mask_step` CPU, 9 legs | 4.00 | **3.46** | 1.16× |

The 32k `step_into` cell carries ~2.3 µs of ctypes per call, so the
~250–340 ns engine delta reads as ~0.2–0.3 µs in the cell; the 128k
cell's 15 legs (one candidate leg preempted at 12.44 µs) agree with the
core's 1.18×.

**Official `constrained_decode_bench.py` parsanol cell** (venv-sys
python, parsanol 1.8.26.0 binding, `PARSANOL_CDYLIB` per side, two
interleaved 3-run sessions = 6 runs per side per vocab):

| vocab | baseline runs | candidate runs | medians |
|---|---|---|---|
| 32k | 8.62, 5.71, 6.08, 4.96, 19.25, 4.46 | 4.46, 6.54, 4.17, 4.75, 4.42, 4.62 | 5.90 → **4.54** |
| 128k | 5.75, 9.33, 12.50, 9.42, 6.29, 5.83 | 5.71, 5.50, 7.04, 5.54, 5.38, 5.71 | 7.81 → **5.63** |

The host preemption spike is visible in one baseline leg per vocab
(19.25 / 12.50); the cell carries the installed binding's per-call
constant (~2.3 µs on the `mask_step_into` ABI), so the in-crate and
same-process C-ABI rows are the resolving measurements.

## 4. Exactness gates

- Wire identity: zero byte differences across every A/B leg × 28 steps
  × both vocab sizes in the C-ABI `mask_step_into` and `mask_step`
  cells, and in every official-bench run.
- New differential pin **`the_merged_class_leaf_matches_the_stateless_wire`**:
  the json grammar's `ws` class `Alternative` (§2.2) and the
  class-leaf `Repetition` bulk scans (§2.3) over the 40-step JSON
  trajectory plus exponent / escape prefixes (`1e`, `1e+`, `1.5E-2`,
  `\u00`, …), rewinds, branch switches and replays: the wire must equal
  both the stateless oracle's and the recursive walker's at every step,
  the trajectory actually takes the bulk-scan path
  (`frontier.class_rep_bulks` grows) and the exponent prefixes take the
  merged leaf (`frontier.class_leaves` grows), and every replay agrees.
- Every existing differential pin unchanged and green (session vs
  stateless, generation walk, quotient trie, fixed-regex frontier,
  completion certificate, partial resume, definitive-failure retention,
  ordered choice, lookahead control, frontier resume across rewinds and
  the recursive walker, the alternative tail skip); `mask_ffi` green.

## 5. Gates

- `cargo test -p parsanol --lib` under `(ulimit -v 6291456; ...)`:
  **819 passed**, 0 failed, 1 ignored (the opt-in perf harness) —
  81.4 s.
- `cargo test -p parsanol --test mask_ffi` under the same limit:
  **6 passed**.
- `cargo fmt --all -- --check` and the receipts runner crate's
  `cargo fmt --check`: green.
- `cargo clippy -p parsanol --all-targets -- -D warnings`: green; and
  green with `--no-default-features`, `--no-default-features --features
  logging`, and `--no-default-features --features wasm`.
- `cargo check -p parsanol --no-default-features --features wasm`:
  green.
- The new receipts-runner mask lane (`parsanol-receipts mask
  benchmarks/published/json-artifact.json main 32768 28 5`) runs and reports
  `cpu_ns_per_token_min` 928–1000 on this host (compile 11–15 ms,
  wall median 792–833 ns/token); `benchmarks/budgets.json` gains the
  rule `constrained.mask_32k.cpu_us_per_token` ≤ 5.0 µs (measured
  0.93–1.00 µs, ~5× ceiling) and the `run.py` budget evaluator passes
  on it.
- No public API change (all additions are `pub(crate)`/private:
  `ClassLeaf`, `SessionTables.probe_class_leaf`, `PROBE_MERGED_CLASS`,
  `MaskFrontier::class_leaves` / `class_rep_bulks`); no new
  dependencies.

## 6. Status against rs#1079

- **Engine core: 0.83 µs/token at 32k, 1.02 at 128k** — both well
  inside the ≤ 2 / ≤ 3 µs/token engine-core acceptance; the floor
  accounting (§1.3) gives ~0.70–0.82 µs at 32k, so the remaining gap to
  the floor is the per-step parser lifecycle (~240 ns, blocked on a
  `PortableParser` lifetime redesign) plus the wire zero and trie walk
  (~125 ns combined).
- **The official cell's ≤ 2 µs is not reachable engine-side on this
  host.** The same-process C-ABI `mask_step_into` cell is 3.17 µs at
  32k; ~2.3 µs of it is the ctypes round trip, and the official
  installed binding adds ~3.2 µs per call. With the engine core at
  0.83 µs, reaching a ≤ 2 µs cell needs the compiled Python binding
  (PyO3/C extension) — a **requirements decision for the owner, not
  taken here**.
- The measured engine-core floor after this round: the landed levers
  take the step to 0.83 µs at 32k / 1.02 at 128k; the remaining
  decomposed pieces are §1.3(c) (~240 ns, blocked) and the 40–85 ns
  wire/walk/setup phases.

## Status

Branch `perf/mask-32k-cell-levers` (worktree `rs-1079-cell-levers`),
based on origin/main `f833626` (v1.8.32). Changed files:
`parsanol/src/constrain.rs`,
`parsanol/src/portable/parser/mask_frontier.rs`,
`parsanol/src/portable/parser/mod.rs`, `docs/BENCHMARKS.md`,
`benchmarks/budgets.json`, the receipts runner's constrained-mask lane
(`benchmarks/receipts/run.py`, `runner/src/lib.rs`,
`runner/src/bin/receipts.rs`, `README.md`), this receipt.
