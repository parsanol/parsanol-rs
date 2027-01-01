# The MaskBench front door: JSON Schema and regex lowering to PARG (rs#1227) — 2027-01-01

Status: **engine PR open** (parsanol-rs#1227, branch
`perf/rs-6-1-jsonschema`, rebased onto `origin/main` at `7008ff49`).
The MaskBench front door:
JSON Schema (the Draft 2020-12 construct subset the JSONSchemaBench /
MaskBench corpus uses, plus the draft-04/06/07 spellings the corpus
carries) and bare regexes lower to PARG source and a checksummed
`PargArtifact` usable by `SessionOracle` / `mask_open` and `parse` in
every runtime.

Host: shared macOS arm64 (Apple M1 Max, 10 cores), load averages
24.3–44.0 during the runs (census 27.2–44.0, lane bench 24.3). Timings
are thread CPU (`CLOCK_THREAD_CPUTIME_ID`); the census lowering pass
runs `MASK_BENCH_JOBS=16` worker threads (one task per thread CPU
clock), the lane bench is single-threaded, and the lane `mask_open` is
the minimum over 3 legs.

## What changed

`parsanol::jsonschema` (new module, `parsanol/src/jsonschema/`):

- **Pipeline**: JSON Schema → kind-partitioned value-language algebra
  (`node.rs`: strings and numbers as deterministic automata closed
  under union/intersection/complement; objects and arrays as unions of
  structural languages) → PARG expression tree (`expr.rs`: range
  normalization, JSON-character spellings, shared/interned rule names)
  → PARG source (`lower.rs`) → `parg::frontend::envelope::compile_source`
  → `PargArtifact`.
- **Public API**: `lower_source` / `lower_source_value` / `lower` /
  `lower_value` / `lower_to_json`, `regex_to_parg` / `lower_regex` /
  `lower_regex_to_json`; `LowerError::{InvalidSchema, Unsupported,
  Limit, Compile}` names every construct, schema pointer and budget.
- **Subset**: `type`, `properties`, `patternProperties`,
  `additionalProperties`, `required`, `propertyNames`,
  `minProperties`/`maxProperties`, `dependentRequired` / draft
  `dependencies` (array form), `items`/`prefixItems`/`additionalItems`,
  `minItems`/`maxItems`, `enum`, `const`, `allOf`/`anyOf`/`oneOf`
  (exactly-one only when branches are provably disjoint), `not` (scalar
  domains), `if`/`then`/`else`, `$ref`/`$defs`/`definitions` (pointer,
  anchor and recursive references), dialect resolution via `$schema`;
  string `minLength`/`maxLength`, `pattern`, and the 2020-12
  `FORMAT_CHECKER` formats (`date`, `date-time`, `time`, `email`,
  `idn-email`, `hostname`, `ipv4`, `ipv6`, `uuid`, `json-pointer`,
  `uri`, `uri-reference`; unknown formats stay annotations, checker
  formats not lowered fail loudly); number bounds (numeric and draft-04
  boolean forms), `type: integer` (draft-06+ accepts integral values
  like `1.0`/`1e2`; draft-04 rejects fraction/exponent tokens like
  python-jsonschema's `int`), `multipleOf: 1`.
- **Regex**: `regex-syntax` HIR → NFA → deterministic automaton (Python
  `re` search semantics for `pattern`, including `$` before a final
  newline and Unicode `\b`). PEG-deterministic patterns (literals,
  classes, counted repetitions, `^`/`$` anchors) render directly from
  the HIR — `{162}` stays a counted repetition instead of a
  164-state reset chain, which both shrinks the grammar and keeps the
  PARG compiler's recursive rule-tree walk bounded. Look-around and
  backreferences are rejected by name.
- **Objects**: an object without dependent requirements or property-
  count bounds is one order-free entry repetition rather than a
  recursive state machine, so parser call depth does not grow with the
  key count (the 160-property `Github_ultra---o9981` object chain used
  to exceed the parser's depth-1000 limit). Required property names are
  positive lookaheads over a top-level member scanner that skips
  entries with the object's own entry menu (not a 2^N seen-bits table;
  and not a generic JSON scanner, whose branches would leak arbitrary
  value starts into the mask); the base body still validates every
  member and its value. Objects with neither `patternProperties` nor
  `propertyNames` exclude declared names from the additional-properties
  entry by a negative lookahead over the exact key spellings (shared
  per-character JSON spelling rules), not a per-character classifier
  trie. `dependentRequired` / property-count objects keep the per-state
  machine.
- **Mask fidelity**: literals are emitted as one single-character PARG
  atom per character, so the mask oracle can split a keyword/enum
  across vocabulary tokens (`true` with byte tokens, etc.). A unit test
  pins the allowed mask at the boolean value start and at the required
  object's value position; the lane trajectory asserts the allowed bit
  at every step for both the prefix and incremental APIs.
- **Compact classes**: a multi-range class is emitted as one PARG class
  node using the additive `%x{lo-hi,lo,lo-hi…}` spelling (the frontend
  class node already carried a range list; it compiles to one regex
  atom). This keeps the huge Unicode/JSON-escape classes (`\w` and its
  complement) orders of magnitude under the engine's 16-bit parser-cache
  atom index, and lowering runs ~3× faster on the census.
- **Grammar shape**: every emitted rule is declared `glue` — the
  artifact is a recognizer (valid/invalid), never a capture tree — so
  edition 2 skips its Named-capture wrapping.
- **The 16-bit atom limit**: the engine's parser cache keys atoms as a
  `u16`, so a compiled grammar over 65,535 atoms aliases cache entries
  and parses non-deterministically. During the census this was the root
  cause of the Strict-only rejects on `Github_ultra---o4826` and
  `Github_hard---o47670` (different grammar shapes crossed the limit
  differently). Compact multi-range classes keep lowered grammars well
  under it (the representative `\w`-heavy schemas compile to 13–24k
  atoms) and a 60,000-atom budget fails loudly as `Limit` instead of
  producing an artifact the engine cannot parse correctly.
- **Loud failure on recursive intersections**: object/array
  intersections that hit a recursive-`$ref` intersection return
  `Unsupported` (`allOf over a recursive $ref`) instead of dropping the
  object/array kind; the IPv6 uncompressed 8-group form was also fixed
  (it counted 7 groups before, rejecting valid 8-group addresses).
- **Budgets** (fail loudly as `Limit`): schema JSON 128 KiB, grammar
  8,192 rules, compiled atoms 60,000 (the engine's parser cache indexes
  atoms in 16 bits), PARG source 2 MB, per-object state budget 4,096
  rules / 10 tracked required names, DFA caps (4,096 string states,
  200,000 number states), number exponent/significand budgets.
- **Doors**: C ABI `parsanol_jsonschema_to_parg` /
  `parsanol_regex_to_parg` (panics caught and returned as errors) with
  `parsanol-ffi` exports and header declarations; wasm
  `jsonschemaToParg` / `regexToParg`.

## Differential conformance

Oracle: the validator the JSONSchemaBench / MaskBench dataset carries
its verdicts from — Python `jsonschema` 4.23.0 `validator_for(schema)`
with the 2020-12 `FORMAT_CHECKER`. The committed sample lives at
`parsanol/tests/fixtures/jsonschema/maskbench_sample.jsonl` (158 tasks,
every 70th MaskBench file, `guidance-ai/jsonschemabench` commit
`9a94995b9279ae3af3aed4b2629172790b968d14`), generated by
`make_sample.py`.

| run | tasks | lowered | unsupported | instances | mismatches |
|---|---:|---:|---:|---:|---:|
| committed sample (CI) | 158 | 135 | 23 | 482 | **0** |
| full MaskBench census | 11306 | 9712 | 1594 | 32603 | **0** |

9795 census tasks carry test instances.

Unsupported-construct table (full census):

```
   18  limit: grammar size
  331  limit: object with many required/dependent property names
   74  limit: schema size
    1  unsupported: $ref external
   12  unsupported: allOf over a recursive $ref
   35  unsupported: anyOf of a recursive $ref with another schema
    3  unsupported: format duration
    2  unsupported: format iri
   10  unsupported: format regex
    1  unsupported: format relative-json-pointer
    2  unsupported: format uri-template
   19  unsupported: keyword `contains`
   32  unsupported: keyword `dependencies`
    1  unsupported: keyword `dependentSchemas`
   88  unsupported: keyword `multipleOf`
    2  unsupported: keyword `unevaluatedProperties`
  104  unsupported: keyword `uniqueItems: true`
   31  unsupported: not over an array schema
  244  unsupported: not over an object schema
   35  unsupported: not over length-bounded strings
    1  unsupported: numeric enum value 1e+308 is outside the lowering range
  529  unsupported: oneOf with overlapping branches
   15  unsupported: pattern: unsupported syntax/construct
    3  unsupported: patternProperties: unsupported syntax/construct
    1  unsupported: string DFA limit
```

Lowering latency (thread CPU, per lowered schema):

| run | mean | p50 | p95 | p99 | max |
|---|---:|---:|---:|---:|---:|
| sample (n=135; `MASK_BENCH_JOBS=8`, load 25–27) | 24.6 ms | 5.4 ms | 123.5 ms | 439.5 ms | 440.7 ms |
| census (n=9712) | 32.5 ms | 6.7 ms | 116.3 ms | 356.8 ms | 17774.0 ms |

Census slowest schemas (`Github_medium---o65507` (17774.0 ms), `Github_hard---o79409` (6235.6 ms), `JsonSchemaStore---galaxy` (3060.8 ms)).

## The JSON Schema lane bench

`json_schema_lane_bench` (`PARG_JSONSCHEMA_BENCH=1`) lowers a
representative 10-property schema (integer bounds, patterned/length
string, email and date-time formats, enum, boolean, number bounds,
array items, object `additionalProperties`, `required`,
`additionalProperties: false`) and measures:

| measurement | value |
|---|---:|
| `lower_value` (lowering + PARG compile + artifact load) | 154060.3 µs |
| artifact JSON | 273734 B |
| PARG source | 48147 B |
| `SessionOracle::open_with_vocab`, 32k vocab (min of 3) | 14653.7 µs |
| `SessionOracle::open_with_vocab`, 128k vocab (min of 3) | 40407.6 µs |
| mask step `mask_for_wire_into`, 32k (mean / p50 / p95 / max, n=190) | 1111.61 / 126.46 / 7583.25 / 10095.79 µs |
| mask step `mask_for_wire_into`, 128k | 1076.49 / 124.08 / 7422.42 / 11318.46 µs |
| incremental `mask_advance_into`, 32k (mean / p50 / p95 / max) | 1102.28 / 121.67 / 7544.88 / 8034.25 µs |
| incremental `mask_advance_into`, 128k | 1095.56 / 114.54 / 7286.88 / 9313.71 µs |
| peak RSS | 201392 KiB |

The trajectory asserts positive content: every next character token is
present in the emitted mask wire at each step, and the final document
parses through the artifact's `main` entry.

## Verification

- `cargo test -p parsanol --lib jsonschema -- --test-threads=1`:
  42 passed / 0 failed (module unit tests, including the C ABI
  lowering test, the draft-04 lexical-integer pins, the long bounded
  `{162}` regex regression, the required-lookahead top-level semantics
  pin, the mask literal/lookahead exactness pin and the `mask_open`
  end-to-end test).
- `committed_maskbench_sample_is_differentially_exact` (release):
  158 tasks, 135 lowered / 23 unsupported (pinned), 482 instances,
  0 mismatches; lowering mean 24.6 ms, p50 5.4 ms (load 25–27).
- `parg::frontend::tests::multi_range_hex_class_lexes_as_one_token`:
  pass (the additive `%x{…}` class lexes as one token and malformed
  braces are rejected).
- `full_maskbench_census` (release, `MASK_BENCH_DIR` set): 32603
  instances, 0 mismatches; labels above.
- `json_schema_lane_bench` (release, `PARG_JSONSCHEMA_BENCH=1`):
  pass; numbers above (both `mask_for_wire_into` and
  `mask_advance_into` assert the trajectory's next token is allowed at
  all 190 steps).
- `cargo fmt --all -- --check` clean; clippy clean on the new module
  and its tests (`cargo clippy -p parsanol --lib --tests` reports only
  five pre-existing `nonminimal_bool` findings in
  `portable/bytecode/vm.rs` and `portable/parser/mod.rs`, untouched by
  this PR).
- Format semantics were differentially probed against the checker
  during development: ~3.5k strings per format, 0 disagreements
  (`probe_formats.py`, scratch).

## Known limits

- **Named unsupported constructs** (counted in the table above):
  `uniqueItems: true`, `contains`/`minContains`/`maxContains`,
  `dependentSchemas`, `unevaluatedProperties`/`unevaluatedItems`,
  `$dynamicRef`/`$recursiveRef`, `multipleOf` other than 1, `oneOf`
  with overlapping branches, `not` over object/array/length-bounded
  string schemas, external `$ref`s, intersections of a recursive
  `$ref` with another schema (`allOf over a recursive $ref`), regex
  look-around/backreferences/byte-mode classes, checker formats not
  listed above (`iri`, `duration`, `regex`, `uri-template`, …), object
  schemas with more than 10 tracked required/dependent property names
  (objects with `dependentRequired` or `minProperties`/`maxProperties`
  keep the per-state machine), and the size budgets (schema > 128 KiB,
  > 8,192 grammar rules, > 60,000 compiled atoms, > 2 MB PARG source).
- **Number exactness**: bounds are compared as exact decimals and the
  exponent/significand budgets decide via interval; where the interval
  is ambiguous the grammar under-accepts rather than over-accepts.
  Python's float oracle can differ at 2^53-scale boundaries; the
  grammar follows the decimal value of the JSON token.
- **JSON text**: instances are matched over JSON text spellings
  (escapes, `\uXXXX`, surrogate pairs) — all spellings of a decoded
  string are accepted. Duplicate object keys are not distinguished;
  lone surrogates are outside the decoded-character universe.
- **Parser semantics**: emitted grammars rely on ordered choice and
  are PEG-deterministic by construction; the direct regex subset is
  restricted to shapes where PEG greedy matching equals Python
  `re.search`.
- The MaskBench harness / xgrammar head-to-head is the follow-on
  (this PR lands the front door: lowering + differential conformance +
  lane measurements).

## Reproduce

```sh
# unit tests
cargo test -p parsanol --lib jsonschema -- --test-threads=1
# committed differential sample (CI)
cargo test --release -p parsanol --test jsonschema_conformance -- \
  --nocapture committed_maskbench_sample_is_differentially_exact
# full MaskBench census (needs the MaskBench data directory)
MASK_BENCH_DIR=/path/to/jsonschemabench/maskbench/data MASK_BENCH_JOBS=16 \
  cargo test --release -p parsanol --test jsonschema_conformance -- \
  --nocapture full_maskbench_census
# JSON Schema lane bench (corpus lowering stats come from the census;
# set PARG_JSONSCHEMA_BENCH_CORPUS=1 to repeat the lowering pass here)
PARG_JSONSCHEMA_BENCH=1 MASK_BENCH_DIR=/path/to/jsonschemabench/maskbench/data \
  cargo test --release -p parsanol --test jsonschema_conformance -- \
  --nocapture json_schema_lane_bench
```
