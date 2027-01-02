# The load lane with the packed carrier (.pargc) — 2026-12-15 (rs#957)

The site's competitor load row (`competitor_matrix.py load`, receipt
2026-11-29) read parsanol at 42.3 ms / 23.7 MB peak RSS vs tree-sitter
18.7 / 42.8, ANTLR 22.5 / 17.3, Lark 59.4 / 25.6 — on the UNPACKED JSON
artifact and on a quiet host. This receipt re-bakes the lane with the
packed carrier on the published 1.8.8.0 wheel and the load-robust CPU
comparator.

## Protocol

`python3 benchmarks/published/competitor_matrix.py load-packed 3` (additive:
the old `load` command is untouched). One subprocess per engine row;
three rotated legs; per row the timed region is the canonical load:

| engine | timed region |
|---|---|
| parsanol-packed | `import parsanol`; `PargArtifact.from_path(json-artifact.json)` — the loader takes the `.pargc` sibling beside the JSON (`is_packed` asserted); `entry_names()` |
| parsanol-json | `import parsanol`; `PargArtifact(<the json text>)`; `entry_names()` |
| lark | `_lark_parser()` (grammar build) |
| antlr | `import antlr4; JSONLexer; JSONParser` |
| tree-sitter | `require('tree-sitter'); require('tree-sitter-json')` (the compiled C grammar; no artifact, no verification) |

Environment: the PUBLISHED `parsanol==1.8.8.0` (PyPI, verified
`__version__`), CPython 3.10, lark + antlr4 alongside; node 24; host
load average ~530-700 throughout — **CPU (process CPU) is the signal;
the wall column is descheduling noise under this load**.

## The table (min over 3 rotated legs; CPU ms [range] / wall / peak RSS)

| engine | load CPU ms (min [range]) | load wall ms (min) | peak RSS MB |
|---|---|---|---|
| tree-sitter 0.25 (require) | **4.6** [4.6-12.2] | 3.8 | 42.8 |
| antlr 4.13.2 (runtime + lexer + parser) | **11.0** [11.0-16.2] | 11.0 | 15.8 |
| **parsanol 1.8.8.0 packed (.pargc)** | **12.3** [12.3-15.5] | 25.0 | 17.4 |
| parsanol 1.8.8.0 JSON (the old form) | 13.1 [13.1-13.9] | 15.3 | 17.6 |
| lark 1.3.1 (grammar build) | 41.7 [41.7-53.5] | 304.7 | 23.2 |

## What the numbers say (and do not)

- **parsanol sits at ANTLR's parity on load** (12.3 vs 11.0 ms CPU;
  17.4 vs 15.8 MB) — the old row's stack already changed shape with
  the 1.8.x wheel (the `dataclasses`/`hashlib` lazy-import round the
  RSS receipt carries); it is ahead of Lark by 3.4× and behind
  tree-sitter's bare `require` (4.6 ms, 42.8 MB — a compiled grammar
  with no artifact and no checksum).
- **The packed-vs-JSON A/B is a wash on THIS artifact** (12.3 vs 13.1
  ms, ranges overlap): `json-artifact.json` is 9,228 bytes and the
  timed region is dominated by `import parsanol` + the fixed loader
  work, not by the artifact body. That is the honest bound: the packed
  carrier is not a load win at 9 KB.
- **The packed carrier's win is on real-size artifacts**, where the
  body dominates: [docs/PACKED-ARTIFACTS.md](../../../docs/PACKED-ARTIFACTS.md)
  ("What a load costs", process CPU p50, 6 rotated rounds) reads the
  364 KB `ieee` artifact at **4.44 → 0.32 ms (-93%)**, `nist` 1.94 →
  0.18, `iso` 2.07 → 0.28, and load-plus-first-use still −31–37%.
  This receipt does not re-measure those; it cites them.
- **Provenance**: parsanol's load IS the verification (the checksum
  gate) — no competitor performs one. tree-sitter's require, ANTLR's
  import and Lark's grammar build carry no integrity check.
- The old 42.3 ms wall row cannot be compared to today's wall column:
  the host is at load 530+ (descheduling inflates wall reads 2-10×;
  the same run's packed wall reads 25.0 vs 12.3 CPU). The CPU column
  is this receipt's comparator.

## Verdict

The load lane's position on the benchmark JSON artifact: **parsanol at
ANTLR's parity on CPU and RSS, 3.4× ahead of Lark, behind tree-sitter's
verification-free require**; packed-vs-JSON is a wash at this size by
measurement; the packed load win is receipted on the 364 KB artifact,
not here. Reproduce: `python3 benchmarks/published/competitor_matrix.py
load-packed 3` (needs the 1.8.8.0 wheel; `.pargc` is regenerated beside
the JSON when absent).
