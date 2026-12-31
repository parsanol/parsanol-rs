# The failure-label opt-out (2026-12-06, #847)

## The term

rs#840's deferred failure labels trade a failing parse's second
derivation for the successful-parse win (-29% on the 3 MB EXPRESS
corpus). The weekly bench gate caught the other side (#848): the
libraries lanes whose inputs FAIL to parse got 23-29% slower on ubuntu
(44-67% on an M1 Max) between 1.5.42 and 1.5.43.

## The resolution: the opt-out

A consumer that parses mostly-invalid input keeps the single collecting
pass:

- `PARG_DEFER_LABELS=0` (also `false`, `off`, `no`) -- the process
  default, read once; the one knob every runtime can set.
- `PortableParser::set_deferred_failure_labels(false)` -- per parser.
  Turning the deferral ON is refused where construction withheld it
  (dynamic or state-match atoms, a retained cache): those derivations
  are not reproducible cold.
- The C ABI's failure-wire entry point (`parsanol_parg_error`,
  `parsanol_parg_error_prepared`) only ever runs a failing parse, so it
  takes the single pass. A rejected input through the Python runtime cost
  four derivations (parse: light + cold, then the wire: light + cold);
  it now costs three.

Both passes produce the same surface by construction; a spec pins the
collecting pass's error, failure wire and ranked set to the deferred
pass's.

## Measurement

`benches/libraries.rs`'s own grammars and inputs (one process per arm,
`PARG_ARTIFACT`-free; the failing lanes are the three whose input leaves
trailing bytes unconsumed), process CPU per call, p50 of 7 samples,
3 rotated rounds per arm, M1 Max at load ~15:

| lane | default (deferred) | opt-out (single pass) | opt-out / default |
|---|---|---|---|
| json/tiny -- FAILS | 2,932 ns | **2,049 ns** | **0.70** |
| express/tiny -- FAILS | 1,574 ns | **933 ns** | **0.59** |
| express/small -- FAILS | 1,928 ns | **1,149 ns** | **0.60** |
| json/tiny-ok | 1,109 ns | 1,106 ns | 1.00 |
| express/tiny-ok | 948 ns | 934 ns | 0.98 |
| expression/tiny | 878 ns | 904 ns | 1.03 |

With the opt-out the failing lanes return to their pre-#840 cost (the
1.5.42 bisect measured 885-928 ns on express/tiny), and the succeeding
lanes are unchanged within noise on these grammars. The deferral's
success win lives on keyword-heavy grammars (the 3 MB corpus: -29%);
that is where the default stays.

## What stays open

- The default keeps the trade (success-optimized). An atom-count
  threshold for the default (small grammars collect, large ones defer)
  would resolve the bench gate's lanes without a switch; it needs a
  sweep across grammar sizes to place the crossover and is not shipped.
- Single-pass interned notes would remove the trade-off outright; they
  still pay per-note interning on successful parses. Research item.

## Tests

`the_defer_switch_reads_its_values`, `the_label_opt_out_keeps_the_
single_pass_and_the_same_surface`, `the_label_deferral_cannot_be_
switched_on_for_a_stateful_grammar`; the C-ABI differential and the
diagnostics suites; fmt, clippy, the lib suite, the incremental and
artifact suites, the FFI suite, the wasm type-check.
