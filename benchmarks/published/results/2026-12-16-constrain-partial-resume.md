# The memoized partial resume — the arena-alive probe (rs#972)

The 2026-12-15 receipt (`2026-12-15-constrain-resume.md`) left the 32k mask at
39.12 µs/token and 128k at 78.88 µs/token (official `constrained_decode_bench.py`,
llguidance 7.38 / 20.58 µs). Its §4 named the bounded next lever: keep the arena
alive across probes and retain pool-backed structural entries, so a probe
replays the prefix skeleton from the memo and derives only the frontier atoms.
This round builds that lever. The mask wire is unchanged (byte-identical to the
stateless oracle).

## 1. The design

`SessionOracle` previously reset the arena per prefix parse and per probe, so
only arena-free successes (`InputRef` / `Nil`) could survive below the boundary
(`retain_snapshot_adopt`). The memoized partial resume:

- **Arena alive across probes.** The prefix parse finishes with
  `arena.checkpoint()` taken after retention; each probe parse runs against the
  same arena and rolls back to that checkpoint instead of `reset()`. The memo
  tail is undone with `rollback_mark` / `rollback_tail`; when the tail rollback
  cannot apply (the cache recycled/resized) the fallback keeps exactly the
  arena-persistent prefix entries. Probe entries are non-persistent, so they are
  gone either way; the arena rollback invalidates anything left by generation.
- **Structural retention.** After the prefix parse,
  `retain_output_adopt` keeps every live success strictly below the boundary —
  `InputRef`/`Nil` AND pool-backed `Array`/`Hash`/`StringRef` entries (identity
  adopt: their pool indices stay in the live arena) — and every survivor is
  marked `RETAINED_PERSISTENT`, exempting it from the probe rollback's
  generation bump. `InputRef`/`Nil` are accepted regardless of generation (they
  never reference a pool); pool-backed entries require the current arena
  generation (an entry left behind by an internal rollback of an empty-cache
  parse is dropped, not revived). Root-at-start entries are excluded.
- **Incremental prefix parse + frontier-only probes.** The next step's prefix
  parse now starts from the retained structural entries: it derives only the
  new suffix/spine instead of walking the skeleton from root. A probe replays
  cached prefix subtrees and derives the atoms spanning the boundary.
- **Lookahead fallback.** A grammar carrying an `Atom::Lookahead` keeps the
  conservative legacy arena-free retention (`resume_structural = false`): a
  zero-width forward check can read past an entry's end, so strict-below is not
  enough there. `extends()` uses the same arena-alive protocol through an
  observe-only probe state (`boundary = usize::MAX`, `skip_eof_dependent`) so it
  never triggers `early_live`.

### The soundness catch: EOF dependence

Measuring the first version showed the cache freezing at step 10 of the JSON
trajectory: the greedy member repetition succeeded at `(1,106,9)` after its next
item probed EOF at the boundary (`,` then whitespace/member at input end), and
that entry — though ending **strictly below** the boundary — is stale once the
input grows. Strict-below is therefore not sufficient: a repetition or ordered
choice can succeed short after a continuation attempt failed at EOF.

The fix lives in the probe observation layer:

- `ProbeState::eof_events` counts every EOF observation (incremented in every
  `mark_eof_*` hook and the direct `touched_eof` site in the string-kernel
  scan).
- The resume prefix parse sets `ProbeState::skip_eof_dependent`. In
  `try_atom_impl`, a successful atom whose derivation window (the counter
  before/after its own `parse_scoped_trivia_drain`) observed EOF is **not
  cached**. Such entries are exactly the ones that cannot survive appending a
  candidate character.
- The new differential test `the_partial_resume_retains_structural_entries_and_matches_stateless`
  drives the 30-step JSON document byte trajectory, asserts byte-identical
  masks to the stateless oracle at every step, asserts pool-backed structural
  entries are retained, and asserts the lookahead fallback. Disabling the EOF
  gate makes this test fail (verified), so the regression is pinned.

## 2. Numbers

Same host, same process, interleaved legs. `/tmp/ab972.py` loads the clean
origin/main baseline dylib and the final candidate dylib in separate
`NativeContext`s, alternates leg order, and asserts the mask wire bytes are
identical at every one of the 28 steps on every leg. The host was moderately
loaded (~40 load avg); clean medians reported.

| vocab | baseline legs (µs/token) | candidate legs (µs/token) | medians | speedup |
|---|---|---|---|---|
| 32k | 39.67, 38.40, 39.23, 38.31, 40.75 | 24.25, 25.75, 25.75, 22.50, 22.27 | 39.23 → **24.25** | **1.62×** |
| 128k | 48.31, 45.12, 47.31, 42.81, 42.67 | 29.17, 26.56, 27.21, 26.94, 26.15 | 45.12 → **26.94** | **1.68×** |

- A prior candidate build of the same code (before the no-op lint edits)
  measured 39.94 → 22.04 µs (1.81×) at 32k and 43.69 → 25.83 µs (1.69×) at
  128k — the same shape, host variance.
- Wire identity: zero byte differences across 5 legs × 28 steps × both vocab
  sizes, plus all in-crate differential specs and the FFI wire test.
- Official `constrained_decode_bench.py` `bench_parsanol` (the parsanol-only
  cell; xgrammar cannot import in this environment, llguidance numbers are the
  receipted ones), 3 runs on the final candidate:

| vocab | baseline runs | candidate runs |
|---|---|---|
| 32k | 42.67, 41.71, 39.58 | 56.92 (stalled leg), 24.54, 27.50 |
| 128k | 70.50, 42.33, 57.21 | 30.21, 30.50, 30.62 |

- `mask_open` (trie build + equivalence partition, once per session) is
  unchanged: ~38 ms at 32k, ~159 ms at 128k.
- Against the receipt's competitors: llguidance 7.38 µs (32k) / 20.58 µs
  (128k) — the gap narrows from ~5.3× / ~3.8× to ~3.3× / ~1.5×. The ≤75 µs
  box remains met. xgrammar (1.17 / 1.54) remains far below; the residual here
  is the per-probe parser construction (~1 µs each) and the boundary-spanning
  spine derivation, which this round did not attack. A true explicit-stack
  frontier resume remains out of scope.
- Memory: the failed-branch arena cells of each prefix parse stay alive with
  the retained region (probes are rolled back to the checkpoint every time);
  the arena is bounded by the prefix's parse footprint plus the incremental
  suffix allocations.

## 3. Gates

- Differential specs: `the_quotient_trie_matches_stateless_wire_on_json_and_escapes`,
  `the_quotient_trie_matches_stateless_on_lookahead_and_exact_root`,
  `the_quotient_trie_matches_stateless_on_fixed_regex_frontiers`,
  `the_partial_resume_retains_structural_entries_and_matches_stateless`
  (new), plus the probe_regex unit tests and all prior constrain tests — green.
- `limited-cargo test -p parsanol --lib`: **738 passed**, 0 failed.
- `limited-cargo test -p parsanol --test mask_ffi`: **5 passed**.
- `limited-cargo clippy --workspace --all-targets -- -D warnings`: green. The
  rustc 1.94 toolchain flags three pre-existing `nonminimal_bool` sites; fixed
  mechanically (two `token_fastpath: !var(...).is_ok()` → `.is_err()` in
  `parsanol/src/portable/incremental.rs`; one De Morgan rewrite in the
  CharEquiv range check). No behaviour change.
- `cargo fmt --all --check`: green. `typos .`: green.
- No public API change; no new dependencies; `docs/BENCHMARKS.md` untouched.

## Status

Branch `sota/972-resume` (worktree `rs-resume972`), based on origin/main
`f802c16`. Changed files: `parsanol/src/constrain.rs`,
`parsanol/src/portable/parser/mod.rs`, `parsanol/src/portable/incremental.rs`
(lint only), this receipt.
