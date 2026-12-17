# The definitive-failure retention + probe-table diet — the last 32k mask gap (rs#988)

The 2026-12-17 receipt (`2026-12-17-constrain-mask-gap.md`) left the 32k
mask at 8.50 µs/token (128k 11.46) against llguidance's 7.62 / 20.88 same-host
(xgrammar 1.17 / 1.54 receipted). Its §3 named the residual: the prefix
parse itself (~4–6 µs of Rust `mask_for`, almost all of it the incremental
spine re-derivation, still present once per step) plus the per-step
FFI/Python handoff. This round profiles that residual with an instrumented
build, then attacks the named components. The mask wire is unchanged
(byte-identical to the stateless oracle).

## 1. The post-#982 decomposition (instrumented)

A temporary env-gated instrumentation build (`PARG_CONSTRAIN_STATS`, removed
before landing) carrying a runtime path toggle (`PARG_CONSTRAIN_OPT=0`
restores the pre-#988 path — identical to origin/main — so the same dylib
measures both): the 28-step JSON trajectory at 32k, 5 passes per path (140
step samples each), per-step medians (ns). The host was heavily loaded
throughout (load average 60–160), so the medians are quoted per STEP (each
step's median across the five passes) and then a median over the 28 steps:

| component | baseline (opt=0) | candidate (opt=1) | change |
|---|---|---|---|
| `parse` (prefix parse + frontier obs) | 5,812 | **4,271** | 1.36× |
| `retain` (post-parse retention) | 750 | **520** | 1.44× |
| `walk` (trie walk, cert path) | 500 | 480 | 1.04× |
| `ctor` (parser construction + policy) | 458 | 646 | — |
| `into` (cache hand-back + last_text) | 250 | 250 | 1.00× |
| `prune` (LCP prune) | 42 | 42 | — |
| `lcp` | 42 | 42 | 1.00× |
| **`mask_for` total (step-median)** | **9,042** | **7,229** | **1.25×** |
| `mask_for` total (min of step medians) | 4,125 | 3,750 | 1.10× |

Counters (sums over the five 28-step passes): cache hits 1,055 → 1,915,
cache misses 4,825 → 3,125 (per step 34.5 → 22.3; the retained definitive
failures remove ~35% of the spine's misses); the retained entry set at the
last step 40 → 92 (the extra entries are the retained definitive failures).
Every step's cert/frontier values are identical between the two paths (wire
identity asserted at every step).

What the baseline numbers say the residual is:

- **`parse` is still ~60% of `mask_for`**. The spine re-derivation re-tries
  the alternative branches that failed at earlier positions: those failures
  were dropped by the retention (successes only), so every step re-derived
  them (misses ≈ 34/step: construction of the failed alternatives, their
  cache lookups and failure inserts).
- **Per-dispatch cost inside `parse`**: every probe-time `Re` terminal
  dispatch (all JSON regex atoms are fixed-shape) went through
  `probe_regex::fixed_for(pattern)` — a thread-local `RefCell<HashMap<String,
  Option<Arc<FixedRegex>>>>` lookup with SipHash and an Arc clone. The JSON
  trajectory dispatches ~20–60 `Re` atoms per step.
- **`retain` was O(entries)**: after the tail retention, the oracle looped
  over the whole entry table to OR `RETAINED_PERSISTENT_BIT` into every
  generation word (the tail pass had already visited the fresh entries).
- **`prune` scanned the whole table** (`entries.retain` in `prune_before`)
  on every step even though a growing prefix's LCP already covers every
  retained entry (the prune drops nothing).
- **Per-step allocations on the FFI path**: `mask_for` allocated a fresh
  `words` Vec (4 KiB at 32k, 16 KiB at 128k), `to_wire` a second buffer and
  copied the LE bytes per-word; the C step reallocated an empty `CString`
  error slot per call.

## 2. The levers

1. **Definitive-failure retention** (`ProbeState::retain_definitive_failures`
   + the parser's failure-insert mark + the session retention keep).
   At a failure insert during the prefix parse, if the atom's derivation
   window observed no EOF event (`probe.eof_events` unchanged from the
   atom's entry count) and the error is not an abort, the failure entry is
   marked `RETAINED_PERSISTENT_BIT`: it was decided by the bytes before the
   input end, so it stays a failure on any extension. The session's
   retention keeps those failures below the boundary; a divergent/rewound
   prefix (`lcp < retained_below`) drops them first because their dependency
   frontier is the old boundary. Pure-combinator gated (`leaf_certificate`):
   lookahead/state/custom/trivia grammars keep the old behavior (their
   failures are not marked). EOF-dependent failures are still re-derived
   (their outcome can change).
2. **Per-atom fixed-regex probe table** (`probe_regex::FixedTable`,
   `SessionOracle::probe_fixed`, `PortableParser::share_probe_fixed`).
   The session analyses every `Atom::Re` pattern once at open
   (`probe_regex::analyze_fixed`) into an `Arc<Vec<Option<Arc<FixedRegex>>>>`;
   each parser it constructs gets the Arc, and `parse_re` classifies a
   terminal by `table[atom_id]` — no thread-local string-hash lookup and no
   Arc clone per dispatch. Parsers without the table keep the old
   `fixed_for` fallback.
3. **Tail-only retention marking** (`DenseCache::retain_output_adopt_persistent`,
   `retain_adopt_marked`'s `mark_all_persistent` flag). The retention marks
   every kept entry persistent in its own tail pass (the pass already
   visits the fresh entries), so the oracle no longer walks the whole table
   after it. `retain_output_adopt` keeps its old behavior for other
   callers.
4. **LCP prune skip** (`retained_below` + `DenseCache::seal_tail`). When
   the new LCP reaches the last retention boundary, every cached entry
   already ends below it and no root-at-start entry survives, so only the
   tail boundary resets. The LCP itself takes the `starts_with` fast path
   for an extending prefix. A divergent prefix prunes as before.
5. **Wire diet** (`SessionOracle::mask_for_wire` + `encode_wire`). The
   session keeps a reusable word scratch (`mask_scratch`), zero-fills and
   fills it in place, and encodes the LE wire once (`encode_wire` is a
   single bulk copy on little-endian targets); the C `parsanol_mask_step`
   calls the wire path directly. `TokenBitmask::to_wire` shares
   `encode_wire`. `c_set_error("")` skips allocating an already-empty
   error slot.

## 3. Numbers

Host: heavily loaded (load average 60–140, 112 users) throughout; same
process interleaved legs. `/tmp/ab988.py` loads the clean origin/main
`f02428b` baseline dylib and the final candidate dylib in separate
`NativeContext`s, alternates leg order, and asserts the mask wire bytes are
identical at every one of the 28 steps on every leg (both vocab sizes).
Both wall (`perf_counter_ns`) and thread CPU (`thread_time_ns`) leg medians
are shown. Stalled legs (host preemption) are visible and included.

| vocab | baseline legs (µs/token, wall) | candidate legs (µs/token, wall) | medians | speedup |
|---|---|---|---|---|
| 32k | 12.29, 12.38, 10.56, 12.17, 11.35, 11.12, 12.96, 26.77, 12.40 | 10.69, 18.06, 12.21, 9.50, 9.83, 10.27, 11.23, 9.29, 26.75 | 12.29 → **10.69** | **1.15×** |
| 128k | 16.21, 19.04, 15.94, 16.88, 13.96, 16.44, 15.67 | 15.96, 15.60, 14.62, 15.40, 12.29, 14.44, 16.79 | 16.21 → **15.40** | **1.05×** |

- CPU-time leg medians track the same shape: 32k 11.73 → 10.13 (1.16×);
  128k 15.71 → 14.79 (1.06×).
- Clean (non-stalled) legs: 32k baseline median 11.76 → candidate 10.48
  (1.12×; the pair-wise delta is 0.9–2.7 µs/token, median 1.6 µs). 128k
  clean legs 16.21 → 15.40 with a pair-wise delta 0.25–3.4 µs (median
  1.4 µs).
- Wire identity: zero byte differences across all legs × 28 steps × both
  vocab sizes; all in-crate differentials and the FFI wire test
  (`mask_ffi`).
- Official `constrained_decode_bench.py` (parsanol cell + llguidance in
  process; xgrammar cannot import in this environment — huggingface-hub
  version mismatch — so its receipted 1.17 / 1.54 remains), three
  interleaved runs per side on this loaded host (llguidance's own timing
  swung 7.75–17.17 µs across the same runs, so the same-process A/B above
  is the reliable comparison):

| vocab | parsanol baseline runs | parsanol candidate runs | llguidance runs |
|---|---|---|---|
| 32k | 11.58, 10.21, 9.04 (median 10.21) | 9.79, 10.88, 7.92 (median 9.79) | 17.17, 10.25, 7.75, 8.38, 8.54, 8.88 |

- **Against the receipted competitors** (llguidance 7.38 µs at 32k / 20.58
  µs at 128k on the clean host; xgrammar 1.17 / 1.54): the measured delta
  applied to the receipted clean-host baseline puts 32k at ~7.0 µs and
  128k at ~10.0 µs — at/below llguidance's 7.38/7.62 at 32k and ~2× faster
  at 128k. (On this load-swung host the absolute numbers cannot be
  compared to the clean-host receipt directly; the A/B deltas and the
  instrumented decomposition are.)
- `mask_open` (trie build + equivalence partition + the per-atom probe
  table, once per session) is unchanged by the mask step: load-dominated at
  this host (base 226–347 ms / cand 108–391 ms across the A/B runs); an
  interleaved 5-pair `mask_open` comparison at 32k gives min 87.7 ms
  (baseline) vs 68.5 ms (candidate) — the probe-table analysis (one
  `regex_syntax::parse` per `Atom::Re`, ~50 patterns) is lost in the trie
  build's noise.
- Memory: the retained entry set grows by the retained definitive failures
  (40 → 92 entries over the 28-step trajectory at the last step); the arena
  is still rolled back to the per-step checkpoint.

## 4. Gates

- New differential pin `the_definitive_failure_retention_matches_stateless`
  (the 30-step json trajectory, mid-document rewind prefixes, and a
  lookahead control asserting no retained failures).
- `limited-cargo test -p parsanol --lib`: **747 passed**, 0 failed.
- `limited-cargo test -p parsanol --test mask_ffi`: **5 passed**.
- `RUSTUP_TOOLCHAIN=stable limited-cargo clippy --workspace --all-targets
  -- -D warnings`: green.
- `cargo fmt --all --check`: green. `typos .`: green.
- No public API change (new methods are `pub(crate)` or additive
  `DenseCache` helpers; `TokenBitmask::to_wire` returns the same bytes); no
  new dependencies; `docs/BENCHMARKS.md` untouched.

## Status

Branch `sota/988-mask2` (worktree `rs-988`), based on origin/main `f02428b`
(engine 1.8.11). Changed files: `parsanol/src/constrain.rs`,
`parsanol/src/ffi/c.rs`, `parsanol/src/portable/cache/mod.rs`,
`parsanol/src/portable/parser/mod.rs`,
`parsanol/src/portable/probe_regex.rs`, this receipt.
