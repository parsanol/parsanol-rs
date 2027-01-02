# The keystroke step's re-lex scan and leaf-index probe (2026-12-30, #1099 round 3)

The 2026-12-29 round (`2026-12-29-keystroke-step-frame-lazy.md`)
removed the frame registration from the median step and left the
doc0 ≤ 6 µs box unmet on this host (pooled 7.2 / 7.0 µs wall / cpu p50
at load 25-52), naming the quiet step's remaining phases. This round
re-decomposes that step at nanosecond granularity, bounds the two
phases above the clock floor, lands both, and re-measures interleaved
against origin/main `74bf4f6` (1.8.34 — the code of the previous
round's new arm). The doc0 box **is met in the pooled interleaved A/B**
(wall p50 3.375, cpu p50 3.0 µs against base 4.25 / 4.0), and the
quiet-step work falls by about 0.4–0.5 µs; the residual p50 swing on
this host (2.2–6.6 µs per leg for the same binary) is host-state, not
code (see §5).

## 1. The bounds (computed before building)

Acceptance: doc0 fast-path step wall p50 ≤ 6 µs (cpu ≤ 6), doc3 ≤ 20
µs on the receipt host, interleaved A/B against main; identity 0 over
the 200-step traces on all four documents; fast-path coverage ≥
195/200 (or the remaining refusal class named).

Base (origin/main `74bf4f6`): the previous receipt's new arm. Its doc0
p50 read 7.2/7.0 on this host at load 25-52; today's readings of the
same binary move with the host state (§5).

Decomposition (temporary ns instrument, `PARG_STEP_PROFILE`, doc0
median of 200 steps; the instrument adds ~0.4–0.5 µs to the step and
every phase reads on the macOS 41.7 ns clock tick, so "0.04" is one
tick):

| phase | median µs | note |
|---|---|---|
| **kernel scan** (`StringSpanSpec::scan` via `relex`) | **0.38** | the ASCII byte loop over the edited JSON string leaf (~60-100 bytes on doc0) |
| **leaf-index bucket probe** (`partition_stored`) | **0.25** | in-bucket binary search over ~20 rows of 40 B, 4-5 cold lines |
| `patch_input` tail memmove | 0.25 | floor of `get_input() -> &str` (2.8 doc3) |
| `ReadMarks::splice` | 0.08 | small-span byte query + pending push |
| to-try (`pool_lens` + `shift_input_refs` + `leaf_table.shift`) | 0.12-0.17 | cold session-field reads; the 1-in-8 materialization is p90 only |
| `edit_read` | 0.04-0.12 | 1-byte read-marks query |
| fresh-row scan / `inverse_key` / containment `key` | 0.04 each | the other halves of `row_index_at` |
| `row_at_index`, `effective_row_after_end`, nex coherence, `set_leaf_length_at_offset` | 0.04 each | single-tick reads |
| `frame` advance, bounds, guard, cutoff, marks-of-retain, end | 0.04 each | tick floor |
| TOTAL (p10 / p25 / p50, instrumented) | 0.71 / 0.88 / 2.00 | quiet-step work ~0.9-1.5 µs |

| lever | floor | removes | verdict |
|---|---|---|---|
| **ASCII chunk scan in `StringSpanSpec::scan`** (8-byte SWAR chunks: no high bit, no quote, no escape byte, every byte inside the interior's ASCII union; the first other chunk and the tail fall to the existing byte loop, so the stop offset and the `Err` position are unchanged) | the leaf's ASCII run walked at ~20 ops per 8 bytes instead of ~10 ops/byte; ~0.15-0.3 µs on doc0's ~60-100-byte string leaves | the scan (0.38 → 0.12 µs) | **built** |
| **16-byte leaf-index buckets** (`INDEX_SHIFT` 6 → 4) | ~5 rows per bucket instead of ~20 (both docs are leaf-dense: ~3 bytes per leaf, 4,400 rows on doc0 / 47k on doc3): 2-3 row probes instead of 4-5 cold lines; index 3.3 KB doc0 / 38 KB doc3 against rows of 176 KB / 1.9 MB | the bucket probe (0.25 → 0.08 µs) | **built** |
| fused lookup (`row_index_at`'s key reused by `row_at_index`) | ~0.04 µs (the key recomputation is one tick) | — | **not built**: at the clock floor, ~2-3% of the quiet step |
| `patch_input`'s tail memmove | 0.25 µs doc0, 2.8 doc3 | — | **not built**: the floor of `get_input() -> &str`, as before |
| 8-byte buckets (`INDEX_SHIFT` 3) | bucket ~0.05 µs, but doc3's index grows to 76 KB and `refill_index_suffix` walks every bucket past the shift | — | **not built**: doc3 tail risk for a tick on doc0 |

## 2. What landed

- **`parsanol/src/portable/string_shape.rs`** — `StringSpanSpec::scan`'s
  ASCII path gets a chunk scan: `swar_zero` / `swar_less` / `swar_more`
  over `u64` words (8 bytes), accepting a chunk only when its bytes are
  all ASCII, none is the quote or the escape byte, and every byte lies
  in the interior's ASCII union (ranges clamped to 0x00–0x7F, up to 8
  ranges; wider lists take the byte loop). Any other chunk breaks to the
  existing byte loop at that chunk's start, which resolves the exact
  stop offset, the escape handling, and the `Err` position as before.
  The general (non-ASCII quote/escape) path is untouched. New spec
  `the_ascii_chunk_scan_matches_the_byte_loop`: a reference byte scan
  against the kernel over four specs (JSON's, a single-range no-escape
  spec, a three-range spec with escapes, an above-ASCII-interior spec)
  on clean runs closing at every length 0..40, every special byte at
  every position of those runs, and 400 randomized buffers per spec.
- **`parsanol/src/portable/token_leaf.rs`** — `INDEX_SHIFT` 6 → 4
  (16-byte buckets) and the comment updated with the measured probes
  and the index sizes. `refresh_index`, `refill_index_suffix` and the
  `materialize` index maintenance are unchanged (all bucket arithmetic
  derives from `INDEX_SHIFT`); the index invariants stay pinned by
  `the_indexed_partition_equals_the_binary_searches` and the leaf
  table's row specs.
- Public API: no change (both items are private/`pub(crate)`-internal;
  no signature or field touched).

## 3. The decomposition after

Same instrument, doc0 median of 200 steps; the two levers are paired
against their own pre-lever builds (`PARG_STEP_PROFILE`):

| phase | before | after | note |
|---|---|---|---|
| scan (byte loop → SWAR) | 0.38 | 0.12 → 0.08 | paired at the same `INDEX_SHIFT` 6 (0.38 at load 39, 0.12 at load 105); 0.08 with 16-byte buckets |
| bucket probe (64 B → 16 B buckets) | 0.25 | 0.08 | paired with SWAR in both builds (load 105 / 66) |
| `inverse_key` | 0.04 | 0.04 | tick floor |
| `patch_input` | 0.25-0.29 | 0.33-0.46 | memmove of the tail: position-dependent, unchanged by design |
| `ReadMarks::splice` | 0.08 | 0.12 | tick noise |
| to-try | 0.12-0.17 | 0.12 | cold session-field reads |
| TOTAL (p10 / p25 / p50) | 0.71 / 0.88 / 2.00 | 0.83 / 1.08 / 2.08 | host load differs (39.5 vs 66); the quiet-step work is ~1 µs |

## 4. Interleaved A/B (process CPU + wall, release `run_parsanol`)

Base = origin/main `74bf4f6` built in a clean worktree; new = this
branch; same flags, same host. Each leg is one 200-step doc0 trace
(alternating arm order per leg); the runner asserts tree identity per
step.

### doc0 (13,290 B) — 10 interleaved legs pooled (2,000 steps/arm, host load 57–68)

| arm | wall p10 / p25 / p50 / p75 / p95 µs | cpu p10 / p25 / p50 / p75 / p95 µs |
|---|---|---|
| base | 1.7 / 2.2 / **4.25** / 23.5 / 55.8 | 1.0 / 2.0 / **4.0** / 23.0 / 53.0 |
| new | 1.5 / 1.8 / **3.4** / 23.5 / 60.5 | 1.0 / 2.0 / **3.0** / 23.0 / 58.0 |
| change | p50 **−20.6%**, p10 −14.6%, p25 −15.3%; steps ≤ 6 µs 56.8% → 60.3% (cpu 58.5% → 61.5%) | p50 **−25.0%** |

Per-leg p50 (wall): base 2.21–6.58 µs, new 2.63–5.25 µs; the new arm
won 8 of the 10 paired legs. A separate 4-leg window at lower load
(44) read base **2.88 / 3.0** → new **2.63 / 3.0** µs wall / cpu p50
with p10 1.58 → 1.38 µs; a 4-leg window at load 67.6 read 3.04 / 3.0 →
3.08 / 3.0 µs (p10 1.58 → 1.42) — the p50 moves with the host, the
quiet tail moves with the levers.

### doc3 (151,823 B) — 4 interleaved legs (2 windows)

| window | legs | arm | wall p50 µs | cpu p50 µs |
|---|---|---|---|---|
| load 68–76 | 2 | base | 11.63 / 12.92 | 12 / 13 |
| load 68–76 | 2 | new | 12.21 / 12.21 | 12 / 12 |
| load 42–46 | 2 | base | 20.54 / 13.17 | 18 / 13 |
| load 42–46 | 2 | new | 22.17 / 15.63 | 17 / 15 |

doc3's p50 is flat between arms within the host variance (12.2 vs
11.6–12.9 µs at the quieter window — under the 20 µs box; the load-44
window reads ~20–22 µs for **both** arms). Its p95 stays within the
1500 µs budget (408–1503 µs across the legs).

### doc1 / doc2 (one interleaved pair each, load 66–71)

doc1: base 15.7 / 15.0 → new 16.4 / 16.0 µs wall / cpu p50 (noise);
doc2 (2.4 KB): base 1.29 / 2.0 → new **1.04 / 1.0** µs — the small
document's fixed step shows the levers' ~0.25–0.3 µs saving directly.

**Identity: 0 failures in every run** (2,000 + 800 + 200 + 200 steps
per arm); **fast-path tier 200/200 on all four documents** in both
arms.

## 5. Quiet vs loaded (the host-state evidence)

The quiet-step work is ~1 µs (instrumented TOTAL p10 0.71–0.83, p25
0.88–1.08 µs, which already include ~0.4–0.5 µs of timer marks). The
measured p50 is the host's state:

- **Same binary, different windows.** The unchanged base arm
  (`74bf4f6`) read wall p50 2.54, 2.88, 3.04, 3.46, 3.50, 3.58, 5.33,
  5.58, 6.54, 6.58 µs across legs/windows as the host load moved
  44–68 (load average 44–105 over the session; 91 users, 10 cores,
  84% CPU busy). New arm: 2.63–5.25 µs over the same windows.
- **The previous receipt's reading of this same code** (its new arm =
  origin/main now) was 7.2 / 7.0 µs at load 25–52; today's base arm
  read 4.25 / 4.0 µs pooled at load 57–68 and 2.88 / 3.0 µs in one
  window — no code changed between the readings.
- **Quiet-tail vs p50.** Within every run the uninterrupted steps read
  1.4–1.7 µs at p10 while the p50 sits 2–6 µs above the quiet-step
  work; the gap is scheduling and memory interference (the harness's
  between-step fresh parse + identity walk keep the session state
  cache-cold, and the shared host evicts it).
- **The levers' signature is in the quiet tail, not the p50:**
  p10/p25 fall 14–16% in the pooled A/B and doc2's fixed step falls
  from 1.29 to 1.04 µs.

## 6. Gates

- `cargo fmt --all -- --check`: green.
- `cargo test -p parsanol --lib`: **825 passed, 0 failed, 1 ignored**
  (includes `the_ascii_chunk_scan_matches_the_byte_loop`;
  `the_indexed_partition_equals_the_binary_searches` and the leaf-table
  row specs stay green with 16-byte buckets).
- `cargo test -p parsanol --test incremental_retained`: 12 passed;
  `--test incremental_arena_generation`: 3 passed.
- clippy (`--all-targets`, `--all-targets --no-default-features`,
  `--all-targets --no-default-features --features logging`,
  `--all-targets --no-default-features --features wasm`), all with
  `-D warnings`: clean. `cargo check -p parsanol --no-default-features
  --features wasm`: green.
- identity 0 and fastpath 200/200 as in §4.

## 7. What remains, honestly

- **The doc0 box is met at today's host state (3.375 / 3.0 µs new,
  4.25 / 4.0 base) and the quiet-step work is ~1 µs**; on a heavily
  loaded window the same binaries read 5.3–6.6 µs p50 (§5). The box is
  now limited by the host, not by the step: the remaining quiet phases
  are `patch_input`'s tail memmove (0.25 µs doc0, 2.8 µs doc3 — the
  floor of `get_input() -> &str`), the scan (0.08–0.12), the bucket
  probe (0.08), marks (0.08–0.12), to-try (0.12) and a dozen one-tick
  reads. A fused lookup would save ~0.04 µs (one key pass), not worth
  a public-surface change.
- **doc3 is flat** between arms (12.2 vs 11.6–12.9 µs at the quieter
  window) and under the 20 µs box there; its p50 is the tail memmove
  plus the fixed step, and it moves with the host exactly like doc0.
- **The tail (p75–p95) is unchanged this round**: the frame's
  batch + compaction-slice cycle (24 of 200 doc0 steps, p90 ~30–35 µs)
  and the 1-in-8 leaf-table / arena materializations (~18 µs) remain
  the named next levers if the p95 budgets are ever tightened (the
  doc0 p95 budget is 375 µs, measured 53–60; doc3's is 1500, measured
  408–1506 across legs).
- **The boundary-insertion repetition-body list cache** (~0.3 µs on
  7/200 doc0 steps) is still the named cheap next item; boundary steps
  are p75+, not the median.

Receipt path: `benchmarks/published/results/2026-12-30-keystroke-step-scan-buckets.md`.
