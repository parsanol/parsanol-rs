# The recovery and ANTLR-edge receipts at the frame build (2026-12-03)

Re-measured at rs#812's build (the lazy edit frame; the recovery wire
and the footprint are untouched by the L1/L3 rounds — these rows are
the re-baselined protocol's, 2026-11-30-ok-row-protocol.md, refreshed).

## RECALL (criterion 2) — met

`run_parsanol recovery corpora/json-corrupted` and `run_ts recovery
...` (61 rows each), scored by `score_recovery.py`:

| engine | suffix | recall (48 node-samples) | diag distance (reported-error cases) |
|---|---|---|---|
| parsanol | **97.3%** | **91.5%** | **±14,202 B** (48) |
| tree-sitter | 95.6% | 97.2% | ±51,208 B (48) |

The criterion's 74.1% was an old-protocol number (clean-parse rows
scored 0 in both runners); under the honest protocol parsanol reads
91.5% — the target is met. The remaining 5.7pp to tree-sitter is
owner-gated on the shape-wire contract (member-level spans — the v3
wrapper form; 2026-11-30-ok-row-protocol.md). Per class: delete-1
74.8 / insert-1 87.3 / mutate-1 91.6 / unterminated-1 87.2 are the
shallow-corruption rows; depth-5 and depth-20 rows read 90-98%.

## The ANTLR edges (criterion 3)

### Diagnostics ≤ ±16.2 KB — MET (re-accounted, 2026-12-03 later)

The ±24.7 KB this receipt first printed (and every receipt since
2026-11-26) was a scorer artifact: a CLEAN parse of a corrupted
document — parsanol's 12 ok rows, corruptions that did not break the
grammar — was scored `|0 − site|`, the corruption site itself (the old
table's `delete | 1 | 4 | 30869` row, identical for both engines, is
the mean of the four sites). The ANTLR lane
(`competitor_matrix.py recovery-antlr`) averages only the cases where
the engine REPORTED an error position — a clean parse has no
diagnostic. Under that rule, applied to both sides:

| engine | mean |first error − site| | reported-error cases | no error position |
|---|---|---|---|
| parsanol (1.5.39) | **14,202 B** | 48 | 12 clean parses |
| ANTLR 4.13 (DefaultErrorStrategy) | 16,231 B | 42 | 12 clean + 6 errors without an offending symbol |
| paired — the 42 cases both reported | parsanol **13,608** / ANTLR **16,231** | | |

parsanol's first error sits at or inside ANTLR's distance on every
paired case: truncation ±1 vs ±1; unterminated-1 6-11 vs 19-30;
unterminated-20 3-17 vs 9-228; insert-20 doc3 0 vs 77,462; delete-5
doc0 4,988 vs 5,033. The large distances are the grammar's blind spots
and both engines share them (a byte changed inside a region both keep
reading as valid until far away: doc1 mutate-5 139,994 vs 140,001).

`score_recovery.py` now applies the reported-error rule to both engines
(clean rows print `— (clean)`, the TOTAL's diagnostic averages every
class — truncation included, as ANTLR's lane does); tree-sitter reads
±51,208 over 48 (was ±56,349). `recovery-antlr` takes the parsanol
runner's rows as a fourth argument and prints the paired means. The
"error-node-annotated spans" lever the 2026-11-30 receipt named for
this edge is not needed — it was chasing the artifact. Repro:
`python3 competitor_matrix.py recovery-antlr corpora/json-corrupted
corpora/json-corrupted/manifest.json <parsanol-rows>`.

### Peak RSS ≤ 17.3 MB — MET on the load leg (python#94 + python#95; re-decomposed, 2026-12-03 later)

`competitor_matrix.py load` (python lane; the installed parsanol wheel
is 1.5.28 — the engine's .so class is the same): parsanol 23.4 MB /
lark 26.0 / antlr 19.4 (host loaded). The 2026-11-30 receipt read the
premium as "the compiled engine itself" and receipted the edge as a
trade. Measured on the shipped 1.5.39.0 wheel it is NOT the engine
(CPython 3.10.5, one subprocess per row, `ru_maxrss`):

| row | peak RSS | premium over the 13.1 MB baseline |
|---|---|---|
| parsanol 1.5.39.0, `import` + `PargArtifact(json)` + `entry_names()` | 19.2-20.0 MB | +5.7-6.7 MB |
| **the same with the two imports removed (prototype, below)** | **16.1-16.4 MB** | **+2.7-3.2 MB** |
| ANTLR 4.13.2 runtime + the generated json lexer/parser | 16.2-16.6 MB | +2.8-3.3 MB |

Where the shipped premium goes (marginal, in the package's import order):

| what `import parsanol` pulls | marginal RSS |
|---|---|
| `ctypes` (+0.3 MB) — and, when the engine loads, `dlopen` + the load gate: +0.4-1.2 MB each (the earlier "~100 KB mapping" was a bare `CDLL()` probe; the library's own load is what a parse or an engine-side verify pays) |
| `json` (the envelope parse) | +1.4 MB |
| `dataclasses` (one `@dataclass`: `TestRun`) → `inspect` | **+2.3 MB** |
| `hashlib` (one use: `canonical.checksum_hex`, on the artifact load path) → `_hashlib`/OpenSSL | **+2.1 MB** |
| `typing` (`Any` only), the package's own modules | ~+0.3 MB |

The same split on 3.12/3.13 (dataclasses +3-4 MB, hashlib +1-3 MB).
The two named imports are 85% of the premium; the engine is not on
this leg at all (construction loads no library — the first parse does).

**Lever 1 LANDED (python#94): `TestRun` resolves lazily.** The class is a
`@dataclass` only `PargArtifact.run_tests` builds; it moves to its own
module and resolves through a PEP 562 `__getattr__` (the package's own
`__version__` precedent) — `parsanol.TestRun`,
`parsanol.artifact.TestRun`, `is_dataclass()`, `fields()`, `asdict()`
unchanged; `dataclasses`/`inspect` import only when a caller names it.
`hashlib` imports inside `checksum_hex` (a bare `import parsanol` no
longer loads OpenSSL); `typing` sits under `TYPE_CHECKING`. Measured
on the branch, CPython 3.10.5, three rounds: parsanol **17.4-18.1 MB**
(shipped 19.3-20.0) beside ANTLR 4.13.2's 16.1-16.9 — −2.0 MB; the
premium +6.1-6.4 → +4.1-4.5 MB. Spec: `tests/test_load_gate.py`.

**Lever 2 — the mirror's OpenSSL on the load path — CLOSED by
measurement (python#95), and the engine-side route is dead.** Two ways
to take OpenSSL off the load leg were built and measured:

- *Engine-side verify at construction* (rs#818, a `parsanol_parg_load`
  C ABI entry running `from_json` — both checksum tiers, the gate every
  parse passes): loading the cdylib costs +0.4-1.2 MB and the load gate
  about as much again, so the load leg read **17.6-18.0 MB** — a wash
  against the mirror (17.4-18.1), for the price of loading the engine at
  construction (the package keeps its library lazy by design:
  `test_library_path_constructor_is_lazy_and_independent`). Not shipped;
  the draft closes with this receipt.
- *The builtin digest* (python#95): the mirror takes sha256 from the
  module `hashlib` itself falls back to without OpenSSL (`_sha2` since
  3.11, `_sha256` before; `hashlib` where neither exists — the same
  digest by construction, spec'd against `hashlib` on 3.9/3.10/3.12/3.13).

| row (CPython 3.10.5, three rounds) | peak RSS | premium |
|---|---|---|
| shipped 1.5.39.0 | 19.3-20.0 MB | +6.1-6.4 MB |
| python#94 (lever 1) | 17.4-18.1 MB | +4.1-4.5 MB |
| **python#95 (levers 1 + 2)** | **15.8-16.4 MB** | **+2.5-2.8 MB** |
| ANTLR 4.13.2, same interpreter | 16.3-16.5 MB | +2.7-3.1 MB |

**The edge is met on the load leg: 15.8-16.4 MB ≤ 17.3, at ANTLR's
parity.** "Unreachable without shipping less engine" is withdrawn.

**PUBLISHED (py 1.5.39.1, python#95 — the python patch over the 1.5.39
engine, a99691a; `publish.yml`, 2026-12-03).** A fresh venv, the wheel
from PyPI, ANTLR 4.13.2 beside it, CPython 3.10.5, three rounds, one
subprocess per row:

| row (the published wheel) | peak RSS | premium |
|---|---|---|
| **parsanol 1.5.39.1, `import` + `PargArtifact` + `entry_names`** | **15.3-15.5 MB** | **+2.0-2.8 MB** |
| ANTLR 4.13.2 runtime + the generated json lexer/parser | 15.8-16.0 MB | +2.5-3.3 MB |

**15.3-15.5 MB ≤ 17.3 — the RSS edge is met on the published wheel, at
ANTLR's parity.** The replay: the offset-bearing shape of `{"k": [1, 2,
"x"]}`, `run_tests` 18/18 ok, a tampered envelope rejected at load
(`checksum mismatch`), `TestRun` still a dataclass. The publish run's
ubuntu audit hit the upload race ("PyPI served 1.5.39.0" seconds after
the upload; macOS and Windows passed) and was re-queued once the index
served 1.5.39.1. Scratch consumer under `~/src/parsanol/scratch/` (the
day's `/tmp` scratch was wiped once mid-afternoon).
