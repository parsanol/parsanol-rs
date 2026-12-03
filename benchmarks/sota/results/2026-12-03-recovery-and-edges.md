# The recovery and ANTLR-edge receipts at the frame build (2026-12-03)

Re-measured at rs#812's build (the lazy edit frame; the recovery wire
and the footprint are untouched by the L1/L3 rounds — these rows are
the re-baselined protocol's, 2026-11-30-ok-row-protocol.md, refreshed).

## RECALL (criterion 2) — met

`run_parsanol recovery corpora/json-corrupted` and `run_ts recovery
...` (61 rows each), scored by `score_recovery.py`:

| engine | suffix | recall (48 node-samples) | diag distance |
|---|---|---|---|
| parsanol | **97.3%** | **91.5%** | ±24.7 KB |
| tree-sitter | 95.6% | 97.2% | ±56.3 KB |

The criterion's 74.1% was an old-protocol number (clean-parse rows
scored 0 in both runners); under the honest protocol parsanol reads
91.5% — the target is met. The remaining 5.7pp to tree-sitter is
owner-gated on the shape-wire contract (member-level spans — the v3
wrapper form; 2026-11-30-ok-row-protocol.md). Per class: delete-1
74.8 / insert-1 87.3 / mutate-1 91.6 / unterminated-1 87.2 are the
shallow-corruption rows; depth-5 and depth-20 rows read 90-98%.

## The ANTLR edges (criterion 3) — not met, unchanged

`competitor_matrix.py load` (python lane; the installed parsanol wheel
is 1.5.28 — the engine's .so class is the same; host loaded, times
inflated): parsanol 23.4 MB / lark 26.0 / antlr 19.4 (tree-sitter's
node row needs the bench's node_modules, absent in this checkout).
`competitor_matrix.py recovery-antlr`: ANTLR's mean diagnostic
distance 16,231 B over 60 cases (DefaultErrorStrategy, ErrorNode
accounting).

- **peak RSS ≤ 17.3 MB**: parsanol 23.4 vs ANTLR 19.4 — the 2026-11-30
  verdict stands: the premium is the compiled engine itself (the
  CPython baseline is common to both); receipted as a trade, not
  reachable without shipping less engine.
- **diagnostics ≤ ±16.2 KB**: ANTLR 16.2 KB; parsanol's distance under
  the scorer's accounting 24.7 KB (the byte accounting of the
  competitor matrix read 18.9). The scoped lever — error-node-annotated
  spans in the recovery wire — remains the pending engine-side change,
  shared with criterion 2's owner-gated member-level spans.
