# The EXPRESS/SRL VM memo: success-only outcomes, the adaptive rule gate, and the table diet (rs#1134)

The three EXPRESS/SRL long-forms (`mathematical_functions_schema`,
`aic_machining_feature`, `machining_feature_schema`) carried 14.3 s of
the VM's 32.2 s over the 136-file SRL corpus at 1.8.31, at 0.71-0.74x
the walker, and the VM arena was 1.82x the walker's. This round
profiles the VM's loss on those files, bounds each lever first, and
lands the three whose floor is below the wall: **success-only
memoization** (the failure memo was 93% of a saturated table and
evicted the successes that hit), the **adaptive per-rule memo gate**
(a rule whose lookups keep missing stops being probed), and the **memo
table diet** (packed u64 key, 32-byte entry, quarter-input pre-size).

Host: Apple M-series, macOS 14 (Darwin 23.1.0), shared host (load 15-125
throughout: every counter below is load-free, every timing is from
interleaved runs). Corpus: the 136 `<schema>/<schema>.exp` files
(8,913,141 B) under `iso-10303/schemas/resources`. Harness:
`examples/vm_profile.rs` + `examples/vm_bench.rs` (expressir-rs
`15ff7e4` + its embedded EXPRESS grammar, `[patch.crates-io]` pinned
to the engine under test) and the benchmark runner's `measure` /
`memo_probe` on the JSON corpus. Binaries: base = origin/main
`f833626` (1.8.32), after = `perf/express-vm-memo-1134`.

## 1. The profile (before, 1.8.32)

Opcode counts use `BytecodeVM::enable_profiling()` (the rs#100
histogram plus the new rs#1134 memo counters).

| file | B | packrat | VM | instructions | Call | Choice | BuildRep | BuildHash |
|---|---|---|---|---|---|---|---|---|
| mathematical_functions_schema | 637,453 | 2.281 s | 3.108 s | 53.09 M | 14.57 M (27.4%) | 9.62 M (18.1%) | 3.98 M | 2.94 M |
| aic_machining_feature | 619,927 | 1.764 s | 1.813 s | 35.36 M | 8.93 M (25.3%) | 6.93 M (19.6%) | 2.56 M | 1.60 M |
| machining_feature_schema | 614,957 | 1.606 s | 1.823 s | 35.35 M | 8.95 M (25.3%) | 6.91 M (19.6%) | 2.57 M | 1.61 M |

(profile timings from one loaded run; the ratio is what matters and it
matches the issue's 0.7x.)

Memo (math; aic/mach identical in shape):

- lookups 14.57 M: hits 875,172 success + 114,362 failure; misses 13.58 M
- stores 131,328 success + 1,868,672 failure; **skipped 11,576,962**
- `max_entries = final_entries = 2,000,000` — the `MEMO_MAX` cap, hit
  after ~2 M stores; from there every miss re-runs the body and throws
  the outcome away.
- failure entries were **93% of the table** and were essentially never
  read: 1.87 M failure stores produced 114 k failure hits.

Arena (`memory_usage()`):

| file | packrat | VM | VM array pool | packrat array pool | VM hash pool | packrat hash pool |
|---|---|---|---|---|---|---|
| math | 98 MB | 428 MB | 12,129,573 | 2,886,948 | 2,937,243 | 365,535 |
| aic | 101 MB | 208 MB | 6,682,848 | 2,934,658 | 1,600,309 | 317,415 |
| mach | 100 MB | 207 MB | 6,650,903 | 2,917,420 | 1,611,730 | 318,900 |

The 1.8x arena ratio was not the memo entries themselves (the memo is
not part of `memory_usage()`): it was the **re-execution** caused by
the saturated memo — every re-run rule body writes fresh `BuildSeq` /
`BuildRep` / `BuildHash` pool entries into the append-only arena.

### 1.1 Where the memo loses

With the failure store disabled (env probe, before the fix):

- 68% of calls on math (61% on aic/mach) target rules with **zero**
  hits over the whole parse: every lookup misses and the body re-runs
  anyway — pure probe + store cost.
- The hot rule is the trivia repetition (`Repetition{atom:10}`, the
  `spaces` rule, 161 static call sites): 3.23 M calls, **3.18 M hits
  (98.4%)**. It is acyclic.
- Call-graph cycles ("re-entrant rules" in the classic static sense):
  104 of 3,094 rule entries; 595 k dynamic calls (5.6%) on math, 533 k
  (8.5%) on aic, 527 k (8.3%) on mach — and **zero hits**.
- Failure entries: 1.87 M stored, 114 k hits (0.06 hits/entry).

## 2. Bound-first

| lever | floor (from the profile) | verdict |
|---|---|---|
| L1 failure-memo removal (success-only memo) | probe: VM 3.11 → 1.21 s (math), 1.81 → 0.73 s (aic); arena 428 → 93 MB; failure stores 1.87 M → 0; the 11.58 M skipped stores → 0; success hits 875 k → 3.20 M; hash pool 2.94 M → 376 k (matches walker) | **built** |
| L2 classic "re-entrant (cyclic) rules only" memo | drops 94% of memoized calls and **100% of the hits** (the 104 cyclic rule entries carry 0 hits; the hot 161-site rule is acyclic) → predicted >2x regression | **rejected** (nothing built) |
| L3 adaptive per-rule gate (retire a rule after 256 consecutive no-hit lookups) | after L1, 61-69% of lookups are zero-hit-rule probes; lookups 10.71 M → 3.40 M (math), 6.30 M → 1.99 M (aic), 6.32 M → 2.00 M (mach); stores 391 k → 81 k; 439/375/375 rules gated; zero-hit share 61-69% → 3.6-5.0% | **built** |
| L4 packed u64 key + 32-byte success-only entry | 48 → 32 B/slot (-33% table); not in `memory_usage()`, cache/RSS only | **built** |
| L5 memo pre-size 2×input → input/4 | after L1-L3 the table stored 0.10-0.21 entries/byte (JSON docs, EXPRESS) but was pre-sized at 2/byte: 2^21 buckets = 67 MB for 81 k entries (math); quarter-input = 229,376 capacity (~7 MB); JSON docs all fit without growth (2,092 / 25,245 / 313 / 14,521 entries) | **built** |
| L6 arena layout / pool slots (50x ask) | after L1-L3 the VM arena is 0.91x the walker's on the three files (273 vs 301 MB; math 93 vs 98 MB). The 21 KB fixture: walker 2,144,800 B (102x), VM 3,222,536 B (153x); the array pool is 168,224 × 16 B = 2.7 MB (84% of it). Even halving the slot size or matching the walker's write count leaves ~70-95x; reaching 50x needs a pool-slot redesign (16 B `AstNode` slots at ~6 entries/input byte) | **not built** (recorded) |

## 3. The changes

`parsanol/src/portable/bytecode/vm.rs`:

1. **Success-only memo.** `MemoEntry` is `{ end_pos: u32, value: AstNode }`
   (24 B, down from `{ bool, usize, Option<AstNode> }`); the failed-rule
   store in `backtrack()` is gone, and with it the
   `PARSANOL_VM_NO_FAIL_MEMO` probe that read the environment on every
   failed Return frame.
2. **Adaptive per-rule gate** (`memo_gate: Vec<u16>`, `MEMO_GATE_MISSES
   = 256`, `MEMO_GATE_OFF = u16::MAX`): a rule counts consecutive
   no-hit lookups; a hit resets it; 256 in a row retires the rule for
   the rest of the parse (lookups and stores both skip). The gate is
   per-parse state and memoization is a pure optimization, so results
   never change.
3. **Memo key packing**: `memo_key(rule_pc, pos) = (rule_pc << 32) | pos`
   as a `u64` key (one-word hash). The memo is disabled above 4 GiB
   inputs (`memo_pos_fits`), where the position would not fit.
4. **Pre-size**: `(input.len() / 4).clamp(64, MEMO_MAX)` (was
   `input.len() * 2`), matched to the measured post-fix entry density.
5. **Profiling API (additive)**: `enable_profiling()` now also arms
   `MemoStats` (`lookups`, `hits_success`, `misses`, `stores_success`,
   `stores_skipped`, `max_entries`, `final_entries`, `initial_capacity`,
   `gated_rules`) and the `#[doc(hidden)] RuleMemoStat` per-rule table,
   read via `memo_stats()` / `memo_per_rule()`.

Tests (`packrat_differential.rs`): `memo_key_packs_rule_pc_and_position`,
`vm_memo_gate_retires_a_never_hitting_rule`,
`vm_memo_successes_replay_and_keep_a_hitting_rule_live`,
`vm_memo_does_not_store_failures` — each pins the packrat-vs-VM tree
equality alongside the counters.

## 4. Interleaved A/B (release, LTO)

### 4.1 The three long-forms (`examples/vm_bench`, 3 rounds)

| round | arm | packrat | VM | VM speedup | struct_equal | arena (VM) |
|---|---|---|---|---|---|---|
| 1 | before | 8.67 s | 8.19 s | 1.06x | 3/3 | 844 MB |
| 1 | after | 6.91 s | **1.13 s** | **6.12x** | 3/3 | 273 MB |
| 2 | before | 7.59 s | 9.33 s | 0.81x | 3/3 | 844 MB |
| 2 | after | 8.67 s | **1.36 s** | **6.38x** | 3/3 | 273 MB |
| 3 | before | 10.27 s | 14.38 s | 0.71x | 3/3 | 844 MB |
| 3 | after | 27.37 s | **3.69 s** | **7.42x** | 3/3 | 273 MB |

Best-of: 8.19 → **1.13 s** (7.2x). Per-file best-of after: math
0.473 s (before 3.519), aic 0.278 s (2.152), mach 0.329 s (2.414) —
every file flips from 0.5-1.3x to 5-13x vs the walker. Arena: 844 →
**273 MB** (-68%; 0.91x the walker's 301 MB).

### 4.2 The full 136-file corpus (`examples/vm_bench`, 2 rounds)

| round | arm | packrat | VM | VM speedup | struct_equal | vm_failures | arena (VM) |
|---|---|---|---|---|---|---|---|
| 1 | before | 87.77 s | 64.00 s | 1.37x | 136/136 | 0 | 1731 MB |
| 1 | after | 64.05 s | **9.85 s** | **6.51x** | 136/136 | 0 | 1160 MB |
| 2 | before | 30.04 s | 30.39 s | 0.99x | 136/136 | 0 | 1731 MB |
| 2 | after | 107.97 s | **16.87 s** | **6.40x** | 136/136 | 0 | 1160 MB |

Best-of: 30.39 → **9.85 s** (3.1x); round-matched 6.5x and 1.8x
(the host load swings the packrat arm 3.6x between legs). Arena 1731 →
**1160 MB** (1.82x → 1.22x the walker's 952 MB); the three long-forms
are 844 → 273 MB and the remaining 133 files are unchanged (887 MB,
1.36x walker — intra-rule re-execution the walker's atom-level cache
avoids).

### 4.3 The JSON corpus (benchmark runner `measure file`, min-of-3, 2 rounds)

| doc | B | base VM ns (µs/B) | after VM ns (µs/B) |
|---|---|---|---|
| doc0 | 13,290 | 335,833 (0.0253) | **207,334 (0.0156)** |
| doc1 | 281,181 | 6,750,417 (0.0240) | **4,672,583 (0.0166)** |
| doc2 | 1,507 | 35,000 (0.0232) | **28,417 (0.0189)** |
| doc3 | 151,823 | 3,342,834 (0.0220) | **2,589,375 (0.0171)** |

No regression: every JSON doc is 19-38% faster (the memo is nearly
no-op on the JSON grammar — 92-1,723 hits per doc — so the failure
stores and the pre-size were pure cost there).

### 4.4 Resulting memo counters (after, from the profile probe)

- math: lookups 3,403,678 / hits 3,205,382 / misses 198,296 / stores
  81,070 / skipped 0 / max 81,070 / init_cap 229,376 / gated 439
- aic: lookups 1,994,626 / hits 1,785,455 / stores 64,763 / gated 375
- mach: lookups 2,003,408 / hits 1,793,712 / stores 65,027 / gated 375
- 21 KB `syntax.exp` fixture: lookups 406,386 → 227,282; gated 291
  (arena unchanged: 3,222,536 B = 153x; see L6)

## 5. Parity and gates

- `struct_equal` 136/136 on every vm_bench run (4 runs over the corpus
  + 6 over the three files); `vm_failures` 0. The comparator is
  `to_parslet_compatible`-normalized tree equality (the expressir-rs
  normalized wire); no failure on either engine.
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --all-targets -- -D warnings`, and with
  `--no-default-features`, `--features logging`, `--features wasm`:
  clean.
- `cargo check -p parsanol --no-default-features --features wasm`: clean.
- `cargo test -p parsanol --lib` (under `ulimit -v 6291456`): **822
  passed, 0 failed, 1 ignored** (includes the four new tests and the
  packrat-differential battery).
- `cargo test -p parsanol --test vm_rep_prefix --test lazy_repetition
  --test capture_retry --test dfa_loop_state_cap --test state_dsl_644`:
  all green.
- Public API: additive only (`MemoStats`, `memo_stats()`, doc-hidden
  `RuleMemoStat`/`memo_per_rule()`).

## 6. What remains

- **expressir-rs's own parse path is untouched.** `ParsedTree::parse`
  sets `StackDispatch::Worker`, which makes `vm_front_door` ineligible
  (`stack_dispatch == Auto` required), and the front-door backtrack
  budget (`len/64 + 16`) would sticky-off the VM on EXPRESS-rate
  backtracks anyway. The SRL parse (and its -0.4 s CPU acceptance gate)
  cannot move from an engine-only VM change until expressir adopts the
  VM path or the front-door eligibility/budget is revisited — the VM
  is now ~6.4x faster than the walker on the SRL corpus, so that
  adoption is now the productive next step.
- **Arena, 21 KB schema** (VM 3,222,536 B = 153x, walker 2,144,800 B
  = 102x, target 50x): the array pool's 16-byte `AstNode` slots are
  84% of the arena at ~6 entries per input byte; a pool-slot redesign
  (8-byte handle slots) or intra-rule memoization (to match the
  walker's write count) is the next lever.
- **Whole-corpus arena ratio** is 1.22x (was 1.82x): the remaining
  133 files keep the walker-independent 1.36x because rule-body
  sub-atoms are re-executed (the walker caches at atom granularity).
- `MEMO_MAX` (2 M) still silently caps the table; with the gate the
  observed max is 81 k entries, so it no longer binds on this corpus.
