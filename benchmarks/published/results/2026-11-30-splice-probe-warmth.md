# The splice probe's cold item: the session's initial parse ran on the
# constructor's default memo window (2026-11-30)

## The finding

The deep derivation probe — the dominant term of doc0's per-step
budget (~111 us of ~187 us probe+reparse in the phase decomposition)
— re-derived its ~647-byte straddling item nearly cold: **492 memo
misses vs 4 hits** on the big probes, ~1 miss per byte.

The mechanism, decoded through the miss-key trace (MISS-EMPTY vs
MISS-STALE — every miss was key-absent, none stale) and the survivor
position histogram:

- The retained session's constructor hard-initializes its memo to
  `DenseCache::new(4096)` — capacity 4096, **max_entries 3072**.
- `parse_retained` called `retained_parse(input, fresh=false)`, so
  the initial parse never took the `fresh` branch — the only place
  that sizes the cache for the input (`for_input`).
- The doc0 fresh parse inserts ~7.7k memo entries; the recycle-oldest
  cap at 3072 fired repeatedly, each time keeping only the newest
  half of the insertion window. The session **began its life holding
  just the document tail**: 2889 entries, all above byte 8217 of
  13013 (`HISTO entries 2889 pos_range 8217-13290`).
- Every later edit inherited the crippled window: the straddling
  item's interior was absent from the table at probe time
  (`entries_in_range 0`), the probe re-derived it cold, and the p50
  carried the cost.

The pre-parse shift predicates were never at fault — they kept the
item interior correctly; the entries simply did not exist to keep.

## The fix

`retained_parse` treats a stateless session as fresh regardless of
the caller's flag (`fresh || (cache.is_empty() && prev_input_len ==
0)`), so the initial parse — and any first-edit parse on a virgin
session — sizes its cache with `for_input` and runs without a
recycle (doc0: ~7.7k inserts under the 49152 window cap).

Regression spec:
`initial_retained_parse_sizes_its_cache_for_the_input_no_recycle`
(kv corpus ~42 KB: asserts drops == 0, max_entries > 3072, entries >
3072 after the initial parse; fails on the pre-fix behavior).

## The interleaved A/B (load 16-27, min-of-N interleaved legs)

| trace | metric | PREFIX | FIXED | delta |
|---|---|---|---|---|
| doc0 (13 KB, 200 edits) | incr p50 | 145.3 us | **125.5 us** | -13.7% |
| doc0 | incr p95 | 201.0 us | **158.9 us** | -20.9% |
| doc0 | incr max | 310.3 us | **214.8 us** | -30.8% |
| doc0 | reused | 1,294,500 | **1,741,736** | +34.5% |
| doc3 (152 KB, 200 edits) | incr p50 | 1.617 ms | **1.511 ms** | -6.5% |
| doc3 | incr p95 | 1.813 ms | **1.672 ms** | -7.8% |
| doc3 | incr max | 20.3 ms | **15.0 ms** | -26% |
| doc3 | reused | 11,051,417 | **14,015,662** | +26.8% |

Both traces: identity_failures 0, spliced 200/200, fresh-parse p50
unchanged (the fix touches only the session's initial cache sizing).

## The probe's warmth restored

| deep probe | pre-fix | post-fix |
|---|---|---|
| mean ns (trace run) | 240,499 | **42,250** (-82%) |
| misses p50 / p90 / max | high hundreds | **33 / 46 / 51** |
| probes over 100 misses | routine (492-miss probes) | **0** |

The residual ~33-miss median is the legitimate straddling chain —
the entries around the edit byte the retention must drop.

## The quiet-host bake (2026-11-30, load 4.4-5.7 window): the formality closed

The runner rebuilt at the released train state (main 290ff39, the
1.5.35 compat commit). Same identity-checked protocol, min-of-3:

| trace | parsanol incr p50 | ts incr p50 (same window) | prior quiet (pre-fix) |
|---|---|---|---|
| doc0 | **116.1 us** | 12.4 us | 128.0 us (-9.3%) |
| doc3 | **1.49 ms** | 98.4 us | 1.58 ms (-5.7%) |

doc0: p95 147.3 us, max 190.1 us; identity_failures 0, spliced
200/200, memo fingerprint 1,741,736 (byte-identical across legs);
fresh p50 1.476 ms (the prior quiet bake's 1.44 ms window was ~2.5%
cooler — this window's numbers are honest, marginally conservative).
The ts comparator re-confirms its receipted band (12.1-14.3 us).

## Status

- The interleaved relative verdict is the gate (the P2-arc
  discipline): GREEN on both traces.
- The absolute quiet-host re-bake: DONE — the numbers above.
- The full train RODE: rs 1.5.35 (#775), @parsanol/wasm 1.5.35 + npm
  1.5.37 (ts#120, tag v1.5.37), rubygems 1.5.35 (ruby#583 + Release
  bump #584), PyPI 1.5.35.0 (py#90), ENGINE-COMPAT green (#777).
- The remaining criterion-1 gap (116.1 vs 12.4 us, 9.4x) is the
  deliberate per-step architecture cost: the deep probe's ~42 us
  local derivation + the patch tree copies + the retention band +
  the splice machinery. The accidental pathology this fix removed
  (the default-window cold session) is closed; the next tranche is
  the recorded per-step fixed-cost program, not a bug hunt.
