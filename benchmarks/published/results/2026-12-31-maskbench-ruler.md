# The industry ruler — MaskBench (TTFM/TBM) and JSONSchemaBench vs xgrammar 0.2.9 and llguidance 1.11.0 (rs#1228) — 2026-12-31

The first parsanol receipt on the constrained-decoding industry ruler:
**MaskBench** (the isolated mask-computation benchmark inside
[guidance-ai/jsonschemabench](https://github.com/guidance-ai/jsonschemabench),
released 2025-01-21 with JSONSchemaBench, arXiv:2501.10868) — its
**TTFM** (time to first mask) and **TBM** (time between masks) metrics
over a deterministic sample of its JSON Schema task corpus, with the
validity counters next to the latency, alongside **xgrammar 0.2.9** and
**llguidance 1.11.0** in one session on one host.  It also refreshes
the same-host constrained table (the published competitor column cited
llguidance 1.9.1) and records the first end-to-end run of parsanol's
PARG `export` output into real engines.

## The ruler

MaskBench's `maskbench/README.md` defines the two metrics and the data:

* **TTFM** — time to first mask: grammar compilation for a schema; p75
  over every compilation that did not raise (timeouts count at 900 s).
* **TBM** — time between masks: one mask computation per token step
  (`compute_mask()` + `commit_token()` in
  `maskbench/maskbench/runner.py`); the table reports the distribution
  over every successful mask computation across all schemas.
* A **valid** instance must be accepted token-by-token; an **invalid**
  instance must be rejected at some token.  A schema *passes* when it
  compiles and has no validation error; accepting an invalid instance is
  an *invalidation error*.
* Data: 11,306 JSON Schema task files, 143,978,678 bytes; ~10k schemas,
  13,964 valid and 23,047 invalid instances; the default tokenizer is
  `unsloth/Meta-Llama-3.1-8B-Instruct` (128,256 ids); engines run
  single-threaded; the upstream host is a 96-thread Azure box (40-way
  parallelism: llguidance ~45 s, llama.cpp ~20 min, xgrammar ~80 min,
  Outlines ~130 min).
* The published upstream table (MaskBench README, 2025-03-27 rerun) is
  llguidance 0.7.10, xgrammar 0.1.17, llama-cpp-python 0.3.8,
  outlines-core 0.2.3 — for orientation: TTFM p75 1,534 µs (llg) /
  2,399,718 µs (xgr) / 621 µs (llama.cpp); TBM p50 46 / 9 / 17,021 µs;
  TBM p99 533 / 5,687 / 60,371 µs; compile errors 2,377 / 90 / 1,301;
  validation errors 20 / 1,408 / 2,850; invalidation errors 0 / 1,368 /
  649 over 11,306 schemas.

### What was fetched (pinned, hashes)

| input | value |
|---|---|
| repository | `https://github.com/guidance-ai/jsonschemabench` |
| commit | `9a94995b9279ae3af3aed4b2629172790b968d14` ("Add GRID engine to MaskBench (#15)") |
| task files | `maskbench/data/` — 11,306 files, 143,978,678 bytes (git tree listing captured; blob sha1 in the manifest) |
| licence | the repository carries **no LICENSE file** → the task files are fetched, not committed |
| tokenizer | `unsloth/Meta-Llama-3.1-8B-Instruct` `tokenizer.json` (17,209,920 B, sha256 `6b9e4e7fb171f92fd137b777cc2714bf87d11576700a1dcd7a399e7bbe39537b`), `tokenizer_config.json` (sha256 `4d18eae3017839b17cb3598f589b62ec212652d183582ee0fc33a4f1e8b3da67`), `config.json` (sha256 `073b48b1c601acd5e592000aaf13131055f26bb22e8fc71befced9b9213b6799`); `vocab_size` 128,256, `eos_token_id` 128,009 |
| committed sample manifest | `benchmarks/published/maskbench/manifest-200.json`, sha256 `93ddb41b016d02f12c0e0bacbb2e1f46ea94ec2837a11fcd3463856e4a81cd0d` |

### The deterministic sample (`manifest-200.json`)

The full corpus cannot be timed single-threaded on this host (upstream
needs 40 threads and ~80 minutes for xgrammar; one sampled schema alone
takes ~4–9.5 minutes of xgrammar compile here).  The harness therefore
runs a **deterministic, seeded, proportional, stratified sample** of
**200 of the 11,306 tasks** (2,420,587 bytes; 637 tests; 115,198
Llama-3.1 tokens across all test instances):

* 15 upstream splits, allocation proportional to split size (largest
  remainder, at least one per split): BFCL 18, Github_easy 34,
  Github_hard 22, Github_medium 35, Github_trivial 8, Github_ultra 3,
  Glaiveai2K 30, Handwritten 3, JME 2, JsonSchemaStore 9, Kubernetes 19,
  MCPspec 1, Snowplow 7, Synthesized 7, WashingtonPost 2;
* inside a split, files are ranked by
  `sha256("parsanol/maskbench-6-2/2026-12-31:<filename>")` ascending and
  the first k taken;
* every selected file’s git blob sha1, byte size and sha256 are in the
  manifest; `benchmarks/published/maskbench_sample.py select|fetch` rebuilds
  and verifies it; the README in `benchmarks/published/maskbench/` has the
  fetch recipe.

## Host and versions (this session)

| field | value |
|---|---|
| session | 2026-12-31T22:31:37+08:00 → 2026-12-31T23:16:25+08:00 (the MaskBench lane) |
| host | Ronalds-MacBook-Pro.local — macOS 14.1.1 (23.1.0), Apple M1 Max, 10 logical cores, 64 GB |
| load average at start (1/5/15 min) | 658.62 / 608.72 / 583.41 |
| load average during the lanes (1-min) | MaskBench lane 276–659 (leg 0 656→276, leg 1 276→290); grammar lane 210–234 (leg 0 210→219, leg 1 219→234); constrained refresh 213–236 |
| python | 3.11.15 arm64 (`/Users/mulgogi/src/parsanol/scratch/rs-6-2-maskbench/venv311/bin/python`; llguidance 1.11.0 requires ≥ 3.11) |

| component | version |
|---|---|
| parsanol (published wheel, PyPI) | **1.8.41.1** (engine 1.8.41.1 reports engine 1.8.41) |
| xgrammar (pip) | **0.2.9** |
| llguidance (pip) | **1.11.0** |
| jsonschema (pip, `[format]` extras) | 4.26.0 |
| tokenizers (pip) | 0.23.3 |
| numpy | 2.4.6 |
| torch / transformers (xgrammar's dependencies) | 2.16.0 / 5.27.1 |
| repository commit during the runs | `8dc2a80c1c6ec11294c0ba27b6d06455f068f2e0` (origin/main before the harness PR; the parsanol wheel is the published 1.8.41.1) |

The host is shared (load 210–659 from other jobs); every table's
headline is the **minimum over legs** (2 legs, engine order rotated per
leg), and both clocks are reported: **thread CPU** (the load-robust
comparator) and **wall** (MaskBench's own clock).  The per-leg stability
tables show thread CPU agrees within 1–2 % across legs while wall
inflates under load (e.g. xgrammar's TTFM p100 reads 5.38 s thread CPU
against 178.9 s wall).

## Method

`benchmarks/published/maskbench_bench.py` replicates
`maskbench/maskbench/runner.py` (`process_file`):

* per task, `compile_grammar(schema)` is timed (**TTFM**); a compile
  that raises is a compile error and contributes no TTFM sample;
* per instance, `json.dumps(data, indent=None, ensure_ascii=False)` is
  tokenized with the MaskBench tokenizer
  (`add_special_tokens=False`); for every token the mask is computed
  and the token committed, timed together (**TBM**);
* the loop stops at the first disallowed token (accepted = all tokens
  allowed); a valid instance not accepted is a validation error, an
  invalid instance accepted is an invalidation error;
* one subprocess per engine per leg (RSS isolation); the driver records
  load averages before/after each leg and the engine order.

Engine configuration (the upstream engines' own defaults):

* **xgrammar 0.2.9** — `TokenizerInfo` built from the tokenizer.json
  vocabulary exactly as `TokenizerInfo.from_huggingface` builds it
  (BYTE_LEVEL, `add_prefix_space=false`, stop `[128009]`);
  `GrammarCompiler(info, max_threads=1)`;
  `compile_json_schema(schema, any_whitespace=False, strict_mode=True)`
  (the upstream `XgrEngine` default); `GrammarMatcher(compiled)`;
  `fill_next_token_bitmask` + `accept_token`.
* **llguidance 1.11.0** — `LLTokenizer(tokenizer.json,
  eos_token=128009)`; `LLMatcher(tok, {"grammars": [{"json_schema":
  schema}]})` (the upstream `LlgEngine`); `fill_next_token_bitmask` +
  `consume_token`.  (The bare `LLTokenizer(path)` default eos is 128001;
  passing the HG tokenizer's 128009 is what `llguidance.hf.from_tokenizer`
  does.)
* **parsanol 1.8.41.1** — the published wheel; one PARG artifact per task
  lowered from the task's JSON Schema by the rs#1227 lowering
  (`parsanol::jsonschema::lower_to_json`, entry `main`), then
  `mask_open(artifact, "main", vocab)` over the decoded Llama-3.1
  vocabulary.  TTFM = lowering + `mask_open`; per token, `mask_step(h,
  b"")` at the first step of an instance and `mask_advance(h, text)` on
  each allowed token (the session's incremental advance — MaskBench's
  `compute_mask` + `commit_token` mapped to the engine's own stateful
  step).  See "The MaskBench JSON Schema lane — parsanol" below.

Tokenizer construction was verified bit-identical to the
`transformers`-based path (`--self-check`): xgrammar direct
`TokenizerInfo` vs `from_huggingface(AutoTokenizer(...))` — decoded
vocab equal, first mask byte-equal; llguidance `LLTokenizer(path,
eos_token=128009)` vs `hf.from_tokenizer(AutoTokenizer(...))` — masks
byte-equal (`scratch/rs-6-2-maskbench/out/selfcheck-{xgr,llg}.json`).

The **validity counter** re-validates every text a mask accepted
against the task's JSON Schema with the validator MaskBench's data was
built with (`jsonschema` Draft 2020-12 + `FORMAT_CHECKER`, as in
`maskbench/creation/add_tests.py`).

## Results — the MaskBench ruler (200-schema sample)

### Thread CPU (comparator), µs

| metric | llguidance 1.11.0 | xgrammar 0.2.9 |
|:---|---:|---:|
| TBM avg | 33.2 | 117.0 |
| TBM p25 | 9.04 | 2.25 |
| TBM p50 | 15.0 | 5.12 |
| TBM p75 | 32.5 | 21.4 |
| TBM p90 | 53.1 | 40.8 |
| TBM p95 | 79.9 | 69.8 |
| TBM p99 | 369.9 | 933.8 |
| TBM p99.9 | 1,308.0 | 12.2k |
| TBM p100 | 1,950.8 | 15.5k |
| TTFM avg | 983.0 | 71.5k |
| TTFM p25 | 541.5 | 934.5 |
| TTFM p50 | 688.0 | 1,719.2 |
| TTFM p75 | 991.9 | 10.5k |
| TTFM p90 | 1,702.2 | 35.9k |
| TTFM p95 | 2,716.1 | 155.8k |
| TTFM p99 | 6,068.9 | 2.16M |
| TTFM p99.9 | 8,690.2 | 5.38M |
| TTFM p100 | 8,690.2 | 5.38M |
| tokens | 53,367 | 59,481 |
| schemas | 200 | 200 |
| passing | 165 | 184 |
| compile error | 35 | 1 |
| validation error | 0 | 15 |
| invalidation error | 0 | 9 |

### Wall (MaskBench's clock), µs

| metric | llguidance 1.11.0 | xgrammar 0.2.9 |
|:---|---:|---:|
| TBM avg | 53.0 | 4,338.8 |
| TBM p25 | 9.04 | 2.25 |
| TBM p50 | 15.0 | 5.12 |
| TBM p75 | 33.5 | 22.2 |
| TBM p90 | 62.0 | 44.9 |
| TBM p95 | 170.0 | 92.8 |
| TBM p99 | 722.1 | 60.5k |
| TBM p99.9 | 2,733.0 | 764.4k |
| TBM p100 | 13.7k | 1.56M |
| TTFM avg | 1,441.0 | 2.70M |
| TTFM p25 | 555.8 | 1,111.2 |
| TTFM p50 | 818.4 | 3,705.8 |
| TTFM p75 | 1,705.3 | 352.3k |
| TTFM p90 | 3,230.2 | 1.38M |
| TTFM p95 | 4,374.6 | 5.12M |
| TTFM p99 | 8,961.9 | 99.74M |
| TTFM p99.9 | 9,770.5 | 178.87M |
| TTFM p100 | 9,770.5 | 178.87M |
| tokens | 53,367 | 59,481 |
| schemas | 200 | 200 |
| passing | 165 | 184 |
| compile error | 35 | 1 |
| validation error | 0 | 15 |
| invalidation error | 0 | 9 |

### Per-leg stability (thread CPU)

| leg | load 1-min before → after | engine | TBM avg | TBM p50 | TBM p99 | TTFM avg | TTFM p99 |
|---:|---|---|---:|---:|---:|---:|---:|
| 0 | 656 → 276 | llguidance | 33.3 | 15.0 | 369.9 | 995.9 | 6,533.2 |
| 0 | 656 → 276 | xgrammar | 117.4 | 5.12 | 933.8 | 71.5k | 2.16M |
| 1 | 276 → 290 | xgrammar | 117.0 | 5.42 | 951.1 | 72.7k | 2.18M |
| 1 | 276 → 290 | llguidance | 33.2 | 15.0 | 387.8 | 983.0 | 6,068.9 |

Legs agree on every validity outcome; thread CPU TBM averages agree
within 0.4 % (llguidance) and 0.3 % (xgrammar).

### Validity counters

| engine | compiled / schemas | valid tests accepted | invalid tests rejected | validation-error schemas | invalidation-error schemas | passing | legs agree |
|---|---:|---:|---:|---:|---:|---:|---|
| llguidance 1.11.0 | 165 / 200 | 213 / 213 | 354 / 354 | 0 | 0 | 165 | yes |
| xgrammar 0.2.9 | 199 / 200 | 214 / 238 | 375 / 399 | 15 | 9 | 184 | yes |

### Independent schema-validity counter (jsonschema Draft 2020-12 + FORMAT_CHECKER)

| engine | texts accepted by the mask | schema-valid | accepted but schema-invalid | ground-truth-valid instances rejected |
|---|---:|---:|---:|---:|
| llguidance 1.11.0 | 213 | 213 / 213 (100.00%) | 0 | 0 |
| xgrammar 0.2.9 | 238 | 214 / 238 (89.92%) | 24 | 24 |

Every text llguidance 1.11.0's mask accepted on this sample is
schema-valid; xgrammar 0.2.9 accepts invalid instances on 9 schemas and
blocks valid ones on 15 — the same profile the upstream MaskBench table
records for xgrammar (validation 1,408 / invalidation 1,368 of 11,306;
default strict mode ignores `allOf`/`minItems`/sibling keywords, per the
MaskBench README notes).  The sample's xgrammar invalidation schemas:
Github_easy---o81583, Github_hard---o58443, Github_medium---o19022,
o25771, o39168, o72205, JsonSchemaStore---jsbeautifyrc,
JsonSchemaStore---statamic.blueprint.schema, Synthesized---draft2019_09_
nonvalid_anyOf_id8_subschema1_not_2.

### Compile failures (the ruler's compile-error cell, auditable)

* **llguidance 1.11.0 — 35 / 200**: `oneOf` unsupported (9),
  `not`/`if`/`then`/`else`/`dependencies`/`uniqueItems`/`propertyNames`
  unimplemented (21), unknown `format` (3: html-selector, expose, byte),
  unsatisfiable schema (1), circular references with sibling keys (1).
  The complete list is in the harness JSON (`compile_failures()` in
  `maskbench_report.py` prints it).
* **xgrammar 0.2.9 — 1 / 200**: `JsonSchemaStore---ansible.json` — its
  pattern `^\{[\{%](.|[\r\n])*[\}%]\}$` is rejected by xgrammar's
  EBNF regex lexer ("Character class should not contain …").
* Upstream's profile (llguidance 2,377 / xgrammar 90 compile errors of
  11,306) has the same shape: llguidance is upfront about what it cannot
  compile; xgrammar falls back to a permissive grammar for unsupported
  keywords.

### xgrammar's TTFM tail on this sample

`Github_easy---o9925.json` (18,253 B schema) alone takes **5.38 s**
thread CPU (4–9.5 minutes wall under load 276–656) to compile; every
other sampled schema is ≤ ~1.2 s thread CPU.  This is MaskBench's
reported xgrammar TTFM tail (upstream p99 5.7 ms, p100 6.28 s, 241
timeouts at 900 s) reproduced on 200 schemas: the avg is 71.5 ms, the
median 1.72 ms.

## The MaskBench JSON Schema lane — parsanol 1.8.41.1

*Status: harness ready (`--parsanol-lowering batch:<run_parsanol_lower>`),
awaiting rs#1227 (JSON Schema → PARG lowering) on main.*  The lowering
helper (`benchmarks/published/runners/parsanol-lower/`, a Rust binary
depending on the workspace `parsanol` crate; it calls
`parsanol::jsonschema::lower_to_json` per schema and times the lowering
with wall and thread-CPU clocks in-process) and the parsanol adapter
(TTFM = lowering + `mask_open(artifact, "main", decoded-Llama-vocab)`,
TBM = `mask_step`/`mask_advance`) are committed; the 200-task run will be
appended here, in the same session shape, once the lowering lands.  The
lane's validity counter is the same jsonschema check above (100 %
schema-valid among accepted texts required).

Two facts that bear on the parsanol column:

* the parsanol vocabulary wire is `(id, decoded text)` strings;
  Llama-3.1's byte-level BPE has **1,352** single-byte/partial tokens
  whose decoded text is not valid UTF-8 (`tokenizer.decode([id])`
  renders them U+FFFD; 1,361 ids contain U+FFFD).  **0** tokens of the
  sample's 115,198-token test corpus are such tokens, and only 4 test
  instances are non-ASCII, so the MaskBench sample is unaffected; the
  grammar lane below shows where it does bite (non-ASCII conformance
  tests).
* `mask_open` rebuilds the vocabulary quotient trie per artifact: on
  the grammar lane it reads **~176 ms** thread CPU at the 128k
  vocabulary (on this loaded host) for a *tiny* grammar, i.e. the
  vocab-trie build dominates parsanol's TTFM for small schemas; a
  vocab-keyed trie cache across artifacts would take it out of TTFM.

## The export/grammar lane — PARG conformance corpus × `export` → real engines

Before the JSON Schema lowering lands, the same harness lane runs the
engine's `corpus/conformance/` PARG artifacts (embedded accept / reject
/ capture / shape tests) through the `export` + mask wire: parsanol on
the artifact itself vs **xgrammar on the exported xgrammar EBNF** vs
**llguidance on the exported llguidance Lark**.  31 of the 53
`corpus/conformance/*.json` artifacts export and carry tests on their
default entry; 22 are skipped — 20 by `export` itself (lookahead 6,
skip/trivia 5, lookbehind 2, non-ASCII fold 2, unicode category 2,
recursive 1, word boundary 1, state seed 1), `helper.json` (no
embedded tests) and `entries.json` (no `default_entry`).  Valid =
every token allowed and the input is a complete parse
(`is_completed()` / `is_accepting()` / `PargArtifact.parse`).

**The exported text is not directly consumable by the named targets**
(findings, each mechanical adaptation is in the harness and named):

1. xgrammar's `compile_grammar(ebnf)` wants the root rule named `root`
   (default `root_rule_name="root"`); the export names it
   `<entry>_entry` → the harness passes `root_rule_name` explicitly.
   With that, the EBNF target compiles **31/31** artifacts and **passes
   all 99 tests**.
2. llguidance 1.11.0's Lark lexes regexes only inside `/.../`: the
   export's bare character classes `[\x61-\x7a]` are a lexer error; a
   literal U+10FFFF range endpoint is rejected; a class containing `/`
   would close `/.../`; qualified rule names (`helper.code_entry`) are
   rejected; and even after wrapping classes in `/.../` (the harness's
   `adapt_lark_for_llguidance`), loops over single-character class
   lexemes (`([A-Z]|[a-z])+`) hit llguidance's parser item limit ("Too
   many items (limit 50000; mask)").  Result: 30/31 compile (imports.json
   fails on the dotted rule name), 27/31 pass; the 4 failing are
   any_binding / sparse_binding (item limit), string_span (item limit),
   imports (dotted name).

### Grammar lane — thread CPU µs (min over 2 legs; load 210–234)

| metric | parsanol 1.8.41.1 | llguidance 1.11.0 (exported Lark) | xgrammar 0.2.9 (exported EBNF) |
|:---|---:|---:|---:|
| TBM avg | 148.0 | 285.2 | 4,537.7 |
| TBM p50 | 9.46 | 53.9 | 8.12 |
| TBM p90 | 144.0 | 518.7 | 4,279.4 |
| TBM p99 | 2,306.7 | 2,203.0 | 52.0k |
| TBM p100 | 4,013.3 | 2,267.9 | 54.3k |
| TTFM avg | 175.8k | 963.2 | 3,431.6 |
| TTFM p50 | 171.3k | 871.5 | 215.3 |
| TTFM p99 | 220.7k | 1,981.5 | 48.4k |
| tokens | 209 | 223 | 264 |
| schemas | 31 | 31 | 31 |
| passing | 29 | 27 | 31 |
| compile error | 0 | 1 | 0 |
| validation error | 2 | 3 | 0 |
| invalidation error | 0 | 0 | 0 |

Wall (MaskBench's clock) minima: parsanol TTFM p50 258.2k µs, TBM p50
9.88 µs; llguidance TTFM p50 1,396 µs, TBM p50 75.6 µs; xgrammar TTFM
p50 315.8 µs, TBM p50 8.38 µs (its wall tail reaches 2.96 s at p100).

Validity: parsanol 52/60 valid tests accepted (2 schemas fail),
llguidance 51/58 (3), xgrammar 60/60; all three reject 39/39 invalid
tests (0 invalidation errors).

**The same defect breaks the benchmark JSON grammar — shipped in
1.5.18.0 (2026-11-24, rs#574 option A).**  `benchmarks/published/json-artifact.json`
itself declares `string = ( %x22 … %x22 ) as string` (a whole-string
`Named` span), so the official `constrained_decode_bench.py` grammar
hits the same kernel.  On the published 1.8.41.1 wheel with the
official bench vocabulary (256 single-char tokens + `zz` fillers):

* mask at prefix `{` allows only `[\t, \n, \r, ' ', '}']` — the opening
  `"` of an object key is masked out;
* mask at prefix `{"k` allows only token 34 (`"`) — no string-interior
  character;
* on the official 28-step `DOC` trajectory **10 of 28 steps disallow the
  trajectory's next byte** (40 of the 91 bytes overall: step 1 `"` after
  `{`, steps 11–16 `"value"`, …).

`constrained_decode_bench.py`'s parsanol branch only asserts the mask is
non-empty (`sum(1 for b in out if b) == 0` raises) and never checks the
trajectory token's bit — the xgrammar/llguidance branches refuse a
disallowed token — so every parsanol constrained-decoding receipt so far
measured this degenerate mask; the session-vs-stateless wire differential
tests pass because both oracles share the kernel and
`consumed_upto` is derived from the same `max_end_pos` (`{"k` →
`consumed_upto` 1).

Wheel bracket (pip, same artifact + vocabulary test): **1.5.16.0
(2026-11-23) has the string-interior behavior correct** (`{` allows `"`
id 34; `{"k` allows 32–299; 6 of the 91 DOC bytes were already
disallowed at other steps); **1.5.18.0 (2026-11-24, the first release
after commit `e9be231` "rs#574 option A: the string-scan shape — one
whole-string span on the wire") broken** (40 of 91), and broken in
1.5.20.0, 1.5.21.0, 1.7.1.0, 1.8.2.0 and 1.8.41.1.  The rs#1227 lowering
emits plain rules (no `as` captures), so the MaskBench JSON Schema lane is
not exposed; the harness checks the allowed bit, so any such regression
would surface as validity errors there.
`benchmarks/published/mask_allowance_check.py` reproduces the check (exit 1
on the published 1.8.41.1 wheel).

**Three parsanol mask-oracle findings from the grammar lane:**

* `string_span.json` (whole-string `Named` span,
  `string = ( %x22 *( … ) %x22 ) as string`): the mask at the empty
  prefix allows only 21 tokens, all of them complete quoted strings;
  the single `"` token (id 1) is masked out, and after the prefix `"`
  only tokens ending in `"` are allowed — so a multi-token string like
  `"plain"` cannot be generated even though `parse` accepts it.  After
  `"plain` (unterminated) the mask allows nothing.  Five of nine tests
  fail.  **Diagnosis**: the whole-string scan kernel
  (`parse_named_string_span_resumed`) bypasses the dispatch tail that
  records `max_end_pos` on a successful atom, so a probe whose input
  ends inside the string interior attributes zero progress past the
  boundary to a scan that consumed the opening quote.  `probe_current_scratch`
  then computes `exact_live = max_end > boundary` = false; the
  `Continue` branch prunes every child not containing the EOF quote
  and marks nothing — the token is masked out.  (`early_live` never
  fires either because the kernel returns the failure directly.)
  A normal grammar's partial token is live because its inner `Re`/`Str`
  atoms succeed and advance `max_end_pos`; the kernel hides them.
  This is an engine defect for triage (the fix direction: record the
  scan's progress `break_pos` into `max_end_pos` — or treat the
  `complete_quote` certificate as exact-live — when the kernel fails
  with `break_pos >= boundary`).  The rs#1227 lowering emits plain
  rules (no `Named` spans), so the JSON Schema lane is not affected.
* `unicode_hard.json` (non-ASCII tests): the Llama tokenizer's
  byte-fallback tokens decode to U+FFFD, so parsanol's `(id, text)`
  vocabulary cannot represent them; 3 valid non-ASCII tests fail the
  same way.  (This is the 1,352-token caveat above, in action.)

## Same-host constrained table refresh (llguidance 1.11.0, xgrammar 0.2.9)

`same_host_headtohead.py --lanes constrained --legs 2` in the same
Python 3.11 venv (parsanol 1.8.41.1, xgrammar 0.2.9, llguidance 1.11.0;
load 213–236; 28-step json trajectory):

| vocab | parsanol 1.8.41.1 | xgrammar 0.2.9 | llguidance 1.11.0 | verdict |
|---|---|---|---|---|
| 32k | **1.02 µs** | 1.15 µs | 7.50 µs | win vs xgrammar (1.12×), win vs llguidance (7.35×) |
| 128k | **1.58 µs** | 1.62 µs | 30.06 µs | parity vs xgrammar (0.97×), win vs llguidance (18.98×) |

Per-leg mask µs/token: 32k parsanol 0.92 / 1.12, xgrammar 1.17 / 1.12,
llguidance 7.54 / 7.46; 128k parsanol 1.33 / 1.83, xgrammar 1.83 / 1.42,
llguidance 26.75 / 33.38.  llguidance 1.11.0 at 128k reads 30.06 µs
against 21.54 µs cited for 1.9.1 in the full-matrix receipt (same
compiled trajectory; the 1.11.0 legs are 26.75 / 33.38).  **Read this
table with finding 3**: the json-artifact mask disallows 10 of the
28 trajectory bytes since 1.5.18.0 (the bench's parsanol branch never
checked them), so parsanol's per-step cost here is measured on a
degenerate mask.  Receipt:
[2026-12-31-maskbench-constrained-refresh.md](2026-12-31-maskbench-constrained-refresh.md).

**Superseded (rs#1241 fixed).**  The engine defect diagnosed above is
fixed in parsanol-rs#1248: the string-scan kernel records its progress
past the boundary, the completion certificate covers the kernel's exact
single-byte continuation set, and the quote-only root filter and child
prune are removed.  The corrected mask allows the opening `"` at `{`,
every id >= 32 at `{"k`, and all 28 trajectory steps; the masked
`string_span.json` walk passes 9/9.  Corrected-mask cost (candidate
build, host load 230-330): 32k 1.50 us/token overall (string-interior
steps 3.08 vs 0.67 degenerate; other steps 1.17 vs 1.08) and 128k
1.58 us/token (3.54 vs 0.88; 1.29 vs 1.25) -- the parsanol column of the
constrained-refresh table above is therefore **not** the corrected-mask
cell; see the rs#1241 receipt
[2026-12-31-mask-string-span-fix-1241.md](2026-12-31-mask-string-span-fix-1241.md).
The published-wheel re-measure follows the next all-runtimes train
(1.8.43).

## Findings

1. **The ruler is JSON Schema only.**  MaskBench's 11,306 tasks are
   JSON Schema tasks; upstream has no regex or Lark tasks.  The
   "regex / Lark / grammar lanes" are parsanol-side lanes: the export
   lane above (PARG artifacts → xgrammar EBNF / llguidance Lark), and
   a regex lane from MaskBench `pattern` values through rs#1227's
   `lower_regex_to_json` — the lowering helper's request protocol
   already takes a `regex` request, but the harness has no regex-lane
   task builder or report, so no regex-lane numbers are claimed here.
2. **`export` to the decoder-facing dialects is not consumable as-is**
   (see the four points in the grammar lane): xgrammar EBNF needs
   `root_rule_name`; llguidance Lark needs `/.../`-wrapped classes, an
   escaped U+10FFFF, `/` escaped inside classes, and valid rule names —
   and its single-character-class loops trip llguidance's parser item
   limit.  No test in the repo fed export output to the real engines
   before this round.
3. **parsanol's mask oracle rejects multi-token whole-string `Named`
   spans** — and the benchmark JSON grammar itself is one
   (`json-artifact.json`'s `as string`): mask at `{` rejects the key's
   opening `"`, at `{"k` rejects every interior character; 10 of the
   official 28-step trajectory bytes are disallowed.  Introduced in
   1.5.18.0 (2026-11-24, commit `e9be231`, rs#574 option A) and present
   through 1.8.41.1 (1.5.16.0 is correct).  Root cause:
   `parse_named_string_span_resumed` bypasses the `max_end_pos` update.
4. **The decoded-vocab contract cannot represent byte-level BPE partial
   tokens** (1,352 of Llama-3.1's 128,256 ids): harmless on the
   MaskBench sample (0 trajectory tokens), harmful for non-ASCII
   conformance inputs.
5. **parsanol's mask_open is the parsanol TTFM**: the per-artifact
   vocabulary trie build (~25 ms quiet at 128k; ~176 ms thread CPU on
   this loaded host) sits in `mask_open`, so tiny grammars pay it in
   full.  A vocabulary-keyed trie cache across artifacts would remove
   it from TTFM.
6. **xgrammar 0.2.9 keeps its TTFM tail and its default-strict-mode
   validity profile** (1 schema at 5.38 s thread CPU; 24 accepted texts
   schema-invalid / 24 valid instances rejected on 200 schemas);
   llguidance 1.11.0 is 100 % schema-valid on everything it accepts and
   has 0 validation/invalidation errors on the 165 schemas it compiles.

## Reproduce

```sh
# venv (Python >= 3.11: llguidance 1.11.0 dropped 3.10)
python3.11 -m venv /tmp/maskbench-venv
/tmp/maskbench-venv/bin/pip install -r benchmarks/published/requirements-maskbench.txt

# data + tokenizer (pinned manifest; fetch script verifies every sha256)
python3 benchmarks/published/maskbench_sample.py fetch \
  --manifest benchmarks/published/maskbench/manifest-200.json --out-dir /tmp/mb/data
# tokenizer.json / config.json / tokenizer_config.json: see
# benchmarks/published/maskbench/README.md (sha256s recorded in the receipt)

# the MaskBench ruler lane
/tmp/maskbench-venv/bin/python benchmarks/published/maskbench_bench.py \
  --lane maskbench --data-dir /tmp/mb/data \
  --manifest benchmarks/published/maskbench/manifest-200.json \
  --tokenizer-dir /tmp/mb/tokenizer \
  --engines llguidance,xgrammar --legs 2 --out-json /tmp/mb/results.json
/tmp/maskbench-venv/bin/python benchmarks/published/maskbench_report.py \
  --results /tmp/mb/results.json --data-dir /tmp/mb/data \
  --manifest benchmarks/published/maskbench/manifest-200.json

# the grammar lane (PARG conformance corpus × export)
/tmp/maskbench-venv/bin/python benchmarks/published/maskbench_bench.py \
  --lane grammar --artifacts-dir corpus/conformance \
  --tokenizer-dir /tmp/mb/tokenizer \
  --engines parsanol,llguidance,xgrammar --legs 2 --out-json /tmp/mb/grammar.json

# the trajectory-allowance regression pin (exits 1 on 1.8.41.1: 10 / 28)
/tmp/maskbench-venv/bin/python benchmarks/published/mask_allowance_check.py --steps 28

# the constrained refresh
/tmp/maskbench-venv/bin/python benchmarks/published/same_host_headtohead.py \
  --lanes constrained --legs 2 --python /tmp/maskbench-venv/bin/python \
  --out benchmarks/published/results/2026-12-31-maskbench-constrained-refresh.md \
  --json-out /tmp/mb/constrained.json

# once rs#1227 is on main: the parsanol MaskBench lane
(cd benchmarks/published/runners/parsanol-lower && cargo build --release)
/tmp/maskbench-venv/bin/python benchmarks/published/maskbench_bench.py \
  --lane maskbench --data-dir /tmp/mb/data \
  --manifest benchmarks/published/maskbench/manifest-200.json \
  --tokenizer-dir /tmp/mb/tokenizer \
  --engines parsanol,llguidance,xgrammar --legs 2 \
  --parsanol-lowering batch:benchmarks/published/runners/parsanol-lower/target/release/run_parsanol_lower \
  --out-json /tmp/mb/results.json
```

## Honesty clause

The host was heavily loaded throughout (load 210–659, shared with other
build/agent jobs): wall numbers are printed beside the thread-CPU
comparator and the per-leg stability tables are published so the load
effect is visible (xgrammar's TTFM p100 is 5.38 s thread CPU against
178.9 s wall).  The ruler run is the deterministic 200-schema sample,
not the full 11,306 tasks; the manifest pins every file and the
selection rule, and the full-corpus run is the upstream recipe.  Losses
are published as prominently as wins: xgrammar's TTFM tail (5.38 s on
one schema) is xgrammar's loss; llguidance's 35 compile errors are
llguidance's; parsanol's own losses — the whole-string mask defect, the
byte-level vocab caveat, the mask_open trie cost in TTFM, and the
export dialect gaps — are named above with their evidence.
