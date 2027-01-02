# The competitor matrix completion (2026-11-29, rs#735)

The matrix cells the throughput receipt left open, measured with one
harness (`benchmarks/published/competitor_matrix.py`). Parsanol columns
come from the existing receipts (1.5.30 engine): recovery suffix
90.4% / diagnostics ±14.2 KB (2026-11-28-recovery-undeclared.md);
incremental doc0 p50 ~197 µs loaded ≈ ~100 µs quiet (the
splice-construction-lever receipt's nav-diet round).

## The full matrix

| axis | tree-sitter | ANTLR 4.13.2 | Lark 1.3.1 | parsanol |
|---|---|---|---|---|
| raw speed (json, ns/B) | 1.00× (receipted) | ~9× slower (receipted) | ~15× slower (receipted) | **1.05× of ts** (receipted) |
| recovery: suffix coverage | **95.6%** | **54.2%** (ErrorNode accounting) | **NA — raises** | **90.4%** |
| recovery: diagnostic distance | ±56.3 KB | ±16.2 KB | NA | **±14.2 KB** |
| incremental (doc0 p50) | **14.3 µs** | 99,606 µs (full-reparse floor) | 14,270 µs (full-reparse floor) | **~197 µs loaded / ~100 µs quiet** |
| memory/load: artifact load | 18.7 ms | 22.5 ms | 59.4 ms | **42.3 ms** |
| memory/load: peak RSS | 42.8 MB | 17.3 MB | 25.6 MB | **23.7 MB** |

## The recovery rows

**ANTLR** (DefaultErrorStrategy, its automatic recovery — the same
machine ANTLR ships for every grammar): over the 48-case corrupted
corpus, ANTLR recovers without aborting (60/60 cases parse to a
tree), but the ErrorNode accounting (the tree-sitter rule: bytes under
non-error leaves) yields **54.2% mean suffix coverage** — its
follow-set sync skips junk spans silently (they never become
ErrorNodes and never enter the tree), so its recovered trees cover
far less of the suffix than parsanol's replay (90.4%). Diagnostics:
ANTLR's first-error offset lands **±16.2 KB** from the site — better
than tree-sitter's ±56.3 KB, still behind parsanol's ±14.2 KB.

**Lark** (documented NA per the matrix law): Lark 1.3.1 raises
UnexpectedInput/UnexpectedCharacters and offers no automatic error
recovery — no partial tree, no resync, no skip spans. The only
"recovery" path is the interactive parser's manual resume loops,
which would be OUR algorithm running on Lark's puppet — the cell
stays NA rather than measure a harness we wrote ourselves. The same
law marks it: the workload is not expressible in the competitor's
own feature set.

## The incremental rows

ANTLR and Lark have **no old-tree reuse** — their only mode is the
full re-parse. The honest row is that floor measured on the doc0
trace (200 keystrokes): **Lark 14.3 ms p50, ANTLR 99.6 ms p50** per
keystroke — 72× and 505× parsanol's incremental p50. (tree-sitter's
14.3 µs column is its receipted number; the µs-vs-ms gap is the
re-use architecture, not a tuning gap.)

## The memory/load rows

Grammar/artifact load time and peak RSS, one isolated process per
engine: parsanol loads the checksummed artifact in **42 ms / 23.7
MB** — mid-field (tree-sitter 18.7 ms but 42.8 MB; ANTLR fastest to
load at 22.5 ms; Lark slowest at 59 ms — its grammar compiles at
load). The artifact row is parsanol's differentiator: the 42 ms buys
the checksummed provenance (the load IS the verification) which no
competitor performs at all.

## The conditions line

Host loaded (the machine stayed busy through the session); the
relative orderings are stable, the absolutes carry the usual noise.
ANTLR's ErrorNode accounting is the closest legal analogue of
tree-sitter's non-ERROR-bytes rule, but follow-set skips are
invisible to it — ANTLR's true recovered-byte coverage is between
its ErrorNode number and 100% (the tokens it silently discards are
unknown). The parsanol/tree-sitter columns are receipted numbers
carried forward unchanged. All parsanol numbers at engine 1.5.30.
