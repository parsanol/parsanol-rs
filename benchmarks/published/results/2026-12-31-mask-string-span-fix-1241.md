# The string-scan kernel fix (rs#1241): the corrected constrained-decoding mask — 2026-12-31

The whole-string scan kernel (`as <name>`, rs#574 option A, shipped in
1.5.18) stopped recording how far the scan reached when it failed on the
input end: on a JSON string interior the mask oracle then allowed almost
nothing (at `{"k` only token 34, the closing quote). The constrained
decoding cell measured in every receipt dated after that regression
(2026-11-28 through 2026-12-31) therefore measured a **degenerate
mask**: the official 28-step JSON trajectory was disallowed at 10 of
its 28 steps, and the masked `corpus/conformance/string_span.json` walk
passed 3/9. This receipt records the corrected mask and its cost.

The fix (parsanol-rs#1241): the kernel records `break_pos` into
`max_end_pos` on its failure path and sets the probe's `early_live` when
a scan crosses the boundary; the rs#982 completion certificate now
covers the kernel's exact single-byte continuation set (quote, escape
byte, interior codepoints — plus an all-non-ASCII flag) instead of the
quote alone; and the unsound `RootFilter::MustContain(quote)` and the
quote-only child prune are removed. `constrained_decode_bench.py` now
asserts the trajectory token's allowed bit for the parsanol branch like
the xgrammar/llguidance branches already did.

Measured 2026-12-31 18:00–18:22 UTC (2027-01-01 02:00–02:22 local,
UTC+8).

## The mask before and after

| probe | pre-fix (published 1.8.41.0) | fixed (engine 1.8.42 + rs#1241) |
|---|---|---|
| mask at `{` (bench vocab, 300 tokens) | ids `[9, 10, 13, 32, 125]` — the opening `"` (34) masked out | ids `[9, 10, 13, 32, 34, 125]` |
| mask at `{"k` | ids `[34]` only | every id ≥ 32 (32..=299: printable/non-ASCII chars and fillers; 0..=31 control chars refused) |
| 28-step DOC trajectory | disallowed at steps `[1, 2, 3, 4, 11, 12, 13, 14, 15, 16]` (10/28: `"` after `{`, then `key` and `"value"` interiors) | allowed at all 28 steps |
| masked `string_span.json` walk (9 cases) | 3/9 (the 3 reject cases pass only by a blocked walk; all 5 accept + the capture case are unreachable) — the issue's reproducer reports the 5 accept failures (5/9) | 9/9 (accept/capture walkable and parse; rejects blocked) |

The wire encoding is unchanged (same bitmask wire length and layout);
the wire bytes at string-interior prefixes change because the old
bitmask content was the bug. Non-string prefixes are unchanged, and the
session and stateless oracles remain wire-identical to each other at
every tested prefix (the existing differential tests in
`parsanol/src/constrain.rs` all pass unchanged).

## Tests

All in `parsanol/src/constrain.rs` (crate suite; parity gate below):

- `the_string_span_mask_allows_the_json_string_interiors` — pins the
  exact prefixes for both oracles (stateless `TokenOracle` +
  `MaskEmitter`, `SessionOracle::mask_for` / `extends`) and the session
  API with `bench_vocab(300)`: `{` allows exactly
  `[9, 10, 13, 32, 34, 125]`; `{"k`, `{"key`, `{"key": "val`, `{"k\`
  allow every id ≥ 32 and refuse the 32 control characters; session and
  stateless wires are byte-equal at `{` and `{"k`; the sampled
  `(prefix, candidate, expected)` pairs agree across both oracles.
- `the_bench_trajectory_is_allowed_at_every_step` — the official
  `constrained_decode_bench.py` 28-step DOC prefix walk is allowed at all
  28 steps.
- `the_conformance_string_span_cases_pass_the_mask_walk` — walks all 9
  `corpus/conformance/string_span.json` cases through the session mask
  and `parse_shape`: 9/9.
- `a_non_ascii_leading_token_does_not_panic_the_recovery_walk` — the
  mid-string valid set updated to the corrected set (printable interior
  plus non-ASCII single-char tokens), not the degenerate
  `[34, 100_000, 100_007, 100_014]`.

Results (loaded host, load 230–330):

- `cargo test -p parsanol --lib constrain`: **33 passed, 0 failed, 1
  ignored** (992 s wall under load).
- `cargo test -p parsanol --lib`: **905 passed, 0 failed, 1 ignored**
  (964 s wall).
- `cargo test -p parsanol --test conformance`: **1 passed, 0 failed**
  (the 108-file corpus gate, `string_span.json` included).
- `cargo clippy -p parsanol --lib --tests -- -D warnings`: clean.
- `cargo fmt --all -- --check`: clean.

## Setup

| field | value |
|---|---|
| date | 2026-12-31 18:00–18:22 UTC (2027-01-01 02:00–02:22 UTC+8) |
| host | shared macOS 14.1.1 (23.1.0), Apple M1 Max, 10 logical cores, 64 GB |
| load average (1-min) | **230–330** across the runs (`vm.loadavg` logged per leg in the raw logs; 317 at start, 218 at end — the host runs other build/agent jobs; recorded, not controlled) |
| python | 3.10.5 venv (`same-host-1213`), xgrammar 0.2.9, llguidance 1.9.1 |
| artifact | `benchmarks/published/json-artifact.json`, sha256 `0e2de279…ff66`, 9,228 bytes |
| **pre-fix arm** | published **parsanol 1.8.41.0** wheel (`parsanol/_ffi` ctypes path, engine 1.8.41) |
| **fixed arm** | scratch build of this branch's engine: worktree of origin/main `e8abb4a` (**1.8.42**) + the rs#1241 fix, `libparsanol.dylib` (lto off, codegen-units 16, rustc 1.98.0) under the parsanol-python main binding (`a0886e1`, PyO3 `_native.abi3.so` with py#197 streaming open and py#199 unchanged-mask cache) |
| bench script | official `benchmarks/published/constrained_decode_bench.py`, unchanged for both arms except the added trajectory-bit assertion on the fixed side (outside the timed region; the pre-fix arm ran the HEAD script byte-for-byte) |

**The fixed arm is not a published wheel.** It carries 1.8.42's other
merged engine changes and the parsanol-python main binding (compile and
unchanged-mask improvements, hence the lower compile and RSS columns
below); the published-wheel re-measure follows the next all-runtimes
train (**1.8.43**).

## Part 1 — controlled per-step A/B (the relative measure)

The official script's metric is a single cold pass over 28 steps, which
on this host is dominated by preemption. To measure the mask cost
itself, a per-step runner makes the same `mask_open` / `mask_step` calls
for the official 28-step DOC trajectory (28 steps, one warm pass, then
200 passes per invocation, 5 interleaved invocations per arm per
vocabulary), records wall and calling-thread CPU per step, and reports
the per-invocation median of all 5,600 samples. The string-interior step
group is `{2,3,4,5,12,13,14,15,16,17}` (prefix ends inside an open JSON
string); the other 18 steps are the object/array/value steps.

Medians of the per-invocation medians, ns/token (5 legs; range in
parentheses):

### 32k vocabulary

| group | pre-fix (1.8.41.0, degenerate) | fixed (1.8.42 + rs#1241) | ratio |
|---|---:|---:|---:|
| overall wall | 959 (958–1042) | **1500** (1334–1791) | 1.56× |
| overall CPU | 1000 (958–1083) | **1541** (1375–1791) | 1.54× |
| string-interior steps (10) | 667 (667–709) | **3083** (3041–3166) | 4.62× |
| other steps (18) | 1084 (1083–1167) | **1167** (1125–1208) | 1.08× |
| pooled min wall | 583 | 666 | 1.14× |

### 128k vocabulary

| group | pre-fix (1.8.41.0, degenerate) | fixed (1.8.42 + rs#1241) | ratio |
|---|---:|---:|---:|
| overall wall | 1125 (1083–1167) | **1583** (1459–1791) | 1.41× |
| overall CPU | 1166 (1084–1208) | **1583** (1500–1792) | 1.36× |
| string-interior steps (10) | 875 (834–875) | **3542** (3459–3584) | 4.05× |
| other steps (18) | 1250 (1209–1292) | **1292** (1250–1375) | 1.03× |
| pooled min wall | 750 | 833 | 1.11× |

Reading: the corrected mask's cost is the real string-interior
continuation walk (the trie walk now admits the full valid continuation
set instead of returning through the degenerate completion certificate).
The non-string steps — 18 of the 28 — are unchanged within noise (1084
→ 1167 ns at 32k, 1250 → 1292 at 128k). The pre-fix trajectory was
disallowed at 10 steps (allowed at 18); the fixed trajectory is allowed
at all 28. The pre-fix cell numbers (e.g. the 2026-12-31 same-host
table's 2.00 / 2.46 µs, and the 2026-12-31 engine-core 0.583 / 0.708 µs)
are therefore not a valid baseline: they excluded the 10 string-interior
steps' real work.

## Part 2 — the official constrained-decoding cell (single-pass legs)

`benchmarks/published/constrained_decode_bench.py --vocab-size {32768,131072}
--steps 28`, all three engines in one session, 5 interleaved legs per
arm per vocabulary, host load 230–330 (logged per leg: 250–330 for the
32k block, 230–305 for the 128k block). Per-leg median of the 28 step
times, µs/token:

### 32k vocabulary

| engine | arm | leg 1 | leg 2 | leg 3 | leg 4 | leg 5 | min | median |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| **parsanol** | pre-fix 1.8.41.0 (degenerate) | 2.166 | 2.042 | 2.417 | 1.958 | 1.833 | 1.833 | 2.042 |
| **parsanol** | fixed (1.8.42 + rs#1241) | 2.458 | 3.250 | 3.125 | 4.167 | 6.208 | **2.458** | **3.250** |
| xgrammar 0.2.9 | | 1.041 | 1.125 | 1.084 | 1.167 | 3.167 | 1.041 | 1.125 |
| llguidance 1.9.1 | | 7.458 | 8.042 | 7.625 | 18.875 | 8.791 | 7.458 | 8.042 |

### 128k vocabulary

| engine | arm | leg 1 | leg 2 | leg 3 | leg 4 | leg 5 | min | median |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| **parsanol** | pre-fix 1.8.41.0 (degenerate) | 2.875 | 4.375 | 3.542 | 7.625 | 4.333 | 2.875 | 4.333 |
| **parsanol** | fixed (1.8.42 + rs#1241) | 7.250 | 7.542 | 3.625 | 7.667 | 4.375 | **3.625** | **7.250** |
| xgrammar 0.2.9 | | 3.959 | 1.542 | 1.542 | 1.416 | 4.417 | 1.416 | 1.542 |
| llguidance 1.9.1 | | 24.833 | 23.375 | 21.625 | 23.500 | 22.167 | 21.625 | 23.375 |

Single-pass leg medians swing 2–3× under this load for every engine
(xgrammar 32k 1.04–3.17, llguidance 32k 7.46–18.88, parsanol fixed 32k
2.46–6.21); the per-step runner above is the controlled measure and
agrees with the fixed arm's official-cell legs (1.41–1.56×). Compile /
peak RSS (ranges over 5 legs; the fixed arm carries py#197/#199, the
pre-fix arm is the published 1.8.41.0 wheel):

| vocab | arm | `mask_open` | peak RSS |
|---|---|---:|---:|
| 32k | pre-fix 1.8.41.0 | 1,648–5,385 ms | 51–54 MB |
| 32k | fixed | 26–2,113 ms | 28–29 MB |
| 128k | pre-fix 1.8.41.0 | 4,962–9,418 ms | 142–147 MB |
| 128k | fixed | 784–1,557 ms | 54–55 MB |

### Against xgrammar and llguidance on the corrected mask

Using the same-session comparator legs (their median of 5 legs):
32k — parsanol fixed 3.25 vs xgrammar 1.125 µs (2.9× loss) and
llguidance 8.04 µs (2.5× win); 128k — parsanol fixed 7.25 vs xgrammar
1.54 µs (4.7× loss) and llguidance 23.38 µs (3.2× win). On the leg
minima (the least-preempted sample): 32k 2.458 vs xgrammar 1.041 (2.4×
loss) and llguidance 7.458 (3.0× win); 128k 3.625 vs xgrammar 1.416
(2.6× loss) and llguidance 21.625 (6.0× win). The corrected mask
therefore **loses to xgrammar at both vocabularies** (the pre-fix
receipt's parity at 128k and 1.78× loss at 32k were the degenerate
mask) and **beats llguidance**; the residual is the string-interior
step (≈3.1 µs at 32k / 3.5 µs at 128k vs ≈1.2 / 1.3 µs for the other
steps).

## Scope and limits

- Every constrained-decoding receipt dated before this fix measured the
  degenerate mask. The receipts from the 2026-11-28 head-to-head through
  the 2026-12-31 same-host table, engine-core, mask-open-compile and
  cell-margin receipts describe same-both-sides comparisons on the
  degenerate step mix; rounds that targeted the string-interior shortcut
  itself (the 2026-12-15 in-string quote restriction, the 2026-12-17
  completion certificate's string-interior quote rescan) measured work
  the corrected mask does not do. Their absolute µs/token numbers are
  not comparable to the corrected mask above.
- The fixed arm is a scratch build (engine branch + parsanol-python
  main), not a published wheel. The published-wheel re-measure follows
  the next all-runtimes train (1.8.43).
- Pre-existing, unrelated, not fixed here: `SessionOracle` keeps a stale
  zero-width memo entry across `extends` calls whose failed body read a
  byte past the next call's LCP (`mask_step('{"k\x01')` then
  `mask_step('{"k"')` yields an empty mask on the published 1.8.41.0
  wheel too, with or without this fix). The new tests use a fresh
  session per case for that reason; tracked separately.
- Other grammars using `as <name>` whole-string spans go through the
  same kernel and receive the same fix (the conformance `string_span`
  walk pinned here exercises escapes, `\u` hex quads and non-ASCII
  content).

## Reproduce

```sh
# crate tests (the three regression tests live in parsanol/src/constrain.rs)
cargo test -p parsanol --lib constrain
cargo test -p parsanol --test conformance

# fixed-arm binding (scratch, outside the repo): copy the worktree engine
# into a parsanol-python checkout, build the cdylib and the PyO3 extension
# (lto off, codegen-units 16), then run the official cell with
# PYTHONPATH=<parsanol-python>/src.
python benchmarks/published/constrained_decode_bench.py --vocab-size 32768 --steps 28
python benchmarks/published/constrained_decode_bench.py --vocab-size 131072 --steps 28
```
