# The mask-step residual diet: the verified-definitive alternative-tail skip, the wire in place, the moved session tables (rs#1079)

The 2026-12-27 frontier-resume receipt
(`2026-12-27-mask-frontier-resume.md`) left the step at **1.08 µs/token**
(32k, in-crate Rust core) and named its residual: ~29 dispatches/step of
boundary exploration with 7–13 outer-alternative retry hits per step, the
per-step parser construction + teardown (~290 ns of `PortableParser` Arc
traffic), the trie walk (~125 ns), the wire copy (~100–150 ns). This
round instruments that step, bounds each named lever against the
acceptance, and lands the three whose floor is material and whose
exactness can be proven and pinned: the **verified-definitive
alternative-tail skip**, the **wire buffer filled in place**, and the
**session tables moved (not cloned)** through the per-step parser —
plus the reusable probe box.

Measured against the same host, same profile, alternating legs, wire
byte-identical at every step: the **in-crate Rust core 32k 1.125 → 1.00
µs/token (1.13×)**, 128k 1.42 → 1.17 (1.22×). The 32k ≤ 0.8 µs target
is **not** reached; the floor accounting below says what it needs.

## 1. The decomposition (bound first)

Instrumented on this host (temporary env-gated counters + phase timers,
removed before landing; the same build for every row). 32k vocabulary,
the 28-step JSON byte trajectory.

### 1.1 Dispatches per step (exact counts, 28 steps summed)

| dispatch class | per step | share |
|---|---|---|
| direct terminal (`parse_str` / `parse_re` leaf) | 10.29 | 36% |
| memo hit — success | 0.96 | 3% |
| **memo hit — failure** | **6.64** | **23%** |
| memo miss — `Str` | 0 | — |
| memo miss — `Re` | 1.07 | 4% |
| memo miss — `Sequence` | 2.96 | 10% |
| memo miss — `Alternative` | 2.14 | 7% |
| memo miss — `Repetition` | 2.21 | 8% |
| memo miss — `Named` | 2.57 | 9% |
| **total** | **28.86** | |

The alternative-retry dispatches (a branch dispatched from an
`Alternative` frame's next-branch transition) are **13.68/step**: 6.64
memo-hit failures (the value alternative's dead tail after the in-flight
branch fails at the boundary), 4.11 direct terminals (the `ws`
alternative's four class branches at the boundary), 1.39 `Named`, 1.07
`Re`, 0.46 `Sequence`. The trie walk visits 7.86 nodes/step, **all**
resolved by the completion certificate (0 probe parses); 18 of 28 steps
use the ASCII root filter, 10 the string-quote `MustContain` filter.

### 1.2 The phase split (ns/step; 12 timer pairs per step — the timers
inflate the total to 1,720 from the uninstrumented 1,083, so read the
shares, not the absolute values)

| phase | what it covers | ns/step |
|---|---|---|
| `parse` | the frontier machine (`parse_mask_frontier`) | 705 |
| `ctor_new` | `new_session_step_parser` (a 2,560-byte `PortableParser`) | 132 |
| `into_cache` | `into_session_parts`: move the tables out, drop the rest | 130 |
| `wzero` + `wcopy` | `mask_scratch` resize + `encode_wire` copy-out | 63 + 79 |
| `walk` | the quotient-trie walk | 69 |
| `setup` | LCP, `seal_tail`, arena | 56 |
| `retain` | `retain_prefix_successes` | 47 |
| `into_probe` | `take_probe_state` (box free) | 28 |
| `ctor_cfg` | config calls + `set_probe_state` (box alloc) | 23 |
| `into_text` | `last_text` | 17 |

These are the PRE-change phases (the bound's baseline). The same
instrumentation after the change is not comparable — twelve timer pairs
plus the counter thread-locals per step swamp a 100 ns delta — so the
landed effect is stated in exact dispatch counts (§4) and in the
uninstrumented A/B (§3).

Isolated micro-benchmarks (the same build): the **full parser cycle**
(ctor + config + probe + into) is **229 ns**; `size_of::<PortableParser>()
= 2,560 bytes` (a 2,560-byte memcpy is 27 ns); **13 `Arc` clone+drop
pairs = 134 ns** (a same-`Arc` serial chain — an upper bound: the real
ctor touches 13 *different* `Arc`s, which pipeline); `Box<ProbeState>`
alloc+free 18 ns.

### 1.3 The floor of each lever (computed before building)

| lever | evidence | floor | built? |
|---|---|---|---|
| **(a) verified-definitive alternative-tail skip** | 6.64 hit-fail + 4.11 direct retry dispatches/step × ~15–20 ns/dispatch | **~100–130 ns/step** | **yes** |
| **(b) per-step parser reuse** | the cycle is 229 ns; full reuse needs a `PortableParser` stored in the session that borrows the session's `&mut AstArena` (aliasing: not expressible in safe Rust) and a 2.5 KB/template redesign | **229 ns** (not reachable); the reachable slice is the borrowed-table move + the probe box | partially: the tables move (~10–20 ns, measured) + the probe box (18 ns) |
| **(c) the wire buffer filled in place** | `wzero` 63 + `wcopy` 79 ns: the words are zeroed in a scratch and copied out; the returned/caller buffer *is* the word store | **~40 ns at 32k (4 KB), ~250 ns at 128k (16 KB)** | **yes** |
| (d) a merged character-class-alternative leaf (the `ws` body `[ \t\n\r]` is an `Alternative` of four class `Re`s: 2.57 evals/step × 6 dispatches) | would turn 5 dispatches into 1 per `ws` eval, ~10 dispatches/step | **~110–150 ns/step** | **no** — the `ws` branches are `terminal_direct` through **three different** probe-mark paths (`probe_fixed::start_set`, `CharacterPattern`, `CharRanges`), and the merged leaf must reproduce each branch's mark exactly; left as the next exact lever |

With (a) + (c) + the reachable slice of (b): **the floor on this host
is ~0.90 µs at 32k**; the measured result is **1.00 µs** (the gap is the
timer-approximate ceiling of (a): memo-hit dispatches turned out cheaper
than the 15–20 ns estimate — ~10 ns each — and the moved tables saved
less than the same-`Arc` micro-benchmark suggested). Reaching **0.8 µs**
needs (d) (~0.11 µs) plus a parser-reuse design (~0.2 µs, unsafe or a
`PortableParser` refactor).

## 2. What landed

### 2.1 The verified-definitive alternative-tail skip
(`portable/parser/mask_frontier.rs`)

An `Alternative` frame now carries `dead_from`: the smallest branch
index whose whole suffix is **verified definitively dead** at the
frame's start position (`n` = the branch count = the empty suffix,
which only ever shrinks). A new `MErr::DeadFail` outcome class carries
"this failure observed no EOF observation" through the machine: the
memo lane returns it for a retained-persistent failure hit (rs#988's
exact marker), the direct-terminal lane for a leaf whose `eof_events`
did not move, and `machine_finish` recomputes it at every combinator
from the same `eof_now == eof_entry` test that decides the
retained-persistent insert. When a branch fails as `DeadFail` and the
suffix after it is already dead, `dead_from` drops by one; once the
next branch index reaches `dead_from` the alternative fails without
dispatching the tail — and the verdict is **mirrored into the persisted
snapshot** (`snap_buf` at the frame's depth, atom/start-guarded), so the
next extending step skips the tail with no re-verification.

**Why it is exact.** A definitive failure is a function of the bytes
strictly below the input end: its derivation recorded no EOF
observation, so no appended byte can change it (the rs#988 retention
argument). The frontier is reused only for a prefix that extends the
previous one (`SessionOracle::fill_mask_words`'s `extends`, and the
frontier's `at_len`), so those bytes are unchanged and the dead suffix
stays dead; a divergent prefix (rewind, branch switch) drops the
frontier and with it the verdict. Skipping the tail is invisible:

- no probe observation: every `ProbeState` mutation bumps `eof_events`
  (`mark_eof_*`) except `mark_complete_ascii`/`mark_complete_byte`,
  which are always preceded by an EOF observation in the same leaf
  (`parse_str`'s `mark_eof_byte`, `parse_re`'s `mark_eof_set` /
  `mark_eof_char_pattern` / `mark_eof_ranges`, `parse_repetition_bulk`'s
  explicit bump, `parse_named_string_span`'s `mark_eof_byte`) — so a
  derivation with an unchanged `eof_events` changed nothing in the probe;
- no memo write: a memo-lane definitive failure hit writes nothing (a
  `machine_finish` re-insert of the same key/value is idempotent); the
  direct-terminal lane writes no memo entry at all;
- no read of `max_end_pos` after the prefix parse (`fill_mask_words`
  never reads it; only the walker's probe parses do, and they do not run
  the machine).

### 2.2 The wire buffer filled in place (`constrain.rs`)

`mask_for_wire` and `mask_for_wire_into` fill the (little-endian) wire
buffer itself as the word store: a single zeroing pass over the returned
`Vec<u8>` / the caller's `&mut [u8]` and no copy-out (`encode_wire` only
survives on the unaligned / big-endian fallback). The cast is guarded by
a `4`-byte alignment check (`std::mem::align_of::<u32>()`), so the
unsafe read of the buffer as `[u32]` is sound. The returned `Vec` keeps
its `+1` spare capacity byte (the C ABI's NUL terminator).

### 2.3 The session tables moved, not cloned (`portable/parser/mod.rs`, `constrain.rs`)

`SessionTables` now carries the grammar's five per-atom analysis tables
and the three diagnostics sentinels as well as the four probe tables.
The session builds them once at open time
(`SessionTables::from_analysis`) and **moves** them into each per-step
parser (`new_session_step_parser(.., facts, tables)`) and back out
(`into_session_parts` destructures the consumed parser — a move, no
`mem::take` default allocation), so a step pays no `Arc` clone/drop for
tables that never change within a session. The diagnostics sentinels are
restored only when a parse materialized a failure surface
(`reset_diagnostics`, three `Arc::ptr_eq` on the session path).

### 2.4 The reusable probe box (`portable/parser/mod.rs`, `constrain.rs`)

`set_probe_state_boxed` / `take_probe_state_boxed`: the session keeps
one `Box<ProbeState>` for its lifetime and rewrites it per step instead
of allocating and freeing one per step.

### What did not move
`retain` (29–47 ns), `walk` (69 ns), `setup` (56 ns): each is
already ≤ 70 ns with no exact lever below ~30 ns. The per-step parser
construction + drop (measured cycle 229 ns) is bounded at 229 ns: see
§1.3 (b).

## 3. Numbers

Host: shared macOS, 10 cores, load average **40–320** across the A/B
(the in-crate medians quantize to 41.67 ns; `PARG1079_PASSES` 200 at 32k
/ 60 at 128k per invocation). Baseline = origin/main `e1d4943` (v1.8.26,
pristine worktree build), candidate = this branch; both `--release`,
`lto = false`, `codegen-units = 16`.

**In-crate Rust core** (`perf_mask_step_medians`, alternating baseline /
candidate test binaries, seven invocations per side, ns/token):

| vocab | baseline runs | candidate runs | medians | speedup |
|---|---|---|---|---|
| 32k | 1125, 1083, 1125, 1250, 1125, 1084, 1166 | 1125, 958, 1000, 1000, 1000, 1042, 1000 | 1125 → **1000** | **1.13×** |
| 128k | 1417, 1417, 1458, 1500, 1375, 1500, 1417 | 1166, 1334, 1125, 1125, 1375, 1125, 1166 | 1417 → **1166** | **1.22×** |

The 128k gain is larger because the wire-in-place lever scales with the
mask width (a 16 KB copy-out removed, against 4 KB at 32k); the tail skip
and the tables move are width-independent.

**Same-process C-ABI A/B** (`ab1079b.py`: two cdylibs in one process,
argtypes bound once, leg order alternating, the wire asserted
byte-identical at every step of every leg):

| cell | baseline (µs/token) | candidate (µs/token) | speedup |
|---|---|---|---|
| 32k `mask_step_into` wall, 9 legs | 3.58 | **3.58** | 1.00× |
| 32k `mask_step_into` wall, 21 legs | 3.44 | **3.40** | 1.01× |
| 32k `mask_step_into` wall, 21-leg minimum | 3.21 | **3.08** | 1.04× |
| 32k `mask_step_into` CPU, 21 legs | 3.12 | **3.08** | 1.01× |
| 32k `mask_step_into` all-step median, 9 legs | 3.85 | **3.42** | 1.13× |
| 128k `mask_step_into` wall, 9 legs | 5.98 | **4.69** | **1.28×** |
| 128k `mask_step_into` CPU, 9 legs | 5.62 | **4.42** | **1.27×** |
| 32k `mask_step` (allocating ABI) wall, 5 legs | 4.25 | **4.23** | 1.00× |

The 32k cell carries ~2.3 µs of Python/ctypes per call (the `parsanol_ctx`
round trip, receipted in rs#1040), so a ~0.1 µs engine delta is inside
its noise band on this host; the in-crate row above is the resolving
measurement, and the 128k cell (where the engine share is larger) shows
the same 1.2–1.3× as the core.

**Official `constrained_decode_bench.py` parsanol cell** (installed
binding 1.5.28, `PARSANOL_CDYLIB` per side, three interleaved runs per
side per round, two rounds; the host sat at load 230–320, so the outliers
are host preemption):

| vocab | baseline runs | candidate runs | medians |
|---|---|---|---|
| 32k | 5.29, 5.58, 4.25, 4.83, 11.50, 4.54 | 4.75, 4.33, 4.46, 4.67, 5.29, 5.17 | 5.06 → **4.71** |
| 128k | 7.83, 7.25, 11.79, 19.42, 7.58, 9.00 | 6.17, 6.79, 7.17, 6.58, 16.17, 6.17 | 8.42 → **6.98** |


## 4. Exactness gates

- Wire identity: zero byte differences across every A/B leg × 28 steps
  × both vocab sizes, in both the `mask_step_into` and `mask_step`
  cells, and in the official bench runs.
- New differential pin **`the_alternative_tail_skip_matches_the_stateless_wire`**:
  the 40-step JSON trajectory, the escape / `\uXXXX` / non-ASCII
  vocabulary and rewinds/branch switches: the emitted wire equals both
  the stateless oracle's and the recursive walker's at every step, the
  trajectory actually skips verified-definitive tails
  (`frontier.tail_skips` grows on the alternative-rich steps; the first
  skip is at input length 2, where the value alternative's `false` and
  `null` branches mismatch the first `"` — dead_from ratchets 5 → 1 as
  the branches become definitive), and every replay after a divergent
  prefix agrees.
- `the_frontier_resume_matches_the_recursive_walker` now also asserts
  `frontier.tail_skips > 0`.
- Every existing differential pin (session vs stateless, the frontier
  resume across rewinds and branches, the root-indexed wire, the
  generation walk, quotient trie, fixed-regex frontier, completion
  certificate, partial resume, definitive-failure retention, ordered
  choice, lookahead control) unchanged and green; `mask_ffi` green.
- The dispatch counts after the skip: 28.86 → 23.11/step; memo-hit
  failures 6.64 → 0.89/step.

## 5. Gates

- `cargo test --release -p parsanol --lib`: **796 passed**, 0 failed,
  1 ignored (the opt-in perf harness).
- `cargo test --release -p parsanol --test mask_ffi`: 6 passed.
- `limited-cargo test -p parsanol --lib`: **796 passed**, 0 failed,
  1 ignored (867 s under host load 260–330).
- `cargo fmt --all -- --check`: green.
- `cargo clippy -p parsanol --all-targets -- -D warnings`: green, and
  green with `--no-default-features`, `--features logging`,
  `--features wasm`.
- `cargo check -p parsanol --no-default-features --features wasm`:
  green. `cargo doc --no-deps`: green.
- No public API change: all additions are `pub(crate)`/private
  (`SessionTables` fields, `SessionTables::from_analysis` /
  `reset_diagnostics`, `PortableParser::into_session_parts`,
  `set_probe_state_boxed` / `take_probe_state_boxed`, `MErr::DeadFail`,
  `FrameKind::Alt.dead_from`, `frontier.tail_skips`, the private
  `SessionOracle::probe_box` field); no new dependencies.

## 6. Status against rs#1079

- **Rust core: 32k 1.00 µs/token.** The 32k ≤ 0.8 µs target is **not**
  reached; the bound (§1.3) puts the floor of the landed levers at
  ~0.90 µs and names the next two exact levers (the merged
  char-class-alternative leaf, ~0.11–0.15 µs; a per-step-parser reuse
  design, ~0.2 µs, which needs unsafe or a `PortableParser` refactor).
- **The same-process C-ABI `mask_step_into` cell at 32k: 3.44 → 3.40
  µs** (21-leg medians; the 21-leg minimum 3.21 → 3.08; the 9-leg
  all-step median 3.85 → 3.42); ~2.3 µs of it is the ctypes round trip,
  the engine core is 1.0 µs. The cell's ≤ 2.5 µs target is **not**
  reachable by engine work on this host: the harness constant alone is
  2.3 µs. At 128k the cell resolves the win: 5.98 → 4.69 µs (1.28×).
- **A pre-existing bug found while pinning** (not this increment's): the
  stateless `TokenOracle::extends` recovery path panics on a char
  boundary (`&self.input[pos..]` in `parse_re`, `portable/parser/mod.rs`)
  when a token starts with a non-ASCII character (`é"`, `中"`, `😀"`) —
  reproducible on pristine main (`the_root_indexed_walk_matches_the_stateless_wire`
  shows 69 worker-thread panics on both the baseline and candidate
  builds). Recorded here for a separate issue.

## Status

Branch `perf/mask-residual-diet` (worktree `rs-1079-residual`), based on
origin/main `e1d4943` (v1.8.26). Changed files:
`parsanol/src/constrain.rs`,
`parsanol/src/portable/parser/mask_frontier.rs`,
`parsanol/src/portable/parser/mod.rs`, `docs/BENCHMARKS.md`, this
receipt.
