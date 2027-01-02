# ts2parg — tree-sitter `grammar.json` → PARG importer

`ts2parg.py` reads a tree-sitter grammar (`grammar.json`, optionally
`node-types.json`) and emits a PARG edition-2 grammar source; `compile`
also lowers and compiles it to a sealed PARG artifact with the
`parsanol parg compile` compiler. The emitted `.parg` stays the single
reviewable source of truth, as with `parsanol/grammars/tools/antlr`.

```sh
python3 tools/ts2parg/ts2parg.py lower  grammar.json --node-types node-types.json -o out.parg
python3 tools/ts2parg/ts2parg.py compile grammar.json -o artifact.json --parg out.parg
python3 tools/ts2parg/ts2parg.py constructs          # supported / named-unsupported list
python3 tools/ts2parg/ts2parg.py census --pack DIR --pins coverage/pins.json -o coverage/ledger.json --md coverage/ledger.md
```

First-tranche pipeline (JSON, Go, C, Java, Zig, Clojure):

```sh
python3 tools/ts2parg/fetch_pack.py --pins coverage/pins.json --out pack --node-types
python3 tools/ts2parg/build_cases.py --sources DIR --out cases.json
python3 tools/ts2parg/oracle_dump.py --cases cases.json --out oracle.json
python3 tools/ts2parg/run_parity.py --grammars pack --cases cases.json --oracle oracle.json --out-dir round
python3 tools/ts2parg/assemble_tranche.py --round-dir round --grammars pack --cases cases.json \
        --oracle oracle.json --pins coverage/pins.json --tranche tools/ts2parg/tranche
python3 tools/ts2parg/shape_parity.py --grammar pack/json/grammar.json --node-types pack/json/node-types.json \
        --cases cases.json --oracle oracle.json --lang json --out tools/ts2parg/tranche/json/shape.json
```

`build_cases.py` reads `<sources>/<language>/test/corpus/*.txt` (the grammar
repos checked out at the pinned revs) and adds three seeded mutations per
valid case; `oracle_dump.py` labels every case with the tree-sitter oracle
(tree-sitter-language-pack 2.4.0 via the tree-sitter Python binding 0.27.0,
`has_error`); `run_parity.py` lowers, compiles and parses in one Ruby process
(`parg_batch.rb`); `assemble_tranche.py` folds the round into the committed
`tranche/` layout; `shape_parity.py` + `shape_batch.rb` run the
`--shape-captures` profile and compare the capture preorder to the oracle's
named-node preorder.

Shape profile: `--shape-captures` names every capture `<rule>__<n>` (globally
unique, because PARG rejects duplicate capture names in one sequence) and
wraps every non-SCC parser rule and named token reference. `shape_normalize`
strips the suffix and drops hidden types (leading `_`, the grammar's `inline`
and `supertypes` lists) exactly as tree-sitter hides them from
`named_children`.

## Supported constructs

| tree-sitter | PARG |
|---|---|
| `STRING` literals | `"..."` (word-like keywords get a boundary guard) |
| `PATTERN` regex | PARG expression: classes → `%x` ranges (or `\d`/`\w`/`\s`/`%c{...}`/`%p{L}` when the set matches), repetitions → `*`/`1*`/`n*m`, groups, alternations |
| `TOKEN` / `IMMEDIATE_TOKEN` rule | `atomic` PARG rule (no trivia inside); an inline `TOKEN` in a parser rule becomes a synthesized `atomic _ts_tokN` helper |
| `EOF` | `!( %x00-D7FF / %xE000-10FFFF )` |
| `SEQ` / `CHOICE` / `REPEAT` / `REPEAT1` | juxtaposition / ordered choice `/` / `*( ... )` / `1*( ... )` |
| `CHOICE(..., BLANK)` | `[ ... ]` optional |
| `FIELD` / `ALIAS` | transparent (they name tree nodes, not the language) |
| `PREC` / `PREC_LEFT` / `PREC_RIGHT` / `PREC_DYNAMIC` | transparent for acceptance; left-recursive SCC suffix order keeps the declaration order that encodes precedence tiers |
| `SYMBOL` refs, direct + indirect left recursion | rule references; each left-recursive strongly connected component is collapsed to one hub rule written in PARG's direct form `hub = hub suffix / primary` |
| `extras` | `trivia = <one extra unit>`; every token position gets a lazy `*?( trivia )` prefix; rules referenced by trivia are declared `glue` so edition-2 captures stay clean |
| `word` + keyword extraction | keyword literals get `!( _ts_wordcont )`; the word token excludes the `reserved` global keyword set |
| regex properties | Unicode general categories (`%p{...}`), `XID_Start`/`XID_Continue`/`ID_Start`/`ID_Continue` (range table computed from Python's `str.isidentifier`), `Alphabetic` (`%c{alpha}`), `White_Space` (`\s`), `Control` (`Cc`), `Number` (`N`) |

## Unsupported constructs (fail loudly by name)

`ts2parg constructs` prints the exact vocabulary. The main ones:

- `external_scanner` — `externals` is non-empty (external scanner tokens are
  C code; e.g. Python's `_indent`/`_dedent`, JavaScript's
  `_automatic_semicolon`, Rust's string content).
- `grammar_inheritance` — `inherits` is present (the grammar is not
  self-contained).
- `reserved_word_context` — a `RESERVED` node (contextual reserved-word set).
- regex: `regex_lookaround`, `regex_class_set_op` (`&&`/`--`/`~~`),
  `regex_posix_class`, `regex_property` (a property outside the supported
  set), `regex_flag` (`(?x)`/`(?U)`), `regex_word_boundary`, `regex_parse`.
- `left_recursion_cycle` / `left_recursion_no_suffix` /
  `left_recursion_no_primary` / `left_recursion_nullable_suffix`.
- `extra_references_parser_rule`, `token_references_parser_rule`,
  `unknown_rule_reference`, `node_type`, `rule_name`.

A grammar with any of these is reported as unsupported in the census with
the first construct name and the offending rule/detail.

## Semantic conversions (what is not a pure transliteration)

- **Ordered choice for the lexer's maximal munch.** tree-sitter's choice is
  unordered; PARG's is ordered. At every choice the branches are stably
  reordered so a branch whose leading token can match a *longer* string is
  tried first (literal prefix extension, pattern first-set + minimum length,
  common-prefix remainder comparison), and a branch that expects a token is
  tried before a branch that would skip trivia there (`prefers_immediate`).
- **Trivia is lazy.** `[ trivia ]` (greedy optional) eats newlines that are
  grammar tokens (Go's `\n` statement terminator). The converter emits
  `*?( trivia )` (lazy single-unit repetition) before every token instead:
  it tries the token at the current position first and only skips trivia
  until the token matches, matching tree-sitter's separator behaviour.
- **Immediate tokens.** A token position whose token is `IMMEDIATE_TOKEN`
  (or a rule whose first token is) gets no trivia prefix at all.
- **Left-recursive SCCs collapse into one hub rule.** tree-sitter
  expression families are mutually left-recursive through a supertype
  (`_expression` → `binary_expression` → `_expression`). PARG only rewrites
  *direct* left recursion, so every SCC is rewritten to
  `hub = hub <suffixes> / <primaries>` where suffixes are the remainders of
  the SCC-headed alternatives and primaries the non-SCC-headed ones. The
  supertype rule is used as the hub when there is one. Non-hub SCC members
  referenced from outside the SCC are aliased to the hub (warning
  `left_recursion_member_alias`), otherwise they are dropped.
- **EOF / `\0`.** A `"\u0000"` string literal (the EOF idiom, e.g. Go's
  `terminator = choice(newline, ';', '\0')`) becomes the PARG end-of-input
  predicate `!( %x00-D7FF / %xE000-10FFFF )`.
- **Trivia is capture-free via `glue`.** Without a `skip = trivia`
  declaration the trivia references are wrapped by edition-2 implicit
  captures; `glue trivia <extra rules>` keeps them out of the tree.
- **Pattern alternation order.** Within a token pattern, alternation is
  longest-first by the same `extends` relation (e.g. `a|ab` → `"ab" / "a"`).

## Known gaps (not hidden)

- Precedence/associativity of binary operators is encoded by PARG's
  left-recursion tiers in declaration order; the parse *tree* for an
  expression can differ from tree-sitter's (acceptance is unaffected).
- Dynamic precedence (`PREC_DYNAMIC`) ambiguity resolution is not modelled
  (PEG has no GLR lookahead); two valid parses resolve to the first branch.
- `IMMEDIATE_TOKEN` semantics are exact at the token boundary (no trivia
  prefix) but a token inside an immediate-bearing rule is matched without
  trivia only at positions the converter identified as immediate.
- Tree shape is compared to tree-sitter only where the mapping is 1:1:
  JSON (no `ALIAS`, no `word` keyword extraction; its single `supertype`
  is the hidden `_value`). Measured: 5/6 valid corpus cases identical
  named-node preorder, 6/6 after discounting tree-sitter's `comment` named
  extras (PARG lowering glues trivia as capture-free input). The other
  tranche grammars carry `ALIAS` nodes (Go 24, C 155, Java 12, Zig 12,
  Clojure 8), `word` keyword extraction and precedences, so they are
  measured on accept/reject parity only.

## Coverage census

`coverage/pins.json` pins the 587 languages of tree-sitter-language-pack
2.4.0 (repo + commit + license from its `sources/language_definitions.json`
and `sources/grammars.lock.json`, fetched 2026-12-31). `fetch_pack.py`
downloads each `src/grammar.json`; `ts2parg census` writes
`coverage/ledger.json` + `coverage/ledger.md`: **267 lowered**, 313
unsupported with a named construct (`external_scanner` 265,
`grammar_inheritance` 47, `reserved_word_context` 1), 7 `grammar.json`
unavailable upstream.

## Tranche

`tranche/<language>/` holds the first-tranche outputs (JSON, Go, C, Java,
Zig, Clojure): `<language>.parg`, `artifact.json`, `corpus.json`, `parity.json`
(accept/reject agreement against the tree-sitter oracle from the upstream
`test/corpus` files + seeded mutations), `shape.json` + `shape.parg` for the
1:1 shape profile (JSON), and `tranche/manifest.json` (pins, hashes, headline
parity).

| language | corpus | corpus agree | all cases | agree | false accept | false reject | timeout | stack |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| json | 6 | 6/6 (100%) | 24 | 24/24 (100%) | 0 | 0 | 0 | 0 |
| clojure | 110 | 109/110 (99.1%) | 440 | 433/440 (98.4%) | 4 | 3 | 0 | 0 |
| go | 69 | 44/69 (63.8%) | 273 | 226/273 (82.8%) | 3 | 44 | 1 | 0 |
| java | 109 | 70/109 (64.2%) | 436 | 349/436 (80.0%) | 1 | 86 | 15 | 289 |
| zig | 9 | 4/9 (44.4%) | 36 | 22/36 (61.1%) | 1 | 13 | 0 | 0 |
| c | 137 | 20/137 (14.6%) | 545 | 271/545 (49.7%) | 6 | 268 | 16 | 0 |

Shape (JSON): 5/6 exact, 6/6 ignoring the `comment` named extras; the
hidden supertype `_value` is dropped on both sides. Receipt:
`benchmarks/published/results/2026-12-31-tree-sitter-importer.md`.
