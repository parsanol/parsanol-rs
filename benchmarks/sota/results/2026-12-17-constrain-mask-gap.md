# The completion-certificate mask — closing the llguidance gap (rs#982)

The 2026-12-16 receipt (`2026-12-16-constrain-partial-resume.md`) left the
32k mask at 24.25 µs/token and 128k at 26.94 µs/token against llguidance
7.38 / 20.58 µs (xgrammar 1.17 / 1.54). Its §2 named the residual: the
per-probe parser construction (~1 µs each) and the boundary-spanning spine
derivation each probe re-ran. This round profiles that residual and removes
the probe parse from the benchmark trajectory entirely with a prefix-parse
completion certificate. The mask wire is unchanged (byte-identical to the
stateless oracle).

## 1. The decomposition after #972 (instrumented)

A temporary env-gated instrumentation build (`PARG_CONSTRAIN_STATS`, removed
before landing) measured the 28-step JSON trajectory at 32k: 220 probes
(7.9/step; 16 probes at each value-start step, 11 at some punctuation
steps, 1 inside strings), all leaf probes at depth 1. Per probe:
construction 0.75 µs, parse 3–6 µs, rollback 0.1 µs. Value-start steps
spent ~90% of the step in the 16 probe parses; each probe re-derived ~17
cache-miss atoms (a LIVE probe whose `early_live` stops at the boundary) or
~50 (a Continue probe that parses to failure), on top of a ~30-60 miss
prefix parse. The prefix cache also stayed empty through the first nine
steps: with an empty cache, `with_cache_impl` enables failed-branch arena
rollbacks, whose generation bump invalidated every pool-backed success
`retain_output_adopt` had just kept (only at step 10 did one InputRef
survivor flip `cache.is_empty()` false).

## 2. The levers

1. **Completion-certificate leaf probes** (`ProbeState::complete_ascii`,
   `complete_unknown`). The prefix parse records, per terminal EOF
   observation, the ASCII bytes whose single-byte append at the boundary
   makes some terminal succeed past the boundary: `Str` next-byte
   completion, fixed-regex length-1 start sets and
   `remaining + 1 == fixed.len()` partials, character-class/decoded-class
   ASCII bits, bulk-run predicate bytes when `count + 1 >= min`, and the
   string kernel's quote completion (decided by rescanning the string
   suffix plus the quote, so trailing-backslash/`\uXXXX` escape states are
   exact). `mark_eof_all` (general regex, consume-all success, state,
   custom, dynamic) sets `complete_unknown`, disabling the shortcut for
   the step. At the root's children, a leaf node with an ASCII
   representative is then decided by set membership — its only mask bit is
   `exact_live` — with no probe parse. Non-leaf nodes, non-ASCII
   representatives, and grammars carrying anything outside the pure core
   combinators (lookaround, state, capture, custom, trivia) fall through
   to the existing probe path. This turns all 220 probes of the trajectory
   into 0, including the string-interior quote (the earlier
   `mark_eof_string_interior` cases are resolved by the rescan).
2. **Probe construction diet.** `SessionOracle::cache` is now
   `Option<DenseCache>`: handing the memo to a parser is `Option::take`.
   The old `std::mem::take` called `DenseCache::default()` =
   `new(4096)` per parser construction — a 16 KiB `-1` slot fill plus a
   ~100 KiB entries allocation and free on every probe. Measured probe
   construction 0.75 → 0.36 µs.
3. **Probe-only Entity unwrap.** `try_atom_impl` resolves transparent
   `Entity` alias chains before dispatch/memoization when a probe state is
   installed (normal parses keep the wrapper's memo entry unchanged). The
   JSON grammar wraps every atom reference in an `Entity`; probe cache
   misses fall 8789 → 5759 across the trajectory and the prefix parse's
   misses 1465 → 972.
4. **Arena-alive retention from step 0.** Session parsers call
   `disable_arena_rollback`: a failed-branch arena rollback bumps the
   arena generation and invalidates the pool-backed entries the structural
   retention keeps (the empty-cache path). The arena is still truncated at
   the probe checkpoint; a prefix parse now retains pool-backed successes
   from its first step (entries 0 → 2 at step 1, warm from then on).
5. **Retention + wire diet.** `retain_prefix_successes` no longer runs the
   redundant full-scan `prune_before` (the adopt pass's keep predicate
   already enforces strict-below and the root exclusion).
   `TokenBitmask::to_wire` stages 64-word chunks into a spare-capacity
   `Vec` (capacity + 1), so the C ABI's NUL `push(0)` no longer reallocates
   and copies the 4/16 KiB buffer on every step.

## 3. Numbers

Host: heavily loaded (load average ~100–130, 112 users) throughout; same
process interleaved legs. `/tmp/ab982.py` loads the clean origin/main
`c069585` baseline dylib and the final candidate dylib in separate
`NativeContext`s, alternates leg order, and asserts the mask wire bytes
are identical at every one of the 28 steps on every leg (5 legs, both
vocabs). Both wall (`perf_counter_ns`) and thread CPU (`thread_time_ns`)
medians are shown.

| vocab | baseline legs (µs/token) | candidate legs (µs/token) | medians | speedup |
|---|---|---|---|---|
| 32k | wall 60.73, 65.40, 27.00, 27.33, 25.71 | wall 14.04, 8.98, 9.08, 10.17, 8.81 | 27.33 → **9.08** | **3.01×** |
| 32k | cpu 60.25, 48.08, 26.46, 26.85, 25.23 | cpu 13.52, 8.60, 8.71, 9.73, 8.44 | 26.85 → **8.71** | **3.08×** |
| 128k | wall 31.62, 47.23, 28.35, 30.58, 48.94 | wall 12.46, 12.33, 11.08, 12.38, 12.50 | 31.62 → **12.38** | **2.56×** |
| 128k | cpu 31.15, 46.65, 27.81, 30.10, 48.44 | cpu 12.08, 11.92, 10.56, 11.60, 12.02 | 31.15 → **11.92** | **2.61×** |

- Wire identity: zero byte differences across 5 legs × 28 steps × both
  vocab sizes; all in-crate differentials and the FFI wire test (`mask_ffi`).
- Official `constrained_decode_bench.py` (parsanol cell + llguidance in
  process; xgrammar cannot import in this environment — huggingface-hub
  version mismatch — so its receipted 1.17 / 1.54 remains):

| vocab | parsanol runs | llguidance runs |
|---|---|---|
| 32k | 8.54, 8.04, 8.50 (median 8.50) | 7.79, 7.62, 7.62 (median 7.62) |
| 128k | 12.38, 11.46, 11.17 (median 11.46) | 20.88, 21.29, 20.58 (median 20.88) |

- **Against the receipted competitors** (llguidance 7.38 µs at 32k / 20.58
  µs at 128k; xgrammar 1.17 / 1.54): at 32k the gap narrows from ~3.3× to
  ~1.15× (8.50 vs 7.38 receipted; 8.50 vs 7.62 same-host). At 128k the
  mask is now **faster than llguidance** — 11.46 vs 20.58 receipted
  (~0.56×), 11.46 vs 20.88 same-host (~0.55×), was ~1.5× behind after
  #972. xgrammar remains far below.
- The remaining 32k price is the prefix parse itself (~4–6 µs of Rust
  `mask_for`, almost all of it the incremental spine re-derivation, still
  present once per step) plus the per-step FFI/Python handoff, which is
  the same order as llguidance's `compute_bitmask` call.
- `mask_open` (trie build + equivalence partition, once per session) is
  unchanged by the mask step: the instrumented profiling build's runs were
  load-dominated (~175–372 ms at 32k, ~1.1–1.34 s at 128k on this loaded
  host; the receipt's clean-host ~38 ms / ~159 ms remain the shape).
- Memory: probes are gone from the benchmark trajectory, so their arena
  cells disappear; the arena-alive retention keeps the prefix's footprint
  (bounded by the prefix parse plus the retained region), and the arena is
  still rolled back to the per-step checkpoint.

## 4. Gates

- All in-crate differentials green, including the new ordered-choice pin
  `the_completion_certificate_matches_stateless_on_ordered_choice`
  (a later longer alternative's completion byte shadowed by an earlier
  shorter PEG success, plus a rewind prefix), and the existing JSON /
  escapes, lookahead, exact-quote, fixed-regex-frontier and partial-resume
  differentials.
- `limited-cargo test -p parsanol --lib`: **746 passed**, 0 failed.
- `limited-cargo test -p parsanol --test mask_ffi`: **5 passed**.
- `RUSTUP_TOOLCHAIN=stable limited-cargo clippy --workspace --all-targets
  -- -D warnings`: green (one pre-existing manifest `package.homepage`
  redundancy warning only).
- `cargo fmt --all --check`: green. `typos .`: green.
- No public API change (new fields/methods are private or `pub(crate)`;
  `TokenBitmask::to_wire` returns the same bytes); no new dependencies;
  `docs/BENCHMARKS.md` untouched.

## Status

Branch `sota/982-mask` (worktree `rs-982`), based on origin/main `c069585`
(engine 1.8.10). Changed files: `parsanol/src/constrain.rs`,
`parsanol/src/portable/parser/mod.rs`, this receipt.
