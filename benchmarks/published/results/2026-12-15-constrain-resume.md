# The constrained-decoding probe frontier — measured (2026-12-15, rs#955)

The 2026-12-14 trie receipt left the 32k mask at ~1,580–2,240 µs/token and
named suffix-only candidate parsing (the resume) as the remaining lever.
This round re-measured the decomposition first, found two probe-side levers
that dominate the walk without any parser-framing rewrite, and landed them.
The mask wire is unchanged (byte-identical to the stateless oracle).

## 1. The decomposition bound (origin/main, instrumented)

Instrumented `SessionOracle` on a temporary build (stats gated by
`PARG_CONSTRAIN_STATS`, removed before landing); baseline = both toggles
disabled = origin/main behavior. 32k vocab, json trajectory, 28 steps,
median per step on this host:

| component | per step | share | per probe |
|---|---|---|---|
| prefix parse (`mask_for` root parse + retention) | 11.2 µs | 0.7% | — |
| trie walk | 1,638 µs | 99.3% | — |
| — probes | **235 probes** | | |
| — parser construction (`new_with_cache_in_place_and_analysis` + policy) | 234 µs | | 1.00 µs |
| — probe parse (`PortableParser::parse`) | 1,271 µs | | 5.41 µs |
| — cache `rollback_tail` | 93 µs | | 0.39 µs |
| — walk bookkeeping | ~40 µs | | ~0.17 µs |
| **total** | **1,651 µs** | | ~7.0 µs/probe |

Two findings explain the 235 probes and the per-probe cost:

1. **Every step walked all 171 root trie children.** The prefix probe's
   frontier was always `frontier_all`: the json grammar's case-insensitive
   literal atoms (`(?i:true)`, `(?i:false)`, `(?i:null)`) fall through
   `parse_re`'s general path, which calls `ProbeState::mark_eof_all()`
   unconditionally — even though a failure on existing bytes is often
   definitive. `mark_eof_all` sets `frontier_all` and `non_string_eof`,
   which defeats both the `RootFilter::Ascii(frontier)` and the
   `string_only_eof_quote` (`MustContain(quote)`) filters: `RootFilter::All`
   is chosen, so all 171 root classes (128 non-ASCII `Exact` classes + ~43
   ASCII classes from the `(?i:...)`/hex splits) plus ~64 descendant nodes
   are probed — 235 probes/step, ~230 of them `Continue` (5 `AllLive`,
   0 `AllDead`), and the `string_eof_quote` quote-pruning never triggers
   (because `non_string_eof` is set).
2. **Every fresh parser wiped the session cache.**
   `set_ascii_state_match_atoms(&decoded.ascii_matches)` compares
   `vec![false; atom_count]` (the empty `ascii_matches` case) against the
   construction default `Vec::new()` — unequal — so
   `reset_policy_state()` runs on every parser construction, calling
   `DenseCache::clear()` (`slots.fill(-1)` over 4096 slots) and discarding
   the prefix's retained cache before every probe (and every step). With
   the cache kept, probe parse drops ~10% (1,418 → 1,271 µs across the
   235 probes) and construction/rollback stop paying the clear.

The floor of the baseline: 99.3% of the step is the 235 probes, i.e.
re-deriving the prefix skeleton ~235 times with a cold cache.

## 2. The levers (probe-count reduction + per-probe cost)

### Lever 1 — fixed-regex probe frontier (`probe_regex.rs`, probe-only hook in `parse_re`)

A regex whose HIR is a fixed-length sequence of single-character
literal/class positions (`Literal`, `Class::Unicode`, `Concat`,
`Capture`) has a per-position predicate; the regex engine is not needed to
decide it during a probe. `probe_regex::fixed_for(pattern)` analyses and
caches (thread-local, like `regex_cache`) one `FixedRegex` per pattern:
per-position ASCII byte set + a `non_ascii` flag for classes with
non-ASCII members (case-folded `s` in `(?i:false)` also matches `ſ`
U+017F). During a probe only (`self.probe.is_some() && !self.reference`):

- ASCII input: `Match` → `Ok` with `InputRef(pos, len)` (no regex call);
  `Mismatch` → definitive failure (no probe mark); `Partial` (input ended
  mid-pattern) → `mark_eof_set(next ASCII set, may_non_ascii)`.
- At `pos >= len`: `start_set()` marks the exact first-character set
  instead of `mark_eof_all()`.
- Non-ASCII input byte → `Unknown`, falls through to the real regex and
  the old conservative observation; non-fixed shapes (repetitions,
  alternations, literal non-ASCII, etc.) return `None` and keep the old
  path. `may_non_ascii` positions still set `frontier_all` alongside the
  exact ASCII bits, so pruning stays sound.

Effect: the prefix probe now produces the exact frontier — at value-start
steps `Ascii(pop≈24)`; inside a string `non_string_eof=false,
string_eof_quote=Some(34)` → `RootFilter::MustContain(34)`. Root-active
children collapse from all 171 to the frontier's classes and the filler
subtree descendants are no longer walked. `(?i:false)` was the one case
that had to be handled explicitly — before the `non_ascii` flag the
analyzer bailed on its `s` class (ſ), which is why an intermediate build
showed zero probe reduction.

### Lever 2 — warm session cache (`set_ascii_state_match_atoms`)

Treat an empty `ascii_state_match_atoms` vec and an all-false vec as the
same policy: when `indexes.is_empty()` and no entry is true, return `Ok(())`
without building the `vec![false; atom_count]` and without
`reset_policy_state()`. A non-empty-to-empty transition still resets (the
`state_match_ascii` test drives that path). Fresh parsers handed the
session's retained cache no longer clear it; probe parses reuse retained
arena-free prefix successes, and across steps the cache below the LCP is
reused as designed.

## 3. The A/B (same host, same process, interleaved legs)

`ab_bench.py` loads the origin/main baseline dylib and the final dylib via
separate `NativeContext`s in one process, alternates legs, and asserts the
wire bytes are identical at every step (28 steps × legs). The host was
heavily loaded (load avg ~500–700 throughout), so stalled legs are visible;
clean legs are reported separately from the stalled ones.

| vocab | baseline legs (µs/token) | final legs (µs/token) | clean final median |
|---|---|---|---|
| 32k | 1900, 1966, 2487, 13634, 14246 | 39.2, 40.2, 41.1, 41.3, 126.2 | **~41 µs** |
| 128k | 2994, 3025, 4236 | 43.2, 63.0, 77.8 | **~63 µs** |

- **32k: 41 µs/token** (4/5 legs 39–41; one stalled leg 126) versus the
  receipted 1,580–2,240 µs → **~40–55×**; the ≤75 µs/token stretch box is
  **met**.
- **128k: 43–78 µs/token** (median 63) vs 2,040 receipted (~3,000 measured
  today) → **~48×**; also around the 75 µs box.
- Official `constrained_decode_bench.py` on the final dylib:

| vocab | parsanol | xgrammar | llguidance |
|---|---|---|---|
| 32k | 39.12 µs | 1.17 µs | 7.38 µs |
| 128k | 78.88 µs | 1.54 µs | 20.58 µs |

- `mask_open` (trie build + equivalence partition, once per session):
  ~235 ms at 32k, ~980 ms at 128k at this loaded host (unchanged by this
  round).
- **The honest gap to the 75 µs box**: met at 32k (~41 µs) and around it at
  128k (~43–79 µs depending on leg). **The gap to llguidance is still
  ~5.3× at 32k (39 vs 7.4 µs) and ~3.8× at 128k (79 vs 20.6 µs)** — not
  beaten. The residual is ~11 µs/step prefix parse + a handful of probes ×
  (~1 µs ctor + ~2–4 µs parse + rollback). Beating 7.4 µs needs the prefix
  parse itself (11 µs) gone, i.e. a real frontier resume.

## 4. The resume assessment (direction a)

A generic true resume is not available in the current engine: the parser
is a recursive-descent packrat (`try_atom_impl` frames: sequence cursors,
repetition loops, alternative choices, lookahead/capture scopes) plus
mutable parser state (`capture_state`, arena, diagnostics). The boundary's
derivation state IS the live Rust call stack; there is no explicit
continuation/frame stack to snapshot or restore behind `ProbeState`.
Building one means rewriting the derivation as an explicit-stack VM with a
serialisable continuation — large parser-framing surgery, not attempted.

The memoized partial resume is what the engine already models: the
packrat cache. Lever 2 activates its reuse (only arena-free `InputRef`/`Nil`
successes strictly below the boundary are retained because the arena is
reset per probe). A deeper partial resume would keep the arena alive
(arena checkpoint/rollback instead of `reset`) and retain pool-backed
successful structural entries (`retain_output_adopt` /
`RETAINED_PERSISTENT`), so a probe would derive only the frontier atoms
instead of walking the structural skeleton from root. That is the next
bounded lever (it can remove the ~2–4 µs/probe parse cost and makes the
prefix parse incremental); it was not built because the 75 µs box is met
with the probe-frontier levers alone.

## 5. Wire differential and gates

- New differential `the_quotient_trie_matches_stateless_on_fixed_regex_frontiers`:
  mid-literal case-folded prefixes (`(?i:true/false/null)`, mixed case),
  value-start EOF, string interiors, longer tokens closing a literal or a
  string — byte-identical to the stateless oracle (plus a `probe_regex`
  unit test pinning `(?i:false)`'s `s ↔ ſ` non-ASCII fold member and the
  `Unknown` fallback).
- Existing: `the_quotient_trie_matches_stateless_wire_on_json_and_escapes`,
  `the_quotient_trie_matches_stateless_on_lookahead_and_exact_root`, all
  previous oracle/mask tests; `tests/mask_ffi.rs`
  (`c_mask_wire_matches_the_rust_emitter` etc).
- Full `limited-cargo test -p parsanol --lib`: **733 passed**. At the
  real-vocab level, `ab_bench.py` asserted baseline-vs-final wire identity
  at every step of 32k and 128k trajectories across all legs.
- `clippy --workspace --all-targets -- -D warnings` green; `cargo fmt
  --all --check` green; `typos .` green (test-literal partial tokens added
  to `typos.toml`). No public API changes; parser hot-path edits are
  additive and confined to the probe hook (`parse_re` only under
  `probe.is_some()`), `ProbeState::mark_eof_set`, and the
  `set_ascii_state_match_atoms` early return. `incremental.rs`,
  `token_leaf.rs`, `cache/frame.rs` untouched.

## Status

Landed in worktree `rs-resume` (branch `sota/955-resume`), commits:
`e9e5d07` (levers + differential), `8c11eaf` (typos-safe test literals).
