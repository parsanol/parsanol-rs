# The interpreter tier's compiled front door (rs#1081)

The raw-throughput table published the interpreter (tree-walker) tier at
0.502 µs/B on the JSON corpus (parsanol 1.8.6, 2026-12-14 receipt) — 25×
behind our own VM and 15× behind tree-sitter. On the 1.8.23 engine the
walker alone measures 0.089 µs/B on the same corpus (below); this round
adds the compile-on-first-parse front door the issue names: a static
grammar's first large parse compiles the bytecode program the VM runs
and memoizes it by grammar content, so the tree-walker stops being a
parallel slow tier — it is the VM's front door (small inputs, dynamic/
stateful grammars) and its fallback (refusals, budget overruns).

## What changed

- `parsanol/src/portable/parser/vm_front_door.rs`:
  - a grammar content fingerprint (`Hash` derives on `Grammar`/`Atom`,
    hashed with aHash) keys a 16-entry compiled-`Program` cache plus a
    sticky-off set;
  - a static grammar only (`Atom::Dynamic`, `Custom`/`CustomRef`,
    `State*` and `TriviaCapture` keep the walker — the portable VM has
    no host callback channel);
  - the parse runs `parse_with_vm_capped` with the ruby ffi tier's
    budget (`input_len / 64 + 16`): a grammar whose backtracking trips
    it is handed to the memoizing walker and marked sticky-off; a
    compiler refusal is cached as `Declined`.
- `PortableParser::parse` / `parse_with_end_pos` (`parser/mod.rs`): a
  parser that is a plain strict parse at ≥ 8192 B (the ruby ffi tier's
  `VM_INPUT_THRESHOLD`) with every walker-configured surface at its
  default (`vm_front_door_eligible`: no probe, not value-free, no
  recovery/partial stash, no track_max_end, default limits, policies,
  call depth, stack dispatch, no session watchers) runs the memoized
  program. A VM refusal, or a match that stopped short (in `parse()`,
  which requires full consumption) falls through to the walker, so the
  error surface is the walker's, byte-identical. The compile runs on the
  parser stack (`on_parser_stack`).
- Only the plain constructors (`new`/`with_limits`) arm the door (a
  `vm_front_door` field): `with_analysis` (the PARG shape lane),
  `new_with_cache*` (the incremental session, the session oracle),
  `new_reference`, and every policy setter that changes the walker
  contract keep the walker.
- Tests: `vm_front_door::tests` — front-door parse equals the reference
  walker tree on a 10 KB input; a VM refusal returns the walker's error;
  small inputs / configured parsers / reference parsers stay on the
  walker; a dynamic grammar is ineligible; the compiled program is
  memoized (same `Arc`).

## Numbers

Host: Apple M-series, macOS 14.1.1 (Darwin 23.1.0), rustc 1.98.0
(Homebrew), shared host (load visible in the absolutes; the interleaved
protocol carries the comparison). Harness:
`benchmarks/published/runners/parsanol` `run_parsanol <artifact> main
<corpus-dir> 15 interpreter`; both arms built with the same flags
(release, `opt-level = 3`, `codegen-units = 16`, no debug info);
3 interleaved runs per arm, TOTAL ns over the 447,801 B corpus:

| run | base (1.8.23) | candidate |
|---|---|---|
| 1 | 39,728,542 | 10,499,750 |
| 2 | 42,661,250 | 10,273,500 |
| 3 | 40,737,917 | 9,875,166 |
| **median** | **40,737,917 → 0.0910 µs/B** | **10,273,500 → 0.0229 µs/B** |

3.97× faster than the 1.8.23 walker; 21.9× faster than the published
1.8.6 interpreter row (0.502 µs/B).

Per-document (candidate run, ns): doc0 13,290 B → 373,042 (0.0281 µs/B);
doc1 281,181 B → 6,586,584 (0.0234); doc3 151,823 B → 3,292,416
(0.0217); doc2 1,507 B (below the 8 KiB threshold — the walker serves
it) → 193,625 (0.1285). The VM lane of the same binary: TOTAL 9,375,917
ns → 0.0209 µs/B. The interpreter lane's remaining delta over the VM
lane is the walker parser's construction (`ParserAnalysis::compute`,
`DenseCache::for_input`) paid before the front door decides — the
compile itself is memoized by grammar hash (the `Hash` derives on
`Grammar`/`Atom` give the fingerprint without serialization).

## Acceptance

- Interpreter-tier parse of the JSON corpus **≤ 0.1 µs/B**: 0.0229 µs/B
  median of 3 interleaved runs (the 1.8.23 walker alone measured
  0.0910 on this host; the published 0.502 row was 1.8.6).
- Tree identity: the front-door unit tests compare the front-door parse
  against the reference walker on success and refusal inputs; the
  in-crate suite (786 lib tests, including the VM-differential battery)
  is green; the runner asserts every document fully consumes in both
  lanes.
- `docs/BENCHMARKS.md` raw-throughput table republished; a walker lane
  is added to the receipts harness with a `parse.json_corpus.walker`
  budget ceiling (floor = ~1/8 of the measured rate).
