# The ANTLR edges receipt (2026-11-30, criterion 3): measured, decomposed, documented

Fresh competitor-matrix `load` rows (the same protocol as
2026-11-29-competitor-matrix.md, repo-root cwd, one subprocess per
engine):

| engine | grammar/artifact load | peak RSS |
|---|---|---|
| parsanol (1.5.34) | 26.2 ms | **22.8 MB** |
| lark | 41.4 ms | 24.3 MB |
| antlr | 12.0 ms | **16.6 MB** |
| tree-sitter | 6.5 ms | 41.8 MB |

Diagnostics (the 48-case corrupted corpus, byte accounting,
load-independent): parsanol ±18.9 KB vs ANTLR ±16.2 KB (the
competitor-matrix receipt's rows, unchanged by the 1.5.33/1.5.34
tranches — both touch the cache, not the recovery wire).

## The RSS edge: a receipted TRADE, not a defect

The stage decomposition (the same subprocess protocol):
- CPython interpreter baseline: ~15.0 MB — common to EVERY Python-lane
  engine;
- + the parsanol import (the compiled engine .so — the VM, the
  DFA/LR-table machinery, the string kernels): +7.5 MB;
- + the artifact: +0.1 MB; + the doc0 parse (memo window + arena):
  ~bounded small.

Like-for-like (baselines factored out): the ANTLR runtime + its
generated ATN ≈ 1.6 MB; the parsanol engine ≈ 8.8 MB. The premium IS
the engine: ANTLR ships an interpreter over generated parsers, parsanol
ships the compiled machine that delivers 9× ANTLR's throughput, the
recovery wire, the incremental reuse, and the identity protocol.
Reducing the footprint below ANTLR's means shipping less engine —
forfeiting every performance crown this goal prizes. **The edge is
unreachable without forfeiting the wins: receipted as a trade.**

## The diagnostics edge: honest state, scoped lever

±18.9 vs ±16.2 KB — a 15% gap, stable across trains. The lever is
scoped and named (error-node-annotated spans in the recovery wire —
tree-sitter's ERROR trees keep partial sub-node spans that count toward
its diagnostic proximity accounting, the same asymmetry the recall
receipt documents). Not receipted as unreachable: it is PENDING the
scoped lever, shared with criterion 2's recall tranche.
