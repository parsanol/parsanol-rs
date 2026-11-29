# The quiet-host bake (2026-11-30, ~00:40 local): the load < 5 window

The host's 1-minute load average dropped to 4.4-5.2 for the first time
in the session (101 users; every prior bake window ran at load 19-244).
The receipt-grade absolutes, captured inside the window:

## The incremental comparator re-run (the receipted identity-checked protocol)

| trace | parsanol incr p50 | ts incr p50 | identity | splice |
|---|---|---|---|---|
| doc0 (13KB, 200 edits) | **128.0 us** | 12.1 us | 0 failures | 200/200 |
| doc3 (152KB, 200 edits) | **1.58 ms** | 82.2 us | 0 failures | 200/200 |

parsanol's fresh-parse p50 on the same quiet host: doc0 1.44 ms, doc3
18.0 ms — the incremental win over its own fresh parse: 11x (doc0) and
11x (doc3). ts's comparator confirms the receipted 14.3 us band
(12.1 us quiet).

## The throughput absolute (the artifact json workload, min-of-5)

| engine | total ns | us/B |
|---|---|---|
| parsanol (VM lane) | 7,300,251 | **0.0163** |
| tree-sitter | 13,158,627 | **0.0294** |

**1.80x faster than tree-sitter per byte on the artifact lane** — the
quiet-host confirmation of the throughput crown (the loaded-host A/Bs
had it at 0.55x cost; quiet sharpens it).

## The conditions line + the remaining formality

The window held ~15 minutes at load 4.4-5.2 (the 5-minute average was
still ~10 — the host's deeper history stays loaded; the 1-minute gate
is the bake condition's letter). The identity protocol and the memo
fingerprints (1,294,500 / 11,051,417) are byte-identical to every
prior receipt — the comparability holds. P3(a)'s wide flavor bake
(bsi/nist corpora A/B) remains the one quiet-window item not captured
tonight (the flavor harness setup outran the window); the recovery and
recall receipts are byte-accounting metrics — load-independent, their
published numbers stand.
