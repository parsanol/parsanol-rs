# The value-free session parse and the parser-construction diet (rs#1040)

The 2026-12-17 receipts (`2026-12-17-constrain-mask-32k.md`,
`2026-12-17-constrain-mask-gap.md`) left the 32k mask at ~7.0 µs/token
(128k ~10.0) against llguidance's 7.38 / 20.58, with xgrammar at
1.17 / 1.54. The named residual: the prefix parse itself (~4–6 µs of
Rust `mask_for`, mostly the incremental spine re-derivation, once per
step) plus the per-step FFI/Python handoff. This round instruments that
path on the current main, then takes the cheap per-step work out of
the session parse. The mask wire is unchanged (byte-identical to the
stateless oracle at every step).

## 1. The decomposition (instrumented baseline)

A temporary env-gated instrumentation build (`PARG_CONSTRAIN_STATS`,
removed before landing) measured the 28-step JSON byte trajectory at
32k in one pass (steps b = 1..27; the b = 0 step pays the cold regex
compile and is excluded), medians of the per-step timings (ns; the
host timer quantum is ~42 ns, and the phase timings include the
instrumentation's per-dispatch counter and timers):

| component | median (ns) | share |
|---|---|---|
| `parse` (prefix parse + probe observations) | 3,917 | 58% |
| `into` (parser drop + cache hand-back + `last_text`) | 1,166 | 17% |
| `retain` (post-parse retention) | 584 | 9% |
| `ctor` (parser construction + setup) | 542 | 8% |
| `walk` (trie walk, certificate path) | 417 | 6% |
| `lcp` (LCP + prune/seal) | 42 | 1% |
| **`mask_for` total (step-median)** | **6,749** | |

Counters: 40 dispatches per step (median; 20–100), 12 cache hits and
10–25 misses per step, 0 probes across the trajectory (the completion
certificate covers every visited root child). The parse still spends
its time in the spine chain of sequence/repetition/named dispatches
and the dense-cache lookups; the warm cache hits replay the prefix
skeleton below the boundary.

The Python handoff was measured separately (interleaved, on the
pre-lever dylib): the published `parsanol._ffi.mask_step` re-assigns
`argtypes` / `restype` on the ctypes function and re-encodes the
prefix on every call. A direct wrapper that hoists `argtypes`
measured 5.79 vs 4.55 µs/token (p10 5.83 vs 4.57 over 30 interleaved
rounds) — ~1.25 µs of per-step Python handoff in the official
benchmark's parsanol cell. That lever lives in parsanol-python, not
this crate (see §4).

## 2. The levers

1. **Outcome-only (value-free) session derivation**
   (`PortableParser::set_value_free`, gated on
   `SessionOracle::leaf_certificate`). The session's parsers (prefix
   parse, candidate probes, `extends`) run the same derivation, memo
   and probe observations, but composite atoms return `AstNode::Nil`
   without building AST values: no `store_tagged_cached` arrays for
   sequences/repetitions/`Maybe` (including the zero-width `Maybe` /
   `Repetition` empty tagged arrays the spine rebuilt at the boundary
   every step), no `store_hash` for `Named` (the JSON spine's
   `object` / `array` / `member` / `number` / `string` wrappers), no
   `items` accumulation, and no capture-scope pushes (a pure-combinator
   gate: `Capture`/`State`/`Lookahead`/`Trivia`/`Dynamic`/`Scope`/
   `LazyRepetition`/`Custom` all disable `leaf_certificate`). Cache
   entries keep the same key/success/end position/persistence flags;
   probes replay from end positions alone (their values are never
   read). Terminals keep returning `InputRef` (no arena storage).
2. **Boundary-ending success insert skip** (in `try_atom_impl`). Under
   the prefix parse (`skip_eof_dependent`), a success ending exactly at
   the input end is dropped by the post-parse retention
   (`end_pos >= boundary`); the cache insert is skipped rather than
   paid and then dropped.
3. **Shared empty diagnostic Arcs.** A fresh `PortableParser`'s default
   `expected_labels`, `ranked_failures` and both
   `empty_legacy_failure` vectors were `Arc<Vec<_>>::default()` — four
   heap allocations per construction and four frees when the per-step
   parser drops. One process-wide empty Arc each, cloned (a refcount
   bump); the failure paths still allocate a fresh Arc when a label is
   recorded.
4. **Precomputed grammar construction facts** (`GrammarFacts`). The
   constructor's `atom_recursion_facts` pass and the `has_lazy_rep`
   atom scan were two O(atoms) passes per per-step parser; the session
   computes both once at open time and hands them to a new
   `pub(crate)` constructor variant.
5. **Differential pin update.** The partial-resume retention pin now
   counts retained successes (the value-free session caches node-less
   entries) and additionally asserts the session caches no
   `Array`/`Hash` node tags.

## 3. Numbers

Host: shared macOS host, load average ~70–100 throughout; same
process interleaved legs. Both dylibs were built with the same
`--release` profile with `lto = false, codegen-units = 16` (the host's
single-codegen-unit fat-LTO compile had been taking >30 min under the
shared load); the same-profile A/B delta is the comparison. The A/B
harness (`ab1040.py`) loads the two cdylibs through separate
`NativeContext`s, alternates leg order, asserts the mask wire bytes
are identical at every one of the 28 steps on every leg, and reports
both wall (`perf_counter_ns`) and thread CPU (`thread_time_ns`) leg
medians. Stalled legs are visible and included in the all-leg
medians; clean legs exclude a leg whose median is >15 µs.

| vocab | baseline legs (µs/token, wall) | candidate legs (µs/token, wall) | medians | speedup |
|---|---|---|---|---|
| 32k | 9.25, 8.90, 8.90, 9.44, 9.06, 8.15, 8.83, 8.83, 8.65 | 8.15, 8.33, 7.92, 8.17, 8.42, 8.19, 7.92, 8.17, 22.17 | 8.90 → **8.17** | **1.09×** |
| 128k | 12.23, 11.75, 11.88, 13.73, 11.19, 11.46, 10.31 | 11.21, 27.23, 9.60, 10.92, 9.25, 9.69, 9.29 | 11.75 → **9.69** | **1.21×** |

- CPU-time leg medians track the same shape: 32k 8.44 → 7.69 (1.10×);
  128k 11.31 → 9.25 (1.22×).
- Clean legs only (8/9 at 32k, 6/7 at 128k): 32k wall 8.90 → 8.17
  (1.09×), CPU 8.46 → 7.67 (1.10×); 128k wall 11.67 → 9.65 (1.21×),
  CPU 11.22 → 9.20 (1.22×). One candidate leg per vocab was stalled
  by the host (22.17 at 32k, 27.23 at 128k) and is included in the
  all-leg medians.
- The measured delta is ~0.79 µs/token at 32k (pairwise leg median
  -0.79, range -1.27..+0.04) and ~1.85 µs/token at 128k (pairwise
  median -1.85, range -2.81..-1.02). Against the receipted clean-host
  32k baseline (~7.0 µs) the delta puts 32k at roughly 6.2–6.3 µs
  (128k ~8.1 µs from the receipted ~10.0); the absolute numbers here
  are from a loaded host and are not directly comparable to the
  clean-host receipts.
- Wire identity: zero byte differences across every leg × 28 steps ×
  both vocab sizes, plus the in-crate differentials and `mask_ffi`.
- Official `constrained_decode_bench.py` parsanol cell
  (`PARSANOL_CDYLIB` pointing at each dylib, three interleaved runs per
  side, 32k, 28 steps):

| vocab | baseline runs | candidate runs |
|---|---|---|
| 32k | 8.38, 8.54, 16.92 (median 8.54) | 7.67, 7.25, 8.79 (median 7.67) |

- `mask_open` is untouched by the lever (load-dominated on this host:
  54–507 ms at 32k, 2.2–2.6 s at 128k — the clean-host ~38 ms / ~159 ms
  remain the shape).

## 4. Floor and next levers

- The 32k `mask_step` on this host is ~7.7 µs (Rust core ~6.5 µs plus
  ~1.2 µs of Python/ctypes handoff). xgrammar's 1.17 µs remains ~5–6×
  below: closing that cannot come from trimming value construction —
  the per-step spine re-derivation (seen as the `parse` phase, 58% of
  the step) and the per-step parser construction/teardown are the
  floor of this architecture.
- **Next engine lever:** an explicit frontier/continuation resume —
  persist the parser's boundary frontier (active frames + positions)
  across steps instead of re-deriving the spine from the root, or a
  derivative/automaton mask engine (the xgrammar/llguidance shape).
  This is a parser-architecture change, not a per-atom optimization.
- **Next binding lever (parsanol-python):** hoist the per-call
  `argtypes`/`restype` assignment in `_ffi.mask_step` and avoid the
  prefix re-encode (~1.25 µs/token measured on this host); the C ABI
  could also grow an additive step-into-caller-buffer entry to avoid
  the 4 KiB wire allocation on every step. Neither is in this PR.

## 5. Gates

- `limited-cargo test -p parsanol --lib`: **777 passed**, 0 failed.
- `limited-cargo test -p parsanol --test mask_ffi`: **5 passed**, 0 failed.
- `cargo fmt --all --check`: green.
- `RUSTUP_TOOLCHAIN=stable limited-cargo clippy --workspace --all-targets -- -D warnings`: green.
- No public API change (new items are `pub(crate)` or private helper
  fields/methods); no new dependencies; `docs/BENCHMARKS.md` untouched.

## Status

Branch `perf/constrain-1040` (worktree `rs-1040`), based on origin/main
`be957b6` (engine 1.8.19). The two dylibs were built from the same
source tree before the version-only rebase (engine stamp 1.8.18; the
rebased commits change only the workspace version and ENGINE-COMPAT).
Changed files: `parsanol/src/constrain.rs`,
`parsanol/src/portable/parser/mod.rs`, this receipt.
