# The tree-sitter `grammar.json` → PARG importer — first tranche (rs#1232, 2026-12-31)

Status: **tool, coverage census and first-tranche artifacts committed** in
`tools/ts2parg/` (parsanol-rs#1232). `ts2parg.py` reads a tree-sitter grammar
(`grammar.json`, optionally `node-types.json`), emits a PARG edition-2
grammar source, compiles it to a sealed PARG artifact with the
`parsanol parg compile` compiler, and fails loudly by name on every
construct it does not model.

Host: shared macOS arm64 (Apple M1 Max), load averages 200–350 during the
tranche rounds. The five-grammar round wall was 1,072.7 s (the C grammar
compile alone ~10 min wall at a ~2% CPU share; the JSON round took 11.9 s).
The local HKT wall clock crossed midnight during the round; the UTC date is
still 2026-12-31. Per-case timeouts are a 3 s wall limit under that load and
are therefore an upper bound on a quiet host.

## Premise corrections (measured, not assumed)

1. The issue expects a 426-language pack. tree-sitter-language-pack **2.4.0**
   (xberg-io; `sources/language_definitions.json` +
   `sources/grammars.lock.json` at main, fetched 2026-12-31) pins **587
   languages**, 580 with a committed `grammar.json` and 7 generated upstream
   at build time (`groovy`, `hlsplaylist`, `likec4`, `tmuxf`, `vb6`, `vba`,
   `zathurarc`).
2. JavaScript, Python and Rust cannot lower mechanically: each declares an
   external scanner (`externals`: 11 / 14 / 17 tokens — `_automatic_semicolon`,
   `_indent`/`_dedent`, string content, …), which is C code the grammar
   cannot describe. The first tranche is **JSON, Clojure, Go, Java, Zig, C**
   — JSON as the 1:1 mapping case plus five popular grammars that lower
   without an external scanner.

## What was built

`tools/ts2parg/` (python3, stdlib only; the emitted `.parg` is the
reviewable source of truth, as with `parsanol/grammars/tools/antlr`):

- `ts2parg.py` — `lower` (grammar.json → PARG), `compile` (lower + compile
  to a sealed artifact via `parsanol parg compile`), `constructs` (the
  supported / named-unsupported vocabulary), `census` (lower every pinned
  grammar and write the coverage ledger).
- `fetch_pack.py` — fetch each pinned `src/grammar.json` (+ `node-types.json`)
  at its repo commit.
- `build_cases.py`, `oracle_dump.py` — corpus cases from the upstream
  `test/corpus/*.txt` plus 3 seeded mutations per valid case; oracle labels
  from tree-sitter-language-pack 2.4.0 through the tree-sitter Python
  binding 0.27.0 (`has_error`; PyPI has no 0.27.3 wheel).
- `run_parity.py` + `parg_batch.rb` — lower, compile and parse the round in
  one Ruby process (native parsanol gem 1.8.41.0).
- `assemble_tranche.py` — fold a round into `tranche/<language>/`
  (`<language>.parg`, `artifact.json`, `corpus.json`, `parity.json`) plus
  `tranche/manifest.json` (pins, hashes, headline parity).
- `shape_parity.py` + `shape_batch.rb` — the `--shape-captures` profile and
  the named-node shape comparison.
- `test_ts2parg.py` — 27 unit tests (regex lowering, lowering, named
  unsupported constructs, shape helpers, end-to-end compile+parse through
  the installed parsanol CLI): `Ran 27 tests ... OK` (28.7 s).
- `coverage/ledger.{json,md}` — the coverage census.
- `tranche/` — the first-tranche artifacts (3.4 MB).
- `README.md` — supported/unsupported constructs, semantic conversions,
  known gaps, pipeline and reproduction commands.

## Supported constructs and named failures

Supported: `STRING` literals (word-like keywords get boundary guards),
`PATTERN` regex (classes/ranges, negated classes, `\d \w \s \p{...} \P{...}`,
greedy/lazy bounded repetitions, groups, `(?i)`/`(?u)`, escapes, Unicode
categories and XID/ID/Alphabetic/White_Space properties), `TOKEN` /
`IMMEDIATE_TOKEN` (as `atomic` rules or synthesized `_ts_tokN` helpers),
`SEQ`/`CHOICE`/`REPEAT`/`REPEAT1`, `CHOICE(..., BLANK)` → `[ ... ]`,
`FIELD`/`ALIAS` (transparent), `PREC*` (transparent for acceptance),
`SYMBOL` refs with direct and indirect left recursion (each left-recursive
SCC collapses to one hub rule `hub = hub suffix / primary`), `extras` →
lazy `*?( trivia )` trivia prefixes with `glue trivia ...` (capture-free),
`word` + keyword extraction (`!( _ts_wordcont )` guards, `reserved`
exclusion), `EOF`/`"\0"` → `!( %x00-D7FF / %xE000-10FFFF )`.

Unsupported, each by name: `external_scanner`, `grammar_inheritance`,
`reserved_word_context`, `regex_lookaround`, `regex_class_set_op`,
`regex_posix_class`, `regex_property`, `regex_flag`, `regex_inline_flags`,
`regex_word_boundary`, `regex_parse`, `token_references_parser_rule`,
`extra_references_parser_rule`,
`left_recursion_cycle`/`left_recursion_no_suffix`/`left_recursion_no_primary`/
`left_recursion_nullable_suffix`, `unknown_rule_reference`, `node_type`,
`rule_name`.

## Coverage census

`coverage/pins.json` pins the 587 languages of tree-sitter-language-pack
2.4.0 (repo + commit + license from the pack metadata, fetched 2026-12-31;
`tree_sitter_pin` 0.27.1). 580 `grammar.json` files fetched; ledger:

| status | count |
|---|---:|
| lowered mechanically (no unsupported construct) | **267** (45.5% of 587, 46.0% of 580) |
| unsupported construct, named | 313 |
| `grammar.json` unavailable upstream | 7 |

Unsupported by first named construct: `external_scanner` 265
(`grammar_inheritance` 47, `reserved_word_context` 1 — a grammar with
several unsupported constructs is counted under the first one the converter
reports, externals being checked first).

## First tranche parity

Cases: the upstream `test/corpus` sections of each pinned grammar
(`grammar.json` sha256 verified equal to the packed grammar) plus 3 seeded
mutations per valid corpus case. Oracle: tree-sitter-language-pack 2.4.0
`has_error`. Parity = accept/reject agreement.

| language | rules (tok/parser) | parg / artifact | corpus | corpus agree | all cases | agree | false accept | false reject | timeout | stack |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| json | 14 (7/7) | 1.6 KB / 13 KB | 6 | 6/6 (100%) | 24 | 24/24 (100%) | 0 | 0 | 0 | 0 |
| clojure | 46 (8/38) | 6.7 KB / 37 KB | 110 | 109/110 (99.1%) | 440 | 433/440 (98.4%) | 4 | 3 | 0 | 0 |
| go | 123 (15/108) | 51.8 KB / 301 KB | 69 | 44/69 (63.8%) | 273 | 226/273 (82.8%) | 3 | 44 | 1 | 0 |
| java | 178 (25/153) | 63.6 KB / 376 KB | 109 | 70/109 (64.2%) | 436 | 349/436 (80.0%) | 1 | 86 | 15 | 289 |
| zig | 111 (6/105) | 23.4 KB / 172 KB | 9 | 4/9 (44.4%) | 36 | 22/36 (61.1%) | 1 | 13 | 0 | 0 |
| c | 198 (16/182) | 77.0 KB / 493 KB | 137 | 20/137 (14.6%) | 545 | 271/545 (49.7%) | 6 | 268 | 16 | 0 |

- **JSON is exact**: 24/24 (6/6 corpus, 18/18 mutations), 0 false accepts,
  0 false rejects.
- **Clojure** is near-exact: 109/110 corpus (one false reject,
  `ns_map_lit`), 4 false accepts on `::` keyword forms.
- **Java's 289 `stack` statuses are `SystemStackError` raised by the Ruby
  PARG runtime, not parse rejections** — concentrated in annotation
  (`@interface`, `@Annotation(...)`) and switch-pattern (`case ... ->`)
  constructs; without them Java acceptance would be far higher. They are
  recorded as their own status in `parity.json` (`stack`), counted inside
  `false_reject` (parg did not accept a valid input). The C, Go and Zig
  grammars have no `stack` statuses.
- **False rejects** are broad in C (declarations, statements, preprocessor,
  expressions, c23, macros), concentrated in expressions/literals/statements
  in Go and Zig. False accepts are low everywhere (1–6 per language).
- The 15 Java, 16 C and 1 Go timeouts are 3 s wall-clock expirations under
  host load 200–350 (the round's Ruby process ran at a 1–5% CPU share);
  re-run on a quiet host before reading them as complexity.

## Shape parity (JSON, the 1:1 mapping)

JSON carries no `ALIAS` node, no `word` keyword extraction; its only
`supertype` is the hidden `_value`. The other tranche grammars carry `ALIAS`
nodes (Go 24, C 155, Java 12, Zig 12, Clojure 8), `word` keyword extraction
and precedences, so they are measured on accept/reject parity only.

The `--shape-captures` profile wraps every non-SCC parser rule and named
token reference in a capture named `<rule>__<n>` (globally unique, because
PARG rejects duplicate capture names in one sequence); `shape_normalize`
strips the suffix and drops hidden types (leading `_`, `inline`,
`supertypes`) exactly as tree-sitter hides them from `named_children`.
Over the 6 valid JSON corpus cases, against the oracle's named-node preorder
(`tranche/json/shape.json`):

- **5/6 exact** named-node type sequence;
- **6/6 identical after discounting tree-sitter's `comment` named extras**
  (4 nodes in `json-main-006`): the PARG lowering glues trivia as
  capture-free input, so comments are not tree nodes;
- hidden supertype `_value` dropped on both sides;
- 0 errors.

## Provenance

- Pack: tree-sitter-language-pack 2.4.0, `tree_sitter_pin` 0.27.1;
  per-language repo, commit, license, `grammar.json` / `node-types.json`
  sha256, `.parg` sha256, artifact sha256 and internal checksum are recorded
  in `tools/ts2parg/tranche/manifest.json`.
- Oracle: tree-sitter-language-pack 2.4.0 via the tree-sitter Python binding
  0.27.0 (macOS arm64 wheel; `has_error`).
- Corpus: upstream `test/corpus` at each pinned rev (grammar.json sha256
  matched the packed grammar for all six).
- Runtime: parsanol Ruby gem 1.8.41.0 (`Parsanol::PARG::Parser` →
  `Compiler.compile` → `Artifact.from_json` → `parse`), one process per
  round, 16 MiB VM stack, 3 s per-case timeout.

## Reproduce

Commands are in `tools/ts2parg/README.md` (fetch → census → cases → oracle →
round → assemble → shape). Headline checks: `python3 -m unittest` in
`tools/ts2parg/` (27 tests); `ts2parg.py census` reproduces
`coverage/ledger.json`; `run_parity.py` + `assemble_tranche.py` reproduce
`tranche/`; `shape_parity.py --lang json` reproduces `tranche/json/shape.json`.

## Files

- `tools/ts2parg/ts2parg.py`, `README.md`, `test_ts2parg.py`,
  `fetch_pack.py`, `build_cases.py`, `oracle_dump.py`, `parg_batch.rb`,
  `run_parity.py`, `assemble_tranche.py`, `shape_parity.py`, `shape_batch.rb`
- `tools/ts2parg/coverage/{pins.json,ledger.json,ledger.md}`
- `tools/ts2parg/tranche/manifest.json` and
  `tools/ts2parg/tranche/{json,clojure,go,java,zig,c}/`
