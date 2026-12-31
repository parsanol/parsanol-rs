# The interpreter's walker lanes: the warm-up front door and the per-parse diet (rs#1100)

Since rs#1081 (engine 1.8.24) a static grammar's parses at or above
8 KiB take the compiled front door to the bytecode VM: the interpreter
lane on the JSON corpus read 0.0229 µs/B (the VM's 0.020; tree-sitter
0.032). Three lanes still ran the recursive walker at its own rate:
sub-8 KiB inputs (doc2, 1,507 B, 0.1175 µs/B), dynamic/stateful
grammars (the compiled program declines them), and VM refusals /
budget overruns (the walker fallback). This round measures the three
lanes, derives the bound, and lands the levers whose floor is below
the old number: the per-grammar warm-up front door and a per-parse
construction diet.

Host: Apple M-series, macOS 14.1.1 (Darwin 23.1.0), rustc 1.98.0
(Homebrew), **shared host** (load average 270–400 throughout: the
absolute numbers swing 2–3× run to run; the interleaved protocol
carries the comparison). Harness:
`benchmarks/published/runners/parsanol/examples/measure.rs` (lanes, sweep,
state, fail, budget), the `run_parsanol` runner (min-of-15, 3
interleaved runs per arm, plus the new `CPUTOTAL` process-CPU line),
base = `origin/main` `e1d4943` (1.8.26).

## 1. The three lanes, measured

JSON grammar: 114 atoms → 155 VM instructions. Cold compile 0.83–0.91
ms (min-of-3; 1.53 ms in one loaded run), `grammar.clone()` 1.8–2.2 µs,
`ParserAnalysis::compute` 1.5–1.7 µs.

Base `e1d4943` (min-of-15 ns, µs/B in parentheses):

| doc | bytes | VM lane | interpreter lane (front door) | walker-only | `new` construction |
|---|---|---|---|---|---|
| doc0 | 13,290 | 323,208 (0.0243) | 379,916 (0.0286) | 1,120,625 (0.0843) | 47,541 |
| doc1 | 281,181 | 6,255,334 (0.0222) | 6,882,583 (0.0245) | 86,150,375 (0.3064) | 414,292 |
| doc2 | 1,507 | 42,042 (0.0279) | 172,667 (0.1146) | 171,084 (0.1135) | 37,958 |
| doc3 | 151,823 | 3,229,583 (0.0213) | 3,440,708 (0.0227) | 15,205,625 (0.1002) | 257,792 |

That walker-only column is `new_with_cache(for_input)`, whose
`rollback_on_failure = cache.is_empty() = true` is the fresh-parse
rollback path, not `new`'s (`rollback_on_failure = false`). The
`with_analysis` walker lane (same semantics as `new`, front door off)
measured after the change: 1,053,458 (0.0793) / 162,146,666 (0.5767) /
161,250 (0.1070) / 20,576,875 (0.1355) — doc1 is a superlinear outlier
(the recursive engine's own shape on that document).

Lane 1 — sub-8 KiB inputs (slices of doc1, min-of-15, base):

| bytes | VM | interpreter | walker | `new` construction |
|---|---|---|---|---|
| 774 | 17,791 (0.0230) | 96,750 (0.1250) | 98,458 (0.1272) | 7,083 |
| 1,254 | 30,959 (0.0247) | 155,167 (0.1237) | 151,834 (0.1211) | 11,167 |
| 2,895 | 52,166 (0.0180) | 270,916 (0.0936) | 255,000 (0.0881) | 31,500 |
| 4,499 | 78,917 (0.0175) | 367,667 (0.0817) | 407,291 (0.0905) | 16,167 |
| 8,307 | 261,000 (0.0314) | 308,250 (0.0371) | 637,958 (0.0768) | 48,834 |
| 18,167 | 526,375 (0.0290) | 610,125 (0.0336) | 1,405,208 (0.0773) | 41,792 |
| 74,490 | 1,384,166 (0.0186) | 1,506,042 (0.0202) | 7,188,834 (0.0965) | 148,167 |

The 8,307 B row is the first above the threshold: the front door
compiles on that cold parse and the interpreter lane drops to the
VM's rate. The VM itself is ≤ 0.031 µs/B at every size down to 774 B
— the walker's 0.12–0.13 below 1.3 KiB is the setup-dominated lane.

Lane 2 — dynamic/stateful grammars (the compiled program declines
them; the walker serves them):

| grammar | input | walker lane |
|---|---|---|
| receipts `counter` (17 atoms, StateInc/Dec/Count) | 88,890 B | 10,488,083 (0.1180) |
| receipts `stack` (13 atoms, StatePush/StateShift) | 12,800 B | 756,750 (0.0591) |
| heredoc twin (static) | 199,958 B | 2,486,000 (0.0124) |
| heredoc stateful (StatePush/StateShift) | 199,958 B | 3,331,833 (0.0167) |
| heredoc twin, warm front door | 199,958 B | 1,578,584 (0.0079) |
| heredoc twin VM | 199,958 B | 1,567,625 (0.0078) |
| JSON + `StateSeed`/`StateEq` (a state *read*) | doc0 13,290 B | 0.1245 (front) / 0.1257 (walker) |
| " | doc2 1,507 B | 0.1575 / 0.2751 |
| " | doc1 281,181 B | 1.3755 / 1.3921 |
| " | doc3 151,823 B | 1.5900 / 1.2300 |

Lane 3 — refusals / budget overruns (post-change):

| case | front lane | walker lane | VM (no budget) |
|---|---|---|---|
| doc0 + trailing junk (13,291 B, refused) | 3,362,333 (0.2530) | 3,366,584 (0.2533) | 326,209 (0.0245) |
| doc2 + trailing junk (1,508 B, refused) | 445,000 (0.2951) | 457,209 (0.3032) | 28,667 (0.0190) |
| `1*("az" / "a")` on `"a"*10000`, budget tripped | 1,279,750 (0.1280) | 1,252,209 (0.1252) | 495,708 (0.0496) |

A refusal costs the VM attempt (0.025 µs/B) plus the walker's failing
parse (the deferred pass + the label pass: **0.25–0.30 µs/B** — ~3×
the walker's success rate). A budget overrun marks the grammar
sticky-off: the front lane is then exactly the walker lane.

## 2. The bound (measured before building)

### 2a. The front-door threshold — break-even and the warm-up model

- **Cold compile per grammar**: 0.83–0.91 ms for the 114-atom JSON
  grammar (once per grammar per process; the cache key is
  `hash(Grammar)`).
- **Per-parse VM lane** (incl. `AstArena::for_input`): 0.016–0.028
  µs/B from 774 B to 74 KB — the VM is already faster than the walker
  at 774 B (17.8 µs vs 98.5 µs).
- **Walker-only lane**: 0.079–0.096 µs/B on doc0/doc3 and the 2.9–75
  KB sweep (0.12–0.13 at 774–1,254 B: setup).
- **One-shot break-even**: compile ÷ (walker − VM) = 0.89 ms ÷ ~58
  ns/B ≈ **15.4 KB** of parsed input. The 8 KiB compile trigger is
  0.55× that: a cold 8 KiB parse pays ~+0.4 ms (walk 0.67 ms vs
  compile + VM 1.16 ms), and from the second parse on the program
  wins. The 8 KiB constant is kept — shared with the ruby ffi tier's
  `VM_INPUT_THRESHOLD` — as the *compile* trigger only.
- **Warm-up model (landed)**: the threshold gates the first compile,
  not the parse. Once a grammar's program is cached, every parse runs
  the VM at any input size. A cold grammar whose sub-threshold parses
  accumulate `VM_WARM_UP_BYTES = 32 KiB` (2× the break-even) of walked
  input compiles on the crossing parse. A process parsing one small
  document once never pays the compile; one parsing a grammar
  repeatedly converts after ~32 KiB of input.

### 2b. What the compiled program cannot express

| atom class | boundary | VM operand |
|---|---|---|
| `Dynamic { callback_id }` | **out of scope by design**: host callback channel (`with_dynamic_callback`); the VM's `InvokeDynamic` shells into the same host registry and keys on the host capture state | no |
| `Custom { id }` / `CustomRef { name }` | host-registered callbacks; `CustomRef` is Ruby-tier | no |
| `TriviaCapture { .. }` | needs the interpreter's pending-trivia channel; the VM has no trivia channel | no |
| `Constant { .. }` | zero-width constant yield | **yes**: one instruction pushing a program-pool constant (the compiler declines it today) |
| the 17 state atoms (`StateSet`, `StatePush`, `StatePop`, `StatePeek`, `StateShift`, `StateInc`, `StateDec`, `StateCount`, `StateCopy`, `StateEq`, `StateMatch`, `StateSwitch`, `StateMapSet`, `StateMapMatch`, `StateMapEq`, `StateSwitchCond`, `StateSeed`) | state slots already live in `CaptureState`, which `BytecodeVM` carries | **expressible**: 17 operand instructions + a state undo log beside the backtrack frames (the VM restores by capture-stack height, not `CaptureState`'s undo log) + compiler arms. Not built this round. |

Measured stateful-lane floors and the reason:

- On the state fixtures the walker reads 0.059–0.118 µs/B (the
  dispatch loop's rate, §2c).
- A state **read** atom disables failure-label deferral (#847):
  `atom_recursion_facts` sets `deferrable = false` for `StateMatch`,
  `StatePop`, `StatePeek`, `StateShift`, `StateCount`, `StateEq`,
  `StateMapMatch`, `StateMapEq`, `StateSwitchCond` (the deferred second
  pass is a fresh parser that cannot reconstruct the runtime state at
  the failure position). Every failed terminal then pays
  `note_failure_ref` (deepest set, ranked list, shadow hash) instead of
  one compare. Confirmed independently: `PARG_DEFER_LABELS=0` on the
  plain JSON walker reads 0.1281 / 0.7541 / 0.1703 / 0.7558 µs/B
  (doc0/doc1/doc2/doc3) against 0.0793 / 0.5767 / 0.1070 / 0.1355
  deferred — 1.6–5.6× — and the JSON + `StateSeed`/`StateEq` wrapper
  reads 0.1245–1.5900 µs/B. **The floor of a state-reading grammar on
  a JSON-like document is this eager-label regime**: the 17 VM state
  operands are the lever that removes it (routes the grammar to the
  VM's 0.02 µs/B), not built this round.

### 2c. The walker's dispatch-loop residual

- Per-parse construction (`PortableParser::new`, base): `begin_parse`
  FNV hash over the input **1.35 ns/B** (doc1 380 µs, doc3 205 µs, doc0
  18 µs — the interpreter lane's 5–6% delta over the VM lane);
  `DenseCache::for_input` 3.2–12 µs (65,536-slot table + entry buffer
  at 114 atoms); `ParserAnalysis::compute` 1.7 µs; atom scans ~0.5 µs.
- Per dispatch (`try_atom_impl`): five per-atom policy reads
  (`dynamic_dependent`, `is_no_cache`, `terminal_direct`,
  `state_write_dependent`, `capture_write_dependent`), depth guard
  (compare + store), governor (two branches when timeout/memory unset),
  Parslet-only failure frame, memo key `(pos, atom, generation,
  consume_all)` + `DenseCache::get_ca`, and — under deferral — one
  compare per failed terminal.
- The floor: **0.080–0.096 µs/B** on the JSON grammar (~1.5 dispatches
  per byte at 114 atoms). No fixed-cost lever moves it below the VM's
  0.022; it is the recursive engine's rate.

## 3. What changed

- `parsanol/src/portable/parser/vm_front_door.rs`: a cached program
  serves every input size (`warm_vm_program`); cold grammars compile at
  `VM_FRONT_DOOR_THRESHOLD` or after `VM_WARM_UP_BYTES = 32 KiB` of
  sub-threshold walked bytes; `cached_program_ready` tells the
  constructor whether the program is already cached.
- `parsanol/src/portable/parser/mod.rs`: `vm_front_door_eligible` no
  longer size-gates (the gate moved into `warm_vm_program`); the plain
  constructor of a warmed grammar builds with a placeholder memo cache
  (`DenseCache::new(1)`) and `ensure_walker_cache` swaps in the
  `for_input` cache the moment the walker runs (fallback, ineligible
  setter, `try_atom`, `parse_from_pos`, rich error, trace, failure
  surface pass, fragment parsers, `into_cache`); `begin_parse` is
  called only for grammars that can reach the dynamic state.
- `parsanol/src/portable/dynamic.rs`: `needs_parse_state` (Dynamic,
  Custom, CustomRef).
- Tests (4 new pins): sub-threshold cold parse walks; a warm program
  serves a 6-byte parse and matches the reference walker;
  `VM_WARM_UP_BYTES` accumulation crossing; placeholder cache fallback
  on a VM refusal with the walker's error.
- The incremental suite's `logical` tree helper
  (`parsanol/src/portable/incremental.rs`, test-only) resolved
  `InputRef`/`Array`/`Hash` but printed a `StringRef` as its Debug form,
  pool index included — contradicting its own "never a pool index"
  contract. It passed while a cold `PortableParser::new` parse of a
  small document always walked; once a warm program serves any size,
  the cold reference parse runs the VM, which interns the same tag on a
  different pool slot (the arena layout has been engine-specific since
  #1081's ≥ 8 KiB front door). The helper now prints the literal's
  text, like the three sibling helpers in the file.
- Harness: `examples/measure.rs` (lanes/sweep/state/fail/budget) and
  the `CPUTOTAL` process-CPU line in the runner.

## 4. Numbers (A/B, base `e1d4943` vs this branch)

3 interleaved runs per arm, `run_parsanol … 15 interpreter|vm`,
min-of-15 per doc; host load average 271–346 during the runs.

| run | base interpreter | candidate interpreter | base VM | candidate VM |
|---|---|---|---|---|
| 1 | 15,933,083 | 10,220,125 | 14,367,876 | 10,496,167 |
| 2 | 11,002,833 | 10,254,457 | 10,416,916 | 11,347,875 |
| 3 | 11,005,583 | 10,507,625 | 10,070,585 | 10,805,749 |
| **median** | **11,005,583 → 0.0246 µs/B** | **10,254,457 → 0.0229 µs/B** | **10,416,916 → 0.0233** | **10,805,749 → 0.0241** |

Candidate process CPU (`CPUTOTAL`, min-of-rounds): interpreter
10,249,000 ns → **0.0229 µs/B**; VM 10,491,000 → 0.0234 — the
interpreter lane now matches the VM lane. (The base binary predates the
`CPUTOTAL` line.)

Per-document medians (candidate, ns → µs/B; base in parentheses):

| doc | bytes | candidate interpreter | base interpreter | candidate VM |
|---|---|---|---|---|
| doc0 | 13,290 | 326,292 → 0.0246 (0.0288) | 0.0288 | 0.0239 |
| doc1 | 281,181 | 6,584,375 → 0.0234 (0.0244) | 0.0244 | 0.0245 |
| doc2 | 1,507 | 34,291 → **0.0228** (0.1175) | 0.1175 | 0.0223 |
| doc3 | 151,823 | 3,357,708 → 0.0221 (0.0243) | 0.0243 | 0.0224 |

The sub-8 KiB lane (doc2, 1,507 B) is 5.2× faster — from the walker's
0.1175 to the VM's 0.0228 — and every document ≥ 1 KiB now reads ≤
0.025 µs/B on the interpreter lane with the program cache warm. The
construction diet shows in `PortableParser::new`: 47,541 / 414,292 /
37,958 / 257,792 ns (base) → 3,083 / 10,625 / 3,000 / 30,917 ns
(post; the latter three include the arena). The post-change sweep
(774 B–74 KB) reads 0.018–0.030 µs/B for the warm front door once the
warm-up crosses (the 2,895 B row: 52,459 ns = 0.0181 µs/B, against the
walker's 0.0855).

## 5. Acceptance

- **Interpreter lane ≤ 0.04 µs/B on the JSON corpus for inputs ≥ 1 KiB
  with the warm program cache: met.** 0.0229 µs/B median (CPU
  0.0229), every document 0.0221–0.0246 µs/B (doc2 0.0228 — was
  0.1175).
- **Walker-only lanes ≤ 0.06 µs/B or each class named with its measured
  floor and reason: named.** state fixtures 0.059–0.118 µs/B;
  state-reading grammars on JSON 0.125–1.59 µs/B — the eager-label
  regime from #847, measured; dynamic/custom callbacks are host
  channels and out of scope by design; the static walker's floor is
  the dispatch loop at 0.079–0.096 µs/B (doc1 outlier 0.58); refusals
  cost 0.25–0.30 µs/B and budget overruns are sticky-off to the walker.
- **Byte-identical trees on every lane**: the measure harness asserts
  the materialized trees (values, shape, ordering, literal text) equal
  across VM / front door / walker for every corpus doc and sweep size;
  the vm_front_door unit tests compare the warm small-input parse and
  the refusal fallback against the reference walker. The two engines
  intern the same literals on different arena pool slots (as since
  #1081's ≥ 8 KiB front door) — the incremental suite's logical-tree
  helper now reads an interned literal as its text (§3).
- `cargo test -p parsanol --lib`: 798 passed, 0 failed, 1 ignored
  (the first run had one failure — the pool-index leak above — fixed
  and rerun); the state/parity integration tests (`state_dsl_644`,
  `state_match_ascii`, `state_copy_eq_switch`, `parg_parser_parity`)
  pass; `cargo fmt --all -- --check`,
  `cargo check -p parsanol --lib --tests`, the four clippy variants
  (`--all-targets` default / `--no-default-features` / `+logging` /
  `+wasm`), `cargo doc --no-deps --all-features` and
  `cargo check --no-default-features --features wasm` pass.
- Dated receipt (this file); `docs/BENCHMARKS.md` raw-parse table
  republished.
