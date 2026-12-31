# Design: a parser-free token-width fast path for the single-leaf edit (criterion 1)

Status: DESIGN ONLY (no code). Engine: parsanol-rs main `65b30b2` (worktree
`rs-fastpath-design`). Target: an incremental edit inside one leaf costs
<= 14.3 us on doc0 (tree-sitter ~12 us); today ~26-30 us quiet, 30-33 us
at load 16-26 (process CPU p50 35 us this host).

Paths below are `parsanol/src/portable/` unless stated. `incr` = `incremental.rs`,
`parser` = `parser/mod.rs`. Phase numbers are from `PARG_SPLICE_PHASES=1`
run today with the `rs-main-check` build (1.6.1 train; `incremental.rs`
byte-identical to this worktree, `parser/mod.rs` differs only in the
failure-label note path), host load 16-26, wall-clock phases captured
BEFORE the instrument's own eprintln (which inflates the step's CPU to
~164 us; uninstrumented cpu_p50 in the same window: 35 us). Read them as
shares, not absolutes; the quiet bakes (`results/2026-12-03-lazy-frame.md`,
`-12-04-frame-budget.md`) are 0.75-0.85x these.

## 0. What the instrument says today (re-derived, doc0 / doc3, 200-step traces)

Per-step sequence on doc0 (tier by precedence T = token-width splice took
the item, D = deep probe, B = bridge, `.` = neither): run 1: 139 T, 11 D,
37 B, 13 `.`; run 2: 152 T, 11 D, 37 B, 0 `.`; the B run starts at step 164
in both. doc3: 63 T, 4 D, **133 B**, the B run starting at step 68. Identity
failures 0 in every run; spliced 200/200.

Medians over the steps whose token re-lex took the item (no deep, no
bridge; 136 steps on doc0, 61 on doc3 — the step the fast path replaces):

| slice (p50 us)        | doc0 (13 KB, ~4.5k leaves) | doc3 (152 KB) | what it is (code) |
|---|---|---|---|
| total                 | 30 | 108 | |
| invalidate            | 9  | 50  | `begin_edit` 3 / 9 (`cache/mod.rs:1080`), arena `shift_input_refs` 4 / 41 (`arena.rs:510`, called `incr:2054`) |
| probe                 | 13 | 40  | the `__p1` window `incr:2066`..`incr:3544`: |
|  pre                  | 2  | 10  | `set_input(input.to_owned())` `incr:2259`, `spine_first.clone()` `incr:2149`, `items_prev` collect `incr:2224-2232`, graft `incr:2263`, parser construction `incr:2312` |
|  walk                 | 1  | 7   | nesting walk `incr:2548-2868` |
|  cand (incl. token)   | 4  | 8   | leaf-stash scan + `token_leaf` `incr:965` + the re-lex `incr:2930` (token itself 2 / 4) |
|  probe residual       | 4  | 5   | v1 gate `incr:2095`, split `incr:2477`, trace plumbing |
| patch+assembly        | 5  | 9   | `into_cache` `incr:3548`, `deep_patch` `incr:3871`, every item re-stored `incr:3570-3583`, spine re-walk `incr:3592-3618` |
| retain + unnamed      | 1  | 2   | `retain_output_adopt` `incr:3797`, `shrink_to_entries` `incr:3820` |
| frame compaction      | ~10 amortized here (~4 quiet) | 35-75 amortized (1.1-5.0 ms x6) | `compact_frame` `cache/mod.rs:1134`, every 32 edits (`cache/frame.rs:131`) |

**The probe is the largest slice but NOT the derivation**: of doc0's 13 us,
~2 us is the token re-lex; ~11 us is per-step scaffolding (parser
construction, input copy, spine clone, item collect, walk, stash scan) that
produces nothing on a token step. The patch's 5 us is the whole-spine
re-assembly for a one-leaf change. Those ~16 us (doc0) / ~49 us (doc3) are
the fast path's budget; the invalidate slice (9 / 50) is its floor.

## 1. The current pipeline, from the code (`IncrementalParser::parse_with_edit_retained`)

Entry `incr:1777`: `dirty_tracker.mark_edit` (`incr:250`), `pending_shift =
(edit_end_old, delta)` (`incr:1783`), `finish_retained` `incr:3855` ->
`retained_parse` `incr:1872`.

1. **Budget guard** `incr:1899-1914`: output arena over 64 MB resets wholesale
   (tree, chain, pool bookkeeping; arena-free cache entries kept).
2. **Cutoff + invalidation** `incr:1919-1944`: `cutoff = earliest_dirty_offset`
   (`incr:4088`) = the edit start. Single edit -> `retain_suffix_shift`
   `incr:1516` -> lazy frame: `cache.begin_edit(FrameEdit{cutoff, end_old,
   delta, ..})` `incr:1532` (compacts first when the frame touches an inserted
   region `cache/frame.rs:237` or is at budget `:243`; registers the edit and
   its kills `cache/frame.rs:254`). Eager arm (`PARG_NO_LAZY_FRAME`):
   `shift_and_prune` `incr:1548`.
3. **Pool compaction** `incr:1985-2038`: analytic break-even on the measured
   shift cost; `output_arena.compact(&roots)` + `remap_live_entries`.
4. **Arena span shift** `incr:2050-2064`: `shift_input_refs(cutoff, delta)`
   `arena.rs:510-527` — every indexed InputRef at/after the cutoff moves by
   delta, O(leaves) (~0.8 ns/entry). `__invalidate_us` closed `incr:2065`.
5. **The probe window** `incr:2066`..
   a. v1 root-splice eligibility `incr:2095-2117` (root Repetition / one
      Named); the path-splice gate `incr:2132-2143` (one region, no Dynamic,
      not v1). Spine clone + path navigation + `items_prev` `incr:2145-2243`.
   b. `set_input(input.to_owned())` `incr:2259`; graft source `incr:2263`;
      `body_chain` take + v1 plan `incr:2290-2309`.
   c. Parser construction `incr:2312` (`new_with_cache_in_place_and_analysis`
      `parser:691` -> `with_cache_impl` `parser:724`: ~10 empty maps/vecs, 5
      Arc clones, governor, capture state); `spine_watch`/`leaf_watch` armed,
      string-shape memo shared `incr:2329-2332`.
   d. v1 suffix loop `incr:2360-2383` (`try_atom_impl` per item) — not on
      the JSON root (`json = ws value ws`).
   e. Path plan `incr:2405-3531`: `path_chain` seed/shift `incr:2422-2496`;
      the straddler split; the **nesting walk** `incr:2548-2868` (per level:
      memoized `path_between` `incr:2569-2580`, `walk_containers` `incr:2606`
      -> `incr:1282`, run-table candidate ranking against `spine_runs`
      `incr:2664-2821`); the **token attempt** `incr:2882-2976`: `token_leaf`
      `incr:965-1035` (ONE leaf straddles, exactly one pure matcher
      `is_pure_matcher` `incr:733-761`, confirmed against the shifted tree),
      re-lex `try_atom_impl(atom, offset)` `incr:2930` under a trivia
      checkpoint `parser:1353`, end identity `incr:2935-2941`; the **run
      form** `incr:2977-3111` (`token_run` `incr:796-891`, up to 32 re-lexes);
      the **deep probe** `incr:3150-3183` (`try_atom_impl(body_d, pd)`, the
      whole straddling item through the memo); the level-0 **bridge**
      `incr:3291-3333` and `incr:3358-3371`; sibling tails `incr:3377-3407`;
      shift identity `incr:3415-3420`; run/bounds shifts `incr:3428-3459`;
      run-table adoption `incr:3460-3518`.
   f. `__probe_us` closed `incr:3544`; `into_cache` `incr:3548`.
6. **Patch + assembly** `incr:3553-3626`: `deep_patch` `incr:3871`
   (`substitute_leaves` `incr:1041-1258`, `splice_into_level` `incr:3930`:
   in place via `set_array_slot` `arena.rs:758` when the item changes hands,
   else list rebuild), then EVERY spine container re-stored
   (`store_tagged_array` of all items `incr:3583`, the reverse path walk
   `incr:3592-3618`).
7. **Retain** `incr:3779-3822`: chain bookkeeping; root-at-0 entry removal
   on length change `incr:3793`; `retain_output_adopt` `incr:3797` (keep
   successes below the cutoff or at/above `applied_suffix_floor`);
   `shrink_to_entries` `incr:3820`; `dirty_tracker.clear()`; `last_root`
   `incr:3825`.
8. Full-parse fallback `incr:3650-3747` when no splice: `parser.parse()`,
   run/leaf tables re-seeded, `path_chain` picked.

Instrument hooks: `PARG_SPLICE_PHASES` `incr:639` (1 = the STEP-TIMELINE line
`incr:3832-3850`; 2 = per-phase dumps), `PARG_SPLICE_DIAG` `incr:650`,
`PARG_DIAG_WALK` `incr:661`, `PARG_DEEP_DUMP` `incr:3873`,
`cache::frame_diag`. A/B levers: `PARG_NO_TOKEN_SPLICE` / `PARG_NO_LAZY_FRAME`
/ `PARG_NO_NESTING_WALK` `incr:1383-1389`.

## 2. The fast path, defined precisely

**Predicate over session state and the edit** `(offset es, old length ol,
inserted text t; ee = es + ol; delta = |t| - ol; input' = the new text)`:

```
FP(es, ol, t)  iff
  S  session: !fresh, last_root.is_some(), dirty regions == 1, pending_shift
     is Some, token_fastpath on, cert.grammar_ok           -- O2/O3 below
  L  leaf:    the sorted leaf table (2.1) has a row L with
     L.offset < es AND ee < L.offset + L.length           -- STRICTLY inside
     (an insertion: L.offset < es < L.offset + L.length)
  C  certificate: L.cert is rigid {Lit, Class, Span}      -- O1 below
  U  uncontested: no failed-attempt mark in L's interior  -- O5 below
  R  re-lex: (L.cert).match_at(input'.as_bytes(), L.offset) == Some(le + delta)
     where le = L.offset + L.length (the END IDENTITY, as incr:2935)
  N  next boundary: the next row's offset == old next offset + delta
     (after the arena shift) -- O(1) sanity on the suffix identity
```

The caller's unchanged-prefix/suffix contract is inherited from `Edit`
(`incr:72`) exactly as today (the incumbent never verifies it; an optional
`PARG_EDIT_VERIFY` memcmp for the differential harness).

**Shortcut** (not executed on an FP step): the v1 gate, the spine clone and
path navigation (`incr:2095-2243`), `items_prev`/graft, **the parser
construction** (`incr:2312`) and therefore `try_atom_impl`, the trivia
checkpoint, the nesting walk and the run-table candidate scan, the deep
probe / bridge / tails, `into_cache`, `deep_patch`'s container re-store,
`retain_output_adopt` + `shrink_to_entries` (no entry was inserted).

**Still called, in order**: (1) the budget guard `incr:1899` and the pool
compaction rule `incr:1985` (unchanged); (2) `set_input(input.to_owned())`
`incr:2259`; (3) `retain_suffix_shift` -> `cache.begin_edit` `incr:1516-1555`
(the memo's lazy kills for the straddling ancestors MUST be registered — a
later probe replays nothing stale); (4) `shift_input_refs(cutoff, delta)`
`incr:2054`; (5) the marks memmove (O5); (6) the patch: ONE pool write of
`InputRef{L.offset, le + delta - L.offset}` into L's slot — `set_array_slot`
`arena.rs:758` for array slots, a new sibling `set_hash_slot` for hash
slots (the kernel's leaf sits in `{string: InputRef}` — `parser:3689`,
`parser:3717`) — both keep the leaf index exact (`arena.rs:769-781`);
(7) bookkeeping: the leaf row's length; the containing items' ends += delta
in `spine_runs` / `path_chain` via the row's (run, item) back-pointers and
the shift loops `incr:3428-3459`; `prev_input_len`, `applied_suffix_floor =
ee + delta`, `last_edit = (es, ee, delta)` (`incr:1526-1527`);
`dirty_tracker.clear()`; `last_root` unchanged (every handle survives the
in-place write); `IncrementalResult{reused: cache.len(), invalidated: 0}`.

### 2.1 The leaf table (new session state, the lookup the walk performs today)

`Vec<LeafRow>` sorted by offset: `{offset: u32, length: u32, slot: u32
(array index | INDEX_HASH), cert: u8, producer: u16, run_idx/item_idx:
Option<(u16,u32)>}`. Seeded O(leaves) after a full parse (the initial
`parse_retained` `incr:1768` and every fallback) by pairing the arena's
`input_ref_index` (`arena.rs:82`, slot -> offset) with the parser's
`leaf_records` (`parser:356`, `(atom, rel start, rel end)` per run item) by
exact span — the pairing `leaf_frame_of` `incr:609-633` already performs —
taking the INNERMOST certified record as the producer (today's
`token_leaf` demands exactly one pure matcher and refuses multi-record
spans; by the recording rule at `parser:1847-1854` — every `try_atom_impl`
whose value is an InputRef, Entity/Alternative pass-throughs included — a
ws leaf should record {Entity 0, Alternative 5, Re 1} and a digit leaf
{Entity, Re}; inferred from the code, not dumped). Rows without a
certified producer get `cert = Unsafe` (permanent refusal). Maintenance:
an FP step changes one row's length (order-stable); a probe/bridge step
re-pairs the re-derived item's rows (the `fresh_leaves` channel `incr:3271`
already carries the frame). A strictly-inside edit never adds/removes a
leaf, so the sort invariant holds by construction.

Why not the run table: the nesting walk fails to pair candidates in whole
regimes (section 0: doc0's 37-step and doc3's 133-step bridge tails, with
the run-table column reading 0 on doc0 from step 165 — the
`results/2026-12-04-bridge-run-table.md` regime recurring through a site I
could not pin from the instrument alone; candidates: the adoption merge's
zip truncation `incr:3501-3502`, the unpaired clear `incr:3477`). The leaf
table is O(log n) by offset and independent of that table.

## 3. Exactness: proof obligations and the certificate

**Theorem.** Under S, L, C, U, R, N: the tree of input' equals the tree of
input with every InputRef at/above `ee` shifted by delta, and the one leaf L
replaced by `InputRef{ls, le + delta - ls}`. Every other node (shape, tags,
hash keys, StringRefs, pool handles) is unchanged.

**Lemma (prefix/suffix identity).** `input'[..es] == input[..es]` and
`input'[ee + |t|..] == input[ee..]`; with ls < es and ee < le, L's first and
last bytes are unchanged and every other leaf's bytes are unchanged.

**Lemma (PEG locality).** For a context-free atom A (no capture-state,
slot, or callback dependence) `derive(A, p) = F_A(input[p..])`. Hence on the
unchanged prefix every attempt replays; on the shifted suffix every attempt
is the same function of the same bytes.

**Obligations** (each is a way the lemmas fail without it):

- **O1 rigidity of the producer (C).** `derive(P, ls)` on input' must yield
  exactly one InputRef ending at `le + delta`, and nothing else changes shape.
  Admitted classes: `Lit` (`Atom::Str`, `parser:2708`: reads exactly
  pattern_len bytes, value = one InputRef); `Class` (a `Re` whose
  `CharacterPattern::from_pattern` `char_class.rs` or
  `regex_cache::get_or_decode_class` is Some — one codepoint, `parser:2746`,
  `parser:2770`; never strictly-inside-editable, admitted for the run form
  in stage 5); `Span` (a Named rule the string-shape detector certifies,
  `string_shape::detect` `string_shape.rs:318`; the scan `string_shape.rs:103`
  returns at the closing quote and never reads past it; value = one InputRef
  `parser:3689`). Transparent wrappers (`Entity`, `Alternative` over
  admitted atoms) resolve to the innermost producer at seed time; the
  branch chosen is irrelevant to the tree (an InputRef either way).
  NOT admitted: general `Re` (the regex engine `parser:2787-2799`:
  lookaround, `\b`, `^`/`$`, backreferences, variable shape — e.g. the
  artifact's `(?i:true)`), `Constant`, zero-width atoms. A keyword edit
  falls back — correct, the tree changes anyway.
- **O2 context freedom (S's `grammar_ok`, computed once per session).** No
  `Dynamic`, `StateSet`, `StateMatch`, `StateSwitch`, `Custom`, `CustomRef`
  anywhere in the grammar (`parser:2431-2456`): user code and slots read
  state the fast path does not re-run. Note the incumbent splice gate
  `has_dynamic` `incr:1363-1366` covers only `Atom::Dynamic`; the fast path's
  gate is STRICTER (risk 7).
- **O3 no look-behind / no lookahead / no trivia channel (`grammar_ok`).**
  `Lookbehind` `parser:2400` reads bytes BEFORE its position — a lookbehind
  after L has the edited bytes in its window. `Lookahead` `parser:3755`: its
  body is a second derivation into L's span; when that body SUCCEEDS it
  leaves no failure mark, so O5 cannot certify it — refuse.
  `Trivia`/`TriviaCapture` `parser:2330-2389`: a trivia unit's text is a
  `StringRef` value (`parser:3558`), so an edit inside a captured unit
  changes VALUE, not offsets — refuse any grammar carrying them. `Ignore`
  consumes without a leaf: edits there find no row -> L fails -> exact.
- **O4 captures.** `Capture` `parser:3938` returns the inner value and
  writes the capture store; the FP step skips the write — exactly what the
  incumbent token path does (`token_leaf` only admits pure matchers, so a
  `Capture` wrapper is never re-lexed). The retained family exposes no
  capture state (`IncrementalResult` `incr:4099`); tree identity holds.
  `Named` wrappers are Hash nodes around the leaf — untouched (risk 7).
- **O5 no failed attempt read L's interior (U).** THE subtle obligation. A
  failed attempt that read bytes inside L can FLIP to success on input' and
  change the chosen branch. Construct: `A = Str "{\"aX"` attempted at ls-1
  where L is the kernel string `"ab"`: old — reads `{"a`, fails at `b`;
  input' with `b -> X` — L still matches (end identity holds) and A now
  succeeds. Position-only failure tracking misses it (f = ls-1 is a leaf
  start). Certificate: during session parses (`leaf_watch` on) every FAILED
  terminal records its READ EXTENT on a per-byte array: Str -> `[f, f +
  pattern_len)`, Class -> one codepoint, general Re -> `[f, f + hir_max_len)`
  or to end of input when unbounded; marks are never cleared inside a
  session (stale marks only refuse — safe), are shifted with the arena
  shift, and reset at a cold full parse. Replayed subtrees keep the marks of
  their original derivation (O6 locality: same suffix, same attempts). L is
  uncontested iff no mark lies in `(ls, le)` exclusive of the end. On valid
  JSON every failed attempt is a first-byte failure at a leaf start (the
  `value` ordered choice `atoms 83/96/111`, the ws class alternatives 1-4,
  the `[frac]`/`[exp]` Maybes, the `*( ws "," ws member )` tail failing at
  `}`), so every leaf is uncontested. A grammar-level first-byte
  (LL(1)-style) analysis is the alternative — but JSON is NOT LL(1) (the
  member tail's FIRST overlaps the follow's `ws`), so the per-parse mark is
  the primary mechanism and the grammar analysis a later cheapening.
- **O6 memo soundness.** Ancestors of L and every entry spanning the
  replaced bytes are killed lazily by the frame (`cache/frame.rs:254`,
  `killed_in`); `begin_edit` is therefore mandatory. Entries entirely below
  or (shifted) above stay valid by the lemmas. `applied_suffix_floor` /
  `last_edit` keep the next probe's retention and chain shift correct.
- **O7 the end identity (R) and the next boundary (N).** A different end
  means the producer's shape changed (a `"` typed inside the string, an
  escape form broken) — refuse. N catches a table/shift desync cheaply.
- **O8 single edit, strict interior.** Multi-edit calls, boundary edits
  (es == ls or es == le), and 1-byte leaves fail L and fall back.

**Where the certificate lives.** A new pure-function-of-atoms module
`portable/token_cert.rs` (`TokenCert::compute(grammar) -> Vec<SlotCert>`
plus the `grammar_ok` flags O2/O3), computed ONCE per session in
`new_with_analysis` `incr:1356` beside `discover_spines` / `body_reps_of`
`incr:1360-1367`, held as `Arc<TokenCert>`. NOT a field on
`ParserAnalysis` (`parser_analysis.rs:22`: pub fields, exhaustively
constructible — a new field breaks downstream struct literals) and not on
`Grammar` for the same reason (`parser_analysis.rs:5-12`). The artifact's
decoded-entry cache may share it later like the analysis. Per-leaf state
(cert index, contested) is per-parse, in the leaf table.

**Real corpus, measured.** The JSON artifact (`benchmarks/published/json-artifact.json`,
114 atoms) carries only `Entity/Re/Str/Alternative/Repetition/Sequence/Named`:
no Dynamic, Lookahead, Lookbehind, Capture, Trivia, or State atoms -> the
`grammar_ok` flag passes. The doc0 trace (seed 20261115): 184/200 edits strictly inside ONE
kernel string leaf (157 insertions, 27 deletions), 16 in whitespace (1-byte
leaves -> L fails -> the run form / probe), 0 in digits. doc0 holds 462
strings (8,296 content bytes, max 102) and 3,203 ws bytes (~4.5k leaves).

## 4. Why the fallback is exact

Every refusal exits BEFORE any mutation: the checks S, L, C, U, R, N read
only; the first writes
are `set_input`/`begin_edit` in the apply step. Control then enters
`retained_parse` at exactly today's code path with the state the incumbent
expects (`pending_shift` still Some, cache untouched, arena unshifted,
`prev_input_len` not yet updated — all set inside the incumbent). The
incumbent path is exact by its own gates (identity 0 on every trace); the
fast path adds no new state the incumbent reads (the leaf table and marks
are advisory to the fast path; the incumbent never consults them). A stale
table or a stale mark can only produce a refusal.

Refusal checks, cheapest first (doc0-scale costs, estimates):

| # | check | cost |
|---|---|---|
| 1 | S flags (fresh, root, one region, `pending_shift`, `cert.grammar_ok`, switch) | ~ns |
| 2 | L: binary search the leaf table by `es`; strict-interior test | ~50-100 ns |
| 3 | C: `row.cert` is rigid | ~ns |
| 4 | U: scan marks over `(ls, le)` (avg 18 bytes on doc0) | ~10-50 ns |
| 5 | R: `StringSpanSpec::scan` / `memcmp` at ls; end identity | ~20-100 ns (O(|L|)) |
| 6 | N: next row's shifted offset | ~ns |

Estimated FP step on doc0: copy 1 + `begin_edit` 3 + arena shift 4 + patch
0.1 + bookkeeping 0.5 + frame compaction ~4 amortized (quiet) = **~13-15 us**
(vs 30); doc3: 10 + 9 + 41 + ~3 + 35-75 = **~100-140** (the shift and the
compaction dominate — stages 6/7). Stage 6 (deferred frame registration:
fast-path edits queue in an edit log and are registered before the next
lookup) removes `begin_edit` from the step and slows the compaction clock.

## 5. Validation plan

**Identity gate (must be 0):** the runner `benchmarks/published/runners/parsanol/src/main.rs:376-472`
(`incremental` mode) deep-compares every step's tree against a cold parse
(`deep_eq_dbg` `:195`, offsets AND slices) — `identity_failures 0` on
doc0/doc1/doc2/doc3 traces (`corpora/traces/*-trace.json`, gen_trace.py) is
the merge gate, plus `reused`/`invalidated` sanity (the FP step reports
`invalidated 0`: document it in the receipt). Lib suites:
`edit_sequence_tests` `incr:4464`, `deep_splice_tests` `incr:4897/5040/5303/5502`,
`dynamic_session_tests` `incr:5641`, `examples/incremental_retained_bench.rs`.

**New specs (one per obligation, each asserting tree identity AND that the
FP was/wasn't taken via a new `spliced_fastpath()` counter):** Lit leaf; Class
leaf (run form, stage 5); kernel leaf insert/delete/replace; `"` typed inside
a kernel leaf -> refused (end identity); `\"` broken -> refused; boundary
insert -> refused; multi-edit -> refused; Dynamic grammar -> refused (S);
Lookbehind grammar -> refused (S); TriviaCapture grammar -> refused (S);
the O5 construct (`Str "{\"aX"` sibling) -> refused (U) and the SAME grammar
without the sibling -> taken; a stale mark -> refused; `delta = 0` same-bytes
replacement -> taken; deletion shrinking L; L at the document end.

**Predicate oracle (the `cache::frame_differential` pattern, `cache/mod.rs:2073`):**
seeded random edit streams over a feature-rich grammar; each step runs the
session AND recomputes S..N from scratch on a cold parse of both texts; any
disagreement between `fastpath_taken` and the oracle, or any tree mismatch,
fails. Include a randomized "contested" generator (random sibling atoms).

**Per-step sequences (the campaign law):** add the tier tag
(`fp|token|run|deep|bridge|full`) to the runner's per-step line (`:442`);
record the baseline sequences for doc0-3 before the change; diff after.
Expected: doc0's 184 string-interior edits -> `fp`; the 37/133-step bridge
tails -> `fp` where the leaf is certified (the walk is bypassed); the 16 ws edits
unchanged until stage 5. `PARG_SPLICE_PHASES=1` confirms the probe and
patch slices collapse on `fp` steps.

**Measurement protocol:** process CPU p50 (`cpu_time_ns` `:363`, `cpu_p50`
`:462`) as the comparator; wall p50 only inside the quiet window (load < 5,
watcher-armed, as the 12-03/12-04 bakes); >= 6 interleaved legs per arm,
base = main build, candidate = branch; within-build arm
`PARG_NO_TOKEN_FASTPATH` (default on, mirroring `PARG_NO_TOKEN_SPLICE`);
report medians, per-leg win counts, and the per-step sequences; run doc0
(criterion 1), doc3 (the shift-dominated end), doc1/doc2 as guards; the
lib suite via `~/src/parsanol/limited-cargo`. Add a TYPING trace
(gen_trace.py burst mode: consecutive insertions inside ONE string — the
realistic keystroke stream the scattered traces do not model; it also
exercises the frame's `touches` compaction `cache/frame.rs:237` when the
cursor re-enters freshly inserted bytes).

## 6. Risks, open questions, staged plan

**Risks / open questions**
1. O5's read extents: Str/Class are exact; general Re needs an HIR
   max-length bound (unbounded -> mark to end -> coverage collapses; measure
   the refusal rate on the traces). Owner's call whether O5 may ship
   behind the differential only.
2. Mark staleness only refuses, but coverage may decay over long sessions;
   quantify on 200-step traces; a cold re-parse resets.
3. The bridge/run-table regime recurs on both traces (section 0) through a
   site not pinned here — a separate bug for the probe path; the fast path
   sidesteps it but should not be used to hide it.
4. doc3's floor is the arena shift (41 us) and the frame compaction
   (35-75 us amortized at ~70k entries) — out of this lever's reach.
5. `set_input(input.to_owned())` (1 / 10 / 34 us on doc0/doc3/doc1): a
   borrowed or `Rc<str>` input changes the session API — owner-gated.
6. API surface: `token_cert.rs` (new module), `AstArena::set_hash_slot`
   (additive), `spliced_fastpath()` (additive), the env lever. No
   `ParserAnalysis`/`Grammar` field changes.
7. The fast path's gate is stricter than the incumbent splice gate
   (`has_dynamic` = `Atom::Dynamic` only); Capture/State effects are skipped
   by both — flagged for the owner, not changed here.
8. `(?i:...)` keyword leaves are never admitted: keyword edits keep the
   probe (correct; the tree changes).

**Staged plan (each stage lands green and measurable)**
- S0 Instrument + baseline: tier tag on the runner's per-step line, the
  typing trace generator, `spliced_fastpath` counter; record the doc0-3
  per-step sequences as the reference.
- S1 `token_cert.rs`: O2/O3 flags + per-atom `SlotCert`; unit specs over
  each atom class (admit Lit/Class/Span, refuse everything else); computed
  at session construction, unwired.
- S2 The leaf table: seed (span pairing, innermost producer), maintain under
  shift and splice; invariant spec "table == a fresh tree walk" after N
  steps; `leaf_table_stats()` diagnostic. No behavior change.
- S3 The marks: read-extent recording under `leaf_watch`, per-byte array,
  shift with the arena, reset on cold parse; differential spec against a
  brute-force recomputation of every failed attempt's extent.
- S4 The fast path behind `PARG_NO_TOKEN_FASTPATH`: S..N + apply; refusal ->
  the incumbent; the spec matrix above; identity 0 on doc0-3; sequence
  diff; the quiet bake (6 legs, CPU p50) against main.
- S5 The run form parser-free (certified Class runs: boundary insertions and
  whole-leaf deletions in ws/digit runs) — extends coverage to the 8% ws edits.
- S6 Deferred frame registration for FP steps (the edit log registered
  before the next lookup); `frame_differential`-style spec.
- S7 (design first, owner-gated) a lazy arena frame for InputRef offsets —
  doc3's 41 us shift.

## 7. Addendum — rs#917: the deep surgery's identity divergence

Source: the retained randomized differential (120 random single-character
edits per stream over the recursive object grammar `nested_grammar` /
`nested_doc(5)`, each step's tree compared with a cold parse's). On `main`
19 of 60 streams diverged (15 wrong trees, 4 rejected parses). Three
independent root causes; each fix was checked with the other two reverted.

**7.1 Stale leaf frames (the token-width form).** `leaf_stash` holds each
spine item's leaf records relative to the item's start, and no step
maintained them: shifts moved item bounds, never the records. The surgery's
straddle test reads the records and only CONFIRMS the leaf on the already
shifted tree — and a stale record can be confirmed. In the un-ignored spec a
by-one-stale record named a member's closing brace as the edited leaf: the
arena shift had landed that leaf on the stale record's shifted coordinates,
and the run form removed it (the retained tree one leaf short).
Fix, EXACT OR EMPTY: `shifted_frame` / `run_frame` answer `Option` (a record
meeting the edit unaccounted drops the run), and `edit_recorded_items` drops
the frame of every item whose bounds meet the edit — on the fast path, the
path splice and the v1 splice. A dropped frame only refuses: the deep probe
re-records the item it derives (`leaf_frame_of`).

**7.2 Stale run bounds (the probe form).** The nesting walk locates the
straddling item by a recorded run's item bounds (`spine_runs`). The run a
step selects is refreshed; its duplicates in the table are not: an edit
inside item i leaves a duplicate's end stale while the items above still
shift. The stale tail past the item's true end is exactly as wide as that
earlier deletion, so a later deletion of just those bytes — an edit that
sits AFTER the item — passes the straddle test and the probe's shift
identity alike (`stale_end + delta == probe_end`). The surgery then
re-derived an item that did not contain the edit, and the container that did
(an object's trailing whitespace) kept its old leaf.
Fix: the tree is the only authority on the previous tree's shape. A
candidate stands only if its item reaches the edit by its own last leaf
(`last_leaf_end_old`: rightmost descent, old coordinates from the cutoff and
the delta). Otherwise the walk stops at that level and the enclosing level's
candidate takes the edit. The run table itself is unchanged — a stale bound
can now only cost a surgery, never a tree.

**7.3 The lazy frame's layout for deletions that meet** (not the surgery's
code; it surfaced as the differential's one REJECTED parse, seed 30 — the
full-parse fallback refusing a text the cold parser accepts).
`EditFrame::rebuild` lays `to_frame`'s breakpoints in `(c, e_new)` order,
the later of two at one position winning. Two deletions adjacent in FRAME
coordinates collapse onto one current start (the newer took the byte beside
the older's dead interval); they tie, the newer record's nearer old end
wins, and every current position from that point maps into the dead
interval. Entries the next parse stores there are keyed short and read back
shifted — a hit names another position. The scattered-edit frame
differentials stayed green without the fix: their edits too rarely meet.
Fix: ties order by `e_f` too, so the farthest old end owns the plain area
that follows. Pinned three ways: the map
(`a_deletion_beside_a_deletion_chains_the_plain_area_to_the_farthest_old_end`),
the table
(`an_entry_past_chained_deletions_reads_back_where_it_was_stored`), and a
typing-runs frame differential (backspace, forward delete, typing at a
moving caret), which fails without the fix where the scattered-edit
differentials pass.

**7.4 Gates.** The differential: 19/60 → 0/60 diverging streams on the
nested grammar (the string list was clean throughout), and 0/200 over
seeds 100..299 (24,000 edits per grammar). Specs:
`token_surgery_diverges_on_a_deletion_after_a_member_close` (un-ignored),
`a_token_width_step_leaves_the_frame_exact_or_empty`,
`a_stale_run_end_cannot_name_the_straddling_item`, and the three frame specs
above; seeds 21 and 30 joined the in-tree stream differential.
