# The constrained-decoding mask step: persistent session parser (rs#1168)

Status: **candidate build** (engine branch `perf/1168-persistent-parser`,
3 commits on top of the 1.8.39 release `86a8fb4`; binding branch built
against it via `tmp/engine`, not yet a release). On this candidate, the
official cell meets both boxes on the shared host (load 13–26):

- 32k: **0.88–0.96 µs/token** official script (median 0.92 across 5
  interleaved legs; one noisy leg 1.38), box ≤ 1.0.
- 128k: **1.08–1.25 µs/token** official script (median 1.19 across 4
  interleaved legs), box ≤ 1.3.

The published-wheel re-measure follows the 1.8.40 release (the binding
receipt will be updated with the published numbers).

Host: shared macOS arm64 (Apple M1 Max), load averages 13–26 during the
final runs (recorded per block); `benchmarks/published/constrained_decode_bench.py`
and `json-artifact.json` unchanged. Baseline: **parsanol 1.8.39.0** from
PyPI (`_native_ready() == True`, engine 1.8.39) in a Python 3.10.5 venv
with xgrammar 0.2.9 and llguidance 1.9.1. Candidate: the binding source
tree built against the engine branch.

## What changed (engine, wire byte-identical)

1. **Persistent session-owned `PortableParser`** (`8e9efd8`). The
   oracle used to construct and drop a `PortableParser` on every step
   (~300 ns of struct init, table moves and drop glue). One parser now
   lives for the session's lifetime and holds the memo cache, the arena
   borrow, the precomputed tables and the reusable probe box. A step
   resets the per-parse fields in place (`begin_session_step`) and
   installs its input transiently (`with_step_input`, cleared back to
   the empty static string before returning). The grammar reference
   points into the decoded entry's `Arc` (the `parser` field is declared
   before `decoded` and never replaced); the arena is a `Box::into_raw`
   allocation reclaimed by the `ArenaOwner` field after the parser
   drops. The parser starts every step in the state a fresh construction
   produced, so the wire is byte-identical by construction.
2. **Cheap machine-path step reset** (`19c265b`). A `machine_eligible`
   session only ever runs the frontier machine and probe-state-gated
   walker probes over the certified combinator class, whose only
   per-parse writes are the probe state, `max_end_pos`, the memo cache,
   the arena and the failure-label scratch (every diagnostic store,
   capture, state slot, token table and watch surface is gated off by
   the probe, by `value_free`, or by the atom class). `begin_machine_step`
   resets exactly that set; other sessions keep the full reset, which
   had re-created the capture-state maps and the resource governor per
   step.
3. **Precomputed `Re`-class ASCII bitmap** (`74d4103`). `parse_re`'s EOF
   observation scanned all 128 ASCII bytes (twice: frontier set and
   completion set) per class evaluation at the input end — about a
   dozen per resumed frontier step. The session's `ReClass` table now
   carries the bitmap and the non-ASCII flag (`ReClass::classify`
   derives them at open with the same rules as the old per-evaluation
   scans); the same `mark_eof_set` + `mark_complete_ascii` pair replaces
   `mark_eof_char_pattern` / `mark_eof_ranges`.

## Official bench script, interleaved A/B (one fresh subprocess per engine, median of 28 steps)

µs/token (`mask_us_per_token`), one leg = one `--vocab-size` run of the
script; `pub` = published 1.8.39.0, `cand` = candidate.

| vocab | load | pub legs | pub median | cand legs | cand median |
|---|---:|---|---:|---|---:|
| 32768 | 16–25 | 1.08, 1.08, 1.08, 1.04, 1.17 | 1.08 | 0.92, 0.88, 0.96, 1.38, 0.92 | **0.92** |
| 131072 | 13–26 | 1.29, 1.50, 1.50, 1.46 | 1.48 | 1.17, 1.08, 1.25, 1.21 | **1.19** |

Full script run (all three engines, load 22–24):

| run | vocab | parsanol | xgrammar | llguidance |
|---|---:|---:|---:|---:|
| 1 | 32768 | **0.88** | 1.08 | 7.50 |
| 2 | 131072 | **1.04** | 1.38 | 20.83 |

Compile / peak RSS: 32k — parsanol 49.8 ms / 47.6 MB, xgrammar 7.1 ms /
237.8 MB, llguidance 30.5 ms / 39.8 MB; 128k — parsanol 183.7 ms /
141.8 MB, xgrammar 26.3 ms / 270.0 MB, llguidance 126.7 ms / 91.1 MB.

## The harness's per-step scan effect

The official script's `sum(1 for b in out if b)` loop runs between
measured steps and evicts the engine's working set (16 KB wire at 128k).
Isolating it on the candidate (load 17–25, fresh process per leg,
median of 28 steps):

| vocab | without the scan | with the scan (official) |
|---|---:|---:|
| 32768 | 0.917 (legs 0.875–0.959) | 0.938 (legs 0.875–1.125) |
| 131072 | 1.125 (legs 1.042–1.334) | 1.167 (legs 1.166–1.542) |

## Interleaved warm A/B (`floor_ab.py`, pass medians over 12 / 10 passes)

| vocab | published 1.8.39.0 | candidate |
|---|---:|---:|
| 32768 | 0.917–0.959 | **0.750–0.833** (min 0.708) |
| 131072 | 1.041–1.125 | **0.916–0.959** |

Pooled single-step wall minimum: 416 ns at 32k (published 583), 542 ns
at 128k (published 708).

## Where the step time went (temporary phase probe, cold 32k candidate)

Per-step phases from a buffered (not per-step-printed) probe on one
cold official pass: the certificate resolves every root child on this
trajectory, so **probes = 0 on all 28 steps**; `parse_mask_frontier`
(the resumed prefix parse) is the dominant part (208–1667 ns, median
~550), the retention/filter/certificate block is 40–290 ns and the trie
walk 0–250 ns; the rest is the binding call, the wire fill and the
harness. The `ReClass` bitmap (item 3) was the largest single term in
the frontier parse's EOF evaluations.

## Verification

- `cargo test -p parsanol --lib --release` 865 passed / 0 failed / 1
  ignored (all stateless-wire differential tests included — JSON,
  escapes, advance/rewind, merged class, root index — plus the
  `SessionOracle` auto-trait static assert).
- `cargo test -p parsanol --test mask_ffi --release` 7 passed.
- `cargo semver-checks --baseline-rev origin/main -p parsanol`: 235
  checks pass, 0 fail (`SessionOracle` stays `Send + Sync + UnwindSafe +
  RefUnwindSafe`).
- `cargo fmt --all -- --check` clean; `clippy -p parsanol --lib --tests
  -- -D warnings` clean.
- The additive API is unchanged (`SessionOracle` public methods, the C
  ABI and the Python binding API are the same; the changes are
  internal).

## Reproduce

```sh
# published baseline
venv/bin/python benchmarks/published/constrained_decode_bench.py --vocab-size 32768
# candidate (parsanol-python src tree built against the engine branch
# via tmp/engine)
PYTHONPATH=/path/to/parsanol-python/src venv/bin/python \
  benchmarks/published/constrained_decode_bench.py --vocab-size 32768
```
