# The mask engine handoff round: the per-step fixed-cost diet (rs#1079)

The 2026-12-21 receipt (`2026-12-21-constrain-mask-value-free.md`) left
the 32k mask at ~7.7 µs/token on the official bench (Rust core ~6.5 µs,
the rest the published Python binding's per-call handoff) against
llguidance's 7.38 / 20.58 and xgrammar's 1.17 / 1.54. Its §4 named the
next levers: **a frontier/continuation resume of the walker** or **a
derivative/automaton mask engine** — parser-architecture changes, not
per-atom optimizations.

This round is the engine half of rs#1079. The acceptance (32k
`mask_step` ≤ 2 µs/token with the wire byte-identical at every step) is
**not met**: the automaton (route A) was not built, and the frontier
resume (route B) is a parser-architecture change that the budget did not
cover. What landed instead is a **fixed-cost diet** — the exact,
semantics-preserving part of the 32k step that does not depend on the
spine re-derivation. Measured against the same host, same profile, same
harness: **32k 2.46 → 2.31 µs Rust core (-6%)**, 128k 2.83 → 2.60 µs
(-8%); the spine re-derivation itself (parse) is untouched.

## 1. The decomposition (instrumented, same instrumentation both sides)

A temporary env-gated instrumentation build (`PARG_CONSTRAIN_STATS`,
removed before landing; the per-step lap timestamps carry ~25 ns of
`Instant::now()` each, so the sums slightly overstate the un-instrumented
step) measured the 28-step JSON byte trajectory at 32k in one pass: the
median of per-step means over 5 passes × 28 steps (ns). Host: shared
macOS, 10 cores, load average 50–170 throughout.

| component | baseline (ns) | candidate (ns) | change |
|---|---|---|---|
| `setup` (LCP, seal/prune) | 124 | 128 | — |
| `ctor` (parser new + share + ascii policy) | 141 + 45 + 29 | 145 + 25 + 29 | — |
| `parse` (prefix parse, 48 dispatches/step) | 1,482 | 1,469 | — |
| `into` (cache hand-back + last_text) | 168 + 30 | 177 + 28 | — |
| `retain` (post-parse retention) | 323 | 324 | — |
| `walk` (trie walk, certificate path, 0 probes) | 257 | 91–105 | 2.4–2.8× |
| `wire` (zero-fill + encode) | 156 | 157 | — |
| **sum** | ~2,788 | ~2,553 | 1.09× |

The counters: 48 dispatches per step (was 48; the trace shows one
duplicate `(pos, atom)` pair — there is no intra-parse re-derivation to
recover), 0 probes, 12 cache hits + ~10–25 misses per step.

What the decomposition says the residual is: **`parse` is now 55% of
the step** — the spine re-derivation from the root over ~48 dispatches
at ~30 ns each (15–25 of them are EOF-dependent failures inserted and
then dropped by the retention every step). No fixed-cost lever can move
it: the per-step work is a fresh derivation of the boundary-spanning
spine, and the retained prefix entries only replay below the boundary.

## 2. The levers

1. **Root-child byte index** (`RootIndex`, `SessionOracle::root_index` /
   `root_seen`). The per-step walk filtered the root's ~100 children
   against the prefix parse's frontier set — one test per child per step
   to keep a handful. The quotient trie makes the filter decidable from
   a byte: `ascii_child[b]` is THE root child whose class edge admits
   byte `b` (class edges partition ASCII, so the map is a function); the
   ASCII frontier visits exactly the reachable children (with a
   per-child seen bit for multi-byte class edges), the string-interior
   `MustContain(q)` walks a precomputed per-byte child list, and only
   `All` keeps every child. Same decisions, different iteration; the
   mask is a bitwise OR so order is irrelevant. `walk` 257 → ~95 ns.
2. **Session tables handed in whole** (`SessionTables`,
   `new_session_step_parser`). The per-step parser used to construct
   then overwrite four tables: `StringShapeMemo::default()` built an
   `Arc` that `share_string_span_rules` immediately replaced (one
   malloc + free per step), and the probe tables were set by two
   setters. They now arrive as one value; the superseded constructor and
   setter are removed.
3. **Precomputed probe alias + dispatch policy** (`probe_alias`
   `Arc<Vec<u16>>`, `probe_policy` `Arc<Vec<u8>>`). A probe dispatch
   resolved an `Entity` chain with a loop and read five per-atom policy
   tables (dynamic/state/capture/terminal/no-cache) through five `Arc`
   derefs. Both are functions of the immutable grammar: the alias table
   is the loop's own result computed once, the policy byte is the OR of
   the same five sources the branches consult (built in
   `probe_alias_table` / `probe_policy_table`). A parser carrying the
   table takes exactly the branch a table-less parser would.

Nothing in the certified class changed: the prefix parse, probes,
retention and certificate are untouched; grammars outside
`leaf_certificate` (lookahead, state, capture, trivia, custom,
dynamic) keep the old path bit-for-bit.

## 3. Numbers

Host: shared macOS host, load average 50–170; same-process interleaved
legs. Two dylibs built from the same profile (`--release`, `lto =
false`, `codegen-units = 16`) — the same-profile A/B delta is the
comparison; absolute numbers on this host are NOT comparable to the
clean-host receipts.

**In-crate Rust core** (`perf_mask_step_medians`, the 28-step trajectory,
alternating baseline / candidate test binaries under the same load; the
table is the overall median of each run's 28-step samples, ns/token):

| vocab | baseline runs | candidate runs | medians | speedup |
|---|---|---|---|---|
| 32k | 2458, 2416, 2583, 2458, 2417, 2417 | 2292, 2334, 2208, 2375, 2167, 2250 | 2438 → 2271 | **1.07×** (-0.17 µs) |
| 128k | 2875, 2792 | 2625, 2583 | 2833 → 2604 | **1.09×** (-0.23 µs) |

**Same-process C-ABI A/B** (`ab1079.py`: two cdylibs in one process
through the mask C ABI with argtypes bound once, leg order alternating,
the wire asserted byte-identical at every step of every leg; wall
`perf_counter_ns`, CPU `thread_time_ns`; 5 legs):

| vocab | baseline (µs/token) | candidate (µs/token) | speedup |
|---|---|---|---|
| 32k wall | 6.08 (legs 6.38, 5.75, 5.62, 6.08, 6.17) | 5.67 (5.75, 5.67, 5.62, 5.96, 5.50) | **1.07×** |
| 32k CPU | 5.79 | 5.42 | 1.07× |
| 128k wall | 8.54 (8.58, 8.58, 8.54, 8.54, 7.75) | 8.25 (8.25, 8.17, 6.83, 22.5†, 21.88†) | 1.04× |
| 128k CPU | 8.29 | 7.92 | 1.05× |

† two candidate 128k legs were preempted by the host (22 µs) and are
included in the median-of-legs; the three clean legs are 8.25, 8.17,
6.83.

The C-ABI cell carries a ~3.2 µs Python/ctypes constant (the call
setup: 5 ctypes objects, `string_at`, the free). The in-crate and C-ABI
deltas agree: ~0.2 µs at 32k, ~0.25 µs at 128k.

**Official `constrained_decode_bench.py` parsanol cell** (installed
binding 1.5.28, `PARSANOL_CDYLIB` per side, three interleaved runs,
32k, 28 steps): baseline 8.17, 6.25, 6.12 (median 6.25); candidate 6.21,
6.04, 6.00 (median 6.04). The installed binding re-assigns
`argtypes`/`restype` per call (~1.25 µs of the cell, receipted in
rs#1040) and re-encodes the prefix; that constant is not this PR's.

## 4. Exactness gates

- Wire identity: zero byte differences across every A/B leg × 28 steps ×
  both vocab sizes (the A/B harness asserts it at every step), plus every
  in-crate differential pin and `mask_ffi`.
- New differential pin `the_root_indexed_walk_matches_the_stateless_wire`:
  the benchmark vocabulary shape (all 256 single-character tokens, so
  the root has multi-byte CLASS edges the index must dedupe, plus
  `zzNNNNNN` fillers and escape / `\uXXXX` / non-ASCII tokens) over
  branching prefixes, mid-document rewinds, and the benchmark's own
  byte trajectory sampled across the whole document (key strings, array
  values, nested objects, case-folded literals) — the session wire must
  equal the stateless oracle's at every prefix.
- `the_session_oracle_matches_the_stateless_wire`,
  `the_session_generation_walk_matches_fresh_oracles`, the quotient-trie
  pins, the completion-certificate pin, the partial-resume pin and the
  definitive-failure pin all stay green unchanged.

## 5. Status against rs#1079 and the receipted competitors

- **Acceptance (32k `mask_step` ≤ 2 µs/token): NOT met.** The Rust core
  is ~2.3 µs (was ~2.44); the 2026-12-21 receipt's ~6.5 µs Rust core was
  measured on a loaded host, so the same ~7% delta applied to its
  clean-host estimate puts 32k at ~6.0–6.2 µs and 128k at ~7.9 µs (from
  ~6.2–6.3 / ~8.1). Through the published binding the cell is ~6.0 µs on
  this host (binding constant ~3.2 µs).
- The remaining gap is the **spine re-derivation** (`parse`, 55% of the
  step: 48 dispatches, 15–25 EOF-dependent failures inserted then
  dropped per step) and the **per-step retention** (`retain`, 12%: the
  per-dropped-entry slot vacate + probe-chain repair). Neither is a
  per-atom optimization: they need the frontier/continuation resume
  (route B — an explicit-stack walker that persists the boundary
  frontier and derives only the delta) or the derivative/automaton
  engine (route A — a byte-level state machine for the certified
  class), exactly as the 2026-12-21 receipt named.
- Route A was not built: an exact automaton must reproduce PEG ordered
  choice (including backtracking across a partially consumed
  alternative), the `max_end > boundary` consuming bound and the probe
  observations (`frontier_ascii` / `complete_ascii` /
  `string_eof_quote`); that is a multi-week increment, not a 3-hour one.
  Route B needs an explicit-stack variant of the 6.5k-line walker.
- **Against the receipted competitors** (llguidance 7.38 µs at 32k /
  20.58 at 128k; xgrammar 1.17 / 1.54, clean host): the 2026-12-21
  clean-host estimate was 32k ~6.2–6.3 (at/below llguidance's 7.38) and
  128k ~8.1 (~2.5× faster than llguidance). This round's ~7% delta
  keeps 32k at/below llguidance (~6.0–6.2) and 128k ~2.6× faster
  (~7.9). xgrammar remains ~5× below.

## 6. Gates

- `limited-cargo test -p parsanol --lib`: **787 passed**, 0 failed, 1
  ignored (the new `perf_mask_step_medians`).
- `limited-cargo test -p parsanol --test mask_ffi`: **passed**.
- `cargo fmt --all -- --check`: green.
- `cargo check -p parsanol --no-default-features --features wasm`:
  green.
- `cargo clippy -p parsanol --all-targets -- -D warnings`: the two
  lints it reports (`vm.rs:2782`, and the success-insert gate in
  `parser/mod.rs`) are pre-existing on origin/main with rustc 1.94.0;
  no lint is introduced by this PR (verified by running the same
  command on origin/main in a clean worktree).
- No public API change (all additions are `pub(crate)`/private); no new
  dependencies; `docs/BENCHMARKS.md` constrained-decoding section
  updated; `benchmarks/budgets.json` carries no constrained-decoding
  rule (the mask lane is measured by `constrained_decode_bench.py`, not
  `benchmarks/receipts/run.py`) and is untouched.

## Status

Branch `perf/mask-frontier` (worktree `rs-1079-mask-engine`), based on
origin/main `b7852c8` (engine 1.8.24). Changed files:
`parsanol/src/constrain.rs`, `parsanol/src/portable/parser/mod.rs`,
`docs/BENCHMARKS.md`, this receipt.
