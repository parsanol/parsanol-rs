# Incremental edit: wire byte splicing and compaction hiccups (rs#1212, 2026-12-31)

The 2026-12-30 edit-aware session and normalize cache (rs#1155/rs#1169)
took an edit's parse + normalize to ~4 ms on the 408 KB
`geometric_model_schema.exp`, but the model wire stayed a full
`model_json` + `to_string` (~7–9 ms: the wire embeds absolute
`source_offset` / `source_end_offset` values, and the schema/root
`source` fields embed nearly the whole input). On top of that, an arena
compaction charged its full dense pass to one edit, and prefix edits
re-keyed the whole carried memo table in place. This round adds:

- **`ModelJsonSplice`** (expressir-rs): caches one serialized fragment
  per top-level declaration keyed by the declaration's normalized arena
  handle; `emit_edit` reuses untouched declarations (verbatim before the
  edit, offset-patched by the edit delta after it), rebuilds only the
  declarations the edit touched, keeps the root/schema `source` fields
  in a maintained JSON-escaped template, and translates fragment handles
  across a ranked arena compaction through the engine's retained slot
  map (no full re-emit after compaction). Fragment bytes stay in their
  base frame with a shift accumulator, so a shifted reuse is O(patches).
- **Engine legs** (parsanol-rs#1225): span shifts stay deferred across
  stores (a store maps a fresh leaf's offset back into the pending
  shifts' stale frame when it has a pre-image, and materializes only for
  an offset inside inserted text or a deletion overlap); the session
  memo table is rebuilt in one move pass when a 64-key sample shows the
  edit re-keys a large suffix; `AstArena::remap_handle` /
  `knows_layout_epoch` expose the last ranked compaction's slot map;
  `NormalizeCache` cold-populate inserts directly into its pre-reserved
  table; warm sessions skip the per-rule memo gate read.

Host: Apple M1 Max, macOS 14.1.1 (Darwin 23.1.0), shared host (56 users;
load 251–311 during the final run, 135–200 during the baseline run).
Timings are process CPU time (`CLOCK_PROCESS_CPUTIME_ID`), load-immune
by construction, though the shared host still moves the noise floor
(the fresh parse is 136–149 ms across runs). Date: 2026-12-31. Corpus:
`iso-10303/schemas/resources/geometric_model_schema/geometric_model_schema.exp`
(408,261 B; 139 top-level declarations; wire 1,543,548 B). Baseline:
origin/main `f50ecf9` (1.8.41). Engine under test: parsanol-rs#1225
(squash-merged as `2256b06`; branch `perf/incremental-wire-1212`,
rebased on `1b20669`). Consumer under test: expressir-rs branch
`perf/incremental-wire-1212` (expressir 2.5.32 at `60da64c` + the
`ModelJsonSplice`; measured with `[patch.crates-io]` pinned to the
engine under test). Harness: `examples/incremental_1212_probe.rs`
(same harness as the rs#1169 baseline probe plus a first-half real
entity rename, phase breakdown for the worst memory step, and the
splice counters).

## 1. Headline

| | baseline (main `f50ecf9`) | this round |
|---|---|---|
| fresh full pipeline (`parse_with_vm` + normalize + `model_json` + `to_string`) | 160.96 ms | 166.89 ms (load 251–311; 137.98 parse) |
| cold session open (parse + normalize + spliced wire) | 227.93 ms (+41.6%) | **185.22 ms (+11.0%)** |
| edit + normalize + wire, middle insert | 14.85 ms | **4.21 ms** |
| 20 repeated same-region edits | best 10.87 / avg 12.61 / worst 16.57 ms | **best 2.90 / avg 3.36 / worst 4.46 ms** |
| 25-edit schema sequence | best 10.86 / avg 12.55 / worst 16.27 ms | **best 2.73 / avg 3.70 / worst 7.21 ms** |
| interleaved A/B vs fresh | 13.4× best / 13.0× median | **36.0× best / 35.2× median** |
| 200-edit memory loop (parse+normalize+wire) | avg 4.76 / worst 24.66 ms (no wire) | **avg 3.22 / worst 15.19 ms** (with wire) |
| pool entries over 200 same-region edits | 1.90–2.18 M (parse+normalize) | **1.93–2.21 M** (parse+normalize+wire) |

Every edit in every scenario and the 25-edit sequence produced the
byte-identical wire of a fresh full pipeline (`all scenario parity: OK`);
the splice suite (`tests/model_json_splice.rs`, six tests) checks the
same across 300 grow/shrink edits spanning a ranked compaction, escapes,
declaration-group counter changes and stale-edit fallback.

## 2. Per-scenario edit + normalize + wire (ms, process CPU)

Final run, load 251–311; single-edit scenarios are one sample (baseline
measured them the same way). "Rename entity (mid)" is the rs#1169
harness's label: in this schema the file midpoint lies after the last
declaration (the tail is explanatory text), so that edit renames a word
in the trailing text; the added "rename real entity" scenario renames
the first `ENTITY` declaration (`solid_model` → `solid_model_x`,
offset ~2.6 KB), a genuine declaration edit.

| scenario | parse | normalize | wire | total (base → now) |
|---|---|---|---|---|
| insert comment at offset 0 (prefix insert, +22 B) | 5.90 | 0.03 | 0.88 (`reused 139, shifted 8814, full 0`) | 14.66 → **6.81** |
| insert comment at middle declaration boundary | 3.44 | 0.22 | 0.55 (`reused 139, shifted 0`) | 14.85 → **4.21** |
| rename entity (mid, trailing text) | 4.29 | 0.23 | 0.74 | 14.44 → **5.26** |
| rename real entity (first-half declaration) | 7.37 | 0.06 | 0.89 (`reused 138, rebuilt 1, shifted 8626`) | — → **8.32** |
| prepend / append comments | 5.86 / 1.69 | 0.04 / 0.24 | 0.71 / 0.90 | 14.45 → **6.61 / 2.83** |
| 20 repeated same-region edits (best/avg/worst) | 2.20–3.62 | 0.19–0.30 | 0.48–0.80 | 10.87/12.61/16.57 → **2.90/3.36/4.46** |
| 25-edit schema sequence (best/avg/worst) | 1.87–6.22 | 0.03–0.63 | 0.55–1.34 | 10.86/12.55/16.27 → **2.73/3.70/7.21** |

Interleaved A/B (middle insert, 7 paired rounds): fresh full pipeline
best 166.06 / median 170.33 ms vs session edit best 4.62 / median
4.84 ms → **36.0× best, 35.2× median** (target ≥ 10×). The ≤ 5 ms box
is met by the middle insert (4.21), append (2.83), the repeated-edit
best (2.90) and the sequence best (2.73). The remaining > 5 ms cases are
all prefix edits (offset-0 insert 6.81, prepend 6.61, real-entity
rename 8.32): they re-key almost the whole 103,752-entry memo table
(one-pass move rebuild, 2.61–2.64 ms, down from 6–14 ms in place), and
an offset-0 insert additionally stores a leading-trivia leaf whose
offset lies inside the inserted gap — it has no stale pre-image, so the
first store runs the deferred span pass (~3 ms, inside `run`).

Wire phase: ~0.5–1.3 ms per edit (`reused 139, rebuilt 0` for comment
edits; 0 full emits in every scenario) vs 7–9 ms before. The micro
breakdown on the offset-0 edit: translate 2.64 ms + run 3.04 ms
(including the span pass) + wire 0.88 ms. Middle-insert phases: input
0.05 ms, shift 0.001 ms (deferred), translate 0.34 ms, run 2.93 ms
(2,720 hits / 371 misses), normalize 0.22 ms (720 hits), wire 0.55 ms.

## 3. Compaction and memory

200 same-region edits (parse + incremental normalize + spliced wire):
pools 1,953,103 at cold → peak 2,206,328 (+13.2%) → 1,928,361 after two
compactions; cache 113,575 → 70,614; **200/200 edits spliced, 0 full
emits**, 27,800 fragments reused, 0 rebuilt. Average **3.22 ms/edit**,
worst **15.19 ms** at the compaction step: parse 14.69 ms (arena
compaction 10.07 ms + cache slot remap 2.33 ms + roots 0.37 + memo
remap 0.37 + input/shift/translate/run 1.55) + normalize 0.10 + wire
0.40. The old path for comparison: baseline memory loop (parse +
normalize, no wire) averaged 4.76 ms/edit with worst 24.66 ms, and one
baseline probe run under host pressure logged dense-compaction passes of
256 / 487 / 1,551 ms in the thread-CPU diagnostic. The ranked
compaction retains its bitset slot map on the arena so the splice
translates its fragments instead of re-emitting the 1.54 MB wire: the
compaction step's wire is 0.40 ms, not 7–10 ms.

Parse-only 200-edit loop (no normalize, no wire): pools 1.77 M → 2.18 M
(+23.7%) at step 100 → compaction at step ~130 → 2.02 M (+14.3%) at
step 199, one compaction (`SESSION-COMPACT roots=343us arena=10711us
memo=365us cache=1us`).

## 4. Cold open

Cold session open on the 408 KB schema: parse 149.21 + normalize 25.18 +
spliced wire 9.24 = **185.22 ms** vs the fresh full pipeline 166.89 ms
(parse 137.98 + normalize 19.95 + extract 5.47 + to_string 1.58) —
**+11.0%** (baseline: 227.93 vs 160.96 = +41.6%; overhead 67 ms → 18 ms).
The remaining gap is carried state the session must build: the complete
103,752-entry rule-call memo table (the fresh parse's adaptive gate
retires rules and stops storing; +11.2 ms parse), the 113,575-entry
normalize cache (+5.2 ms), and the splice's fragment cache + escaped
template (+2.2 ms over plain extract + serialize). This is just over
the ~10% box and is reported as the residual.

## 5. What landed

- **parsanol-rs#1225** (`arena.rs`, `bytecode/session.rs`,
  `bytecode/vm.rs`, `parslet_transform.rs`): deferred span shifts
  (`AstArena::write_frame_node` / `inverse_resolve`, materializing only
  when a leaf offset lies in an insertion gap or deletion overlap);
  session memo translation rebuild when a 64-key sample shows > 25% of
  entries shift; `AstArena::layout_epoch`, `remap_handle`,
  `knows_layout_epoch` plus the retained ranked compaction map
  (`record_compact_remap`); direct cold-populate inserts in
  `NormalizeCache`; `memo_gate_lookups` off on warm session parses.
  Additive public API; `cargo semver-checks`: 235 checks pass.
  Released as parsanol 1.8.42 (crates.io `parsanol` /
  `parsanol-derive` 1.8.42; release commit
  `e8abb4a2b21e4dab083aa6170a16d710d2bee3cb`, tag `parsanol-v1.8.42`).
- **expressir-rs
  [#318](https://github.com/expressir/expressir-rs/pull/318)**
  (squash-merged as `e25b34fbb8b499cf9d42edaea97285f643cd9cb0`,
  rebased onto expressir 2.5.36 `42660fa` at landing):
  `ModelJsonSplice` / `SpliceStats`, the `SourceSink` / `WireEmitter`
  hooks in `model_json`, `tests/model_json_splice.rs`,
  `examples/incremental_1212_probe.rs`, and the `parsanol = "=1.8.42"`
  pin.

## 6. Residuals

1. **Prefix edits** (offset-0 comment insert 6.81 ms, prepend 6.61 ms,
   first-half entity rename 8.32 ms) stay above 5 ms: re-keying the
   whole memo table is a 2.6 ms one-pass rebuild, an offset-0 insert
   also runs the deferred span pass (~3 ms) because its leading-trivia
   leaf lies inside the inserted text, and a real declaration rename
   re-parses the entity's subtree (293 misses, 4.5 ms). Non-prefix
   edits are 2.7–4.2 ms best.
2. **A/B ratio 36.0× best** (target ≥ 40×) at 4.62 ms: the fresh
   pipeline it is measured against is 166 ms now (the rs#1169 receipt's
   target was drawn against its 211 ms fresh baseline).
3. **Cold open +11.0%** (target ~10%) — see §4.
4. **Dense compaction fallback** (an arena holding floats, escapes or
   wide nodes) does not retain its slot map, so the splice full-emits
   once after such a compaction; the 408 KB schema takes the ranked
   path in every compaction here.

## 7. Reproduce

```
cd parsanol-rs (branch perf/incremental-wire-1212, engine)
# expressir-rs worktree with [patch.crates-io] parsanol = <engine path>
cargo run --release --example incremental_1212_probe -- \
  /path/to/geometric_model_schema.exp
```

Diagnostics: `PARSANOL_SESSION_DIAG=1` prints per-edit phase splits and
`SESSION-COMPACT` lines to stderr.
