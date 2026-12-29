# Edit-aware bytecode-VM sessions: carrying the rule-call memo across edits (rs#1155, 2026-12-30)

The incremental session delivers byte-identical wire parity after an
edit, but at 1.8.34 the edit was no cheaper than a full parse: the
session rides the tree-walker's `IncrementalParser` (0.75 s cold open,
0.83 s per edit on the 408 KB `geometric_model_schema.exp`), while
the bytecode VM — adopted by expressir-rs for full parses
(expressir-rs#264) — parses the same file in 0.15 s. This round adds
an edit-aware bytecode-VM session (`VmSession`) that carries the VM's
success-only rule-call memo and its arena across edits, re-keying the
untouched suffix and dropping only the entries an edit met. On the
408 KB schema an edit's **parse** is **4.1-12.8 ms against a 153 ms
full VM parse (12-39×, median ~26×; the issue's target is ≥ 10×)**
with byte-identical model wire after every edit. The consumer's
normalize + wire extraction (`to_parslet_compatible` + `model_json`,
~120 ms) is unchanged, O(n), and now dominates the end-to-end edit.

Host: Apple M-series, macOS 14 (Darwin 23.1.0), shared host
(91 users, load 119-215 throughout). Every timing is **process CPU
time** (CLOCK_PROCESS_CPUTIME_ID) best-of-5 (full-parse baselines) or
per-edit; the phase split is a wall-clock diagnostic and is labelled
as such. Corpus: `iso-10303/schemas/resources/geometric_model_schema/
geometric_model_schema.exp` (408,261 B). Harness:
`examples/vm_session_1155_bench.rs` in an expressir-rs worktree
(`55c5715` + its embedded EXPRESS grammar, `[patch.crates-io]` pinned
to the engine under test, parsanol 1.8.34 `97e1bf0`); the schema's
compiled program is 1,356 `Call` / 621 `Return` / 679 `DfaRun` / 128
`ByteDispatch` / 3 `Regex` / 1 `ScanUntil` instructions.

## 1. Before (the bound, measured at 1.8.34)

| arm | process CPU |
|---|---|
| plain walker parse (`IncrementalParser::parse`) | 0.75 s |
| walker session edit + wire (`IncrementalSession::apply_edit`, offset 0) | 0.89-0.91 s |
| full parse, VM, parse only (`parse_with_vm`) | 153-155 ms |
| full parse, expressir `ParsedTree::parse` (VM + normalize + wire) | 228-262 ms |

The VM's memo on this file (profiled cold parse): 814,695 lookups,
674,208 hits, 140,487 misses, **33,360 stores, 387 rules gated** —
the rs#1134 adaptive gate retires a rule after 256 consecutive
no-hit lookups, so every per-declaration rule stored only its first
~255 occurrences (1,115 rules with calls, 268 with stores). The gate
is right for a single parse, but it means a carried memo would lack
the declarations after the 256th; and the hot rule `spaces` alone is
682,709 calls. The VM has no state between parses today: every
`parse_with_vm` builds a fresh `BytecodeVM`, memo, and arena.

## 2. What landed (parsanol-rs)

**`parsanol/src/portable/bytecode/session.rs` — `VmSession`,
`SessionStats`** (new public API, additive only):

- `VmSession::new(Program)` owns the compiled program, one persistent
  `AstArena`, and the rule-call memo table.
- `parse(input)` cold-parses, keeping the memo and arena.
- `parse_with_edit(input, Edit)` translates the carried memo and
  re-runs the VM from the root:
  - every memo entry records `read_hi` — the exclusive upper bound of
    input positions the rule's outcome depended on (consumed span
    plus every lookahead probe);
  - `read_hi <= edit.offset` → **prefix**: bytes unchanged, entry kept
    verbatim;
  - `pos >= old_edit_end` → **suffix**: `pos`, `end_pos`, `read_hi`
    and any direct `InputRef` value shift by the edit delta (the
    pooled `InputRef` leaves move through `AstArena::shift_input_refs`,
    materialized eagerly at the edit); the entry is re-keyed;
  - otherwise → **dropped** (the edit met its span or a probe); the
    re-parse re-derives it.
- Short matches (`end_pos < input.len()`) are `ParseError::Incomplete`
  (the walker session's consume-all contract): the session drops its
  tree and the next edit re-seeds from a cold parse.
- Programs whose instructions read outside the `[pos, end]` window
  (`Lookbehind`, `WordBoundary`, `Behind`), whose LR-table run reads
  unreported lookahead (`LrRun`), or whose host callbacks make
  outcomes context-dependent (`Custom`, `InvokeDynamic`) keep the
  cold-parse fallback; the session still works, every edit is a full
  parse.
- Compaction: when the arena pools exceed 2× the live size measured
  at the previous compaction (plus 65,536 entries), the arena is
  compacted from the memo's container roots and the memo handles
  remapped (`AstArena::compact` + `PoolRemap`).
- `PARSANOL_SESSION_DIAG=1` prints per-edit phase microseconds:
  input patch, eager span shift, memo translation, compaction, VM run.

**`parsanol/src/portable/bytecode/vm.rs`** (private/session-mode
plumbing; ordinary parses pay one branch per read site and keep the
rs#1134 gate semantics unchanged):

- `MemoEntry` grows `read_hi: u32` (fits the existing 24-byte slot
  padding: `{u32, u32, AstNode}` stays 24 B).
- Session mode (`BytecodeVM::new_session`, `pub(crate)`): each
  `FrameKind::Return` frame carries a `read_hi`; reads extend the
  innermost active rule call (`note_read` / `note_position`, plus
  explicit probes in the scan/DFA/string-span/byte-dispatch/regex/LR
  instructions and in `track_failure*`); a return propagates its
  extent to the enclosing call; a memo hit propagates the entry's
  `read_hi` to the caller. `pop_frame()` keeps the active-call stack
  in sync at every backtrack-stack pop site.
- Session mode disables the adaptive memo gate (lookups and stores):
  across parses the same lookup hits, so every success is stored
  (103,752 entries on the 408 KB schema vs 33,360 gated).
- A general (non-single-class) `Regex` instruction's lookahead is not
  reported by the regex engine: its success extent is `end + 1` (the
  stopping probe — the bound the walker's incremental cache also
  assumes), its failure extent conservatively the input end. The
  EXPRESS program's 3 regexes are single-class fast-path atoms.
- `VmSession` is re-exported from `parsanol::portable` and the crate
  root (`parsanol::{VmSession, SessionStats}`).

**`parsanol/tests/vm_session_incremental.rs`** (4 tests): tree
materialization parity against a fresh full VM parse after
replace/insert/delete/append/prepend edits (asserting `hits > 0`,
`kept_prefix > 0`, `shifted_suffix > 0`, and misses < cold/4 on a
middle edit), 120 repeated edits to one region, 600 grow/shrink edits
that trip compaction (parity every 50 steps, pools bounded), and a
failed edit followed by recovery.

## 3. Results — 408 KB `geometric_model_schema.exp`

### 3.1 Parse cost per scenario (process CPU, best-of)

| scenario | edit parse | vs full parse-only (153 ms) | norm | wire | parity |
|---|---|---|---|---|---|
| insert `-- comment` at offset 0 | 10.4 ms | **14.9×** | 87 ms | 29 ms | identical |
| insert comment at a middle declaration boundary | 6.0-7.0 ms | **22-26×** | 95 ms | 30 ms | identical |
| rename an entity in a middle declaration | 5.8-6.0 ms | **26×** | 91 ms | 31 ms | identical |
| 20 repeated edits in one region (insert/remove comment) | 4.1-7.5 ms | **~30-38×** | — | — | identical |
| prepend + append comments | 8.7 / 3.9 ms | **18-39×** | — | — | identical |

The second run (`PARSANOL_SESSION_DIAG=1`; host load 119-215) read
full parse-only 154.7 ms, `ParsedTree::parse` parse+norm+wire 228 ms,
`VmSession` cold open 181.4 ms (parse only), open+norm+wire 318.5 ms;
the walker session's edit+wire at offset 0 was 890 ms in the same
process. The issue's acceptance (**edit ≤ 1/10 of full parse**) is met
on the parse step in every scenario; the cold open is ~1.18× the
plain VM parse (188 ms vs 153 ms; the gate-off lookups and the 103,752
stores), still 4× below the walker session's 0.75 s open.

### 3.2 Where an edit's parse time goes

Steady-state middle edit, `PARSANOL_SESSION_DIAG=1` wall clock
(microseconds; parse totals above are CPU time and include the same
phases):

| phase | µs | note |
|---|---|---|
| input patch (`patch_input`) | 5 | tail memmove |
| arena span shift (`shift_input_refs` + materialize) | 1,350-1,550 | pooled `InputRef` leaves at/after the old edit end |
| memo translation | 1,900-2,200 | 103,752 carried entries: 101,808 kept, 1,938 re-keyed, 6 dropped |
| compaction | 0 | fires only at the 2× budget |
| VM run | ~1,000-1,200 | 2,720 memo hits, **350-371 rule bodies** vs **1,859,358 misses** cold |

The offset-0 insert is the suffix-only case: the whole `schemaDecl`
entry (pos 0) re-keys by the delta and hits at the new offset, so the
VM run is 4 hits / 6 misses; its cost is the all-leaves span shift
(7.4 ms) and the full-table translation (5.2 ms).

The derivation itself is O(changed region): on a middle edit the VM
executes **350-371 rule bodies against 1.86 M on a cold session
parse (a ~5,000× reduction in derivations)** and hits 2,720 carried
entries. The two linear bookkeeping passes around it — the memo
table translation (O(carried entries)) and the arena's bulk span
shift (O(pooled leaves at/after the edit)) — are the remaining ~3.5
ms and are independent of the edited region's size; see §6.

### 3.3 End-to-end: normalize + wire dominate

`parse + to_parslet_compatible + model_json`: **124-135 ms vs 228-262
ms full (1.8-2.1×)**. The normalize step (`to_parslet_compatible`,
87-95 ms) and the wire JSON (`model_json`, 29-31 ms) are O(document)
and unchanged by the parse savings; they are expressir's model
extraction over the tree (and normalization also writes its output
into the session arena — ~180 k hash pool entries per call, see §4).
The incremental parse is no longer the bottleneck of an edit.

## 4. Memory across repeated edits

Parse-only edits in one region (200 steps, alternating comment
insert/remove; no per-edit normalization): memo entries constant at
103,752; arena pools 2,108,884 → 2,939,020 entries (+39%, ~4.1 k
pool entries per edit), 0 compactions. The compaction budget (2× live
+ 65,536) is not reached in 200 pure-edit steps.

With expressir's current per-edit flow — `to_parslet_compatible` into
the session arena after every edit — each call appends the
normalized tree (~180 k hash + ~7 k array pool entries) to the arena,
so the budget fires every ~12 edits (20-edit sequence: one compaction
at step 12, 44.9 ms, pools 4.35 M → 1.93 M). Memory stays bounded at
~2× live; the compaction hiccup is the cost of that flow (see §6).

## 5. Parity and gates

- **Wire parity on the 408 KB schema**: after every edit in every
  scenario the session's `to_parslet_compatible` + `model_json` output
  is byte-identical (serialized JSON string equality) to a fresh
  `ParsedTree::parse` of the edited text — 25 edits (offset-0 insert,
  middle insert, entity rename, 20 repeated edits, prepend, append).
- **Tree parity in-tree**: `parsanol/tests/vm_session_incremental.rs`
  (4 tests) materializes the session tree and a fresh full VM parse's
  tree after each edit and asserts equality (replace/insert/delete at
  middle offsets, append, prepend, 120 same-region edits, 600
  grow/shrink edits with compaction, failed-edit recovery). Also run
  in `--release` (the active-call stack pop is real work, not a
  `debug_assert` side effect).
- `cargo test -p parsanol --lib` (limited-cargo, 6 GB): **825 passed,
  0 failed, 1 ignored** (includes the 4 new tests and the
  packrat-differential battery).
- `--test incremental_retained` 12/0, `--test
  incremental_arena_generation` 3/0, `--test vm_session_incremental`
  4/0, `--test vm_rep_prefix` 1/0 (the expressir-asset repro tests
  ignore without `EXPRESSIR_ASSETS`, as on main).
- `cargo fmt --all -- --check`: clean. `cargo clippy -p parsanol
  --all-targets -- -D warnings` with `{default, --no-default-features,
  --no-default-features --features logging, --no-default-features
  --features wasm}`: clean. `cargo check -p parsanol
  --no-default-features --features wasm`: clean. `RUSTDOCFLAGS="-D
  warnings" cargo doc -p parsanol --no-deps --all-features`: clean.
- Public API: additive only (`VmSession`, `SessionStats`,
  `VmSession::{new, program, arena, arena_mut, memo_len, input_len,
  has_tree, last_stats, compactions, parse, parse_with_edit}`); no
  existing signature changed. The commit is `perf(session)`.

## 6. What remains

- **expressir-rs adoption** (the consumer leg): `IncrementalSession`
  still holds the walker `IncrementalParser`. Switching its inner
  parser to `VmSession` (the cached `OnceLock<Program>` cloned into
  the session; `to_parslet_compatible(&result.value,
  session.arena_mut(), source)`) turns the edit parse from ~0.83 s to
  ~5 ms and the session open from ~0.75 s to ~0.19 s. Non-reusable
  grammars (dynamic/state/lookbehind/LR) retain the walker session.
- **Normalization / wire extraction is now the edit's bottleneck**
  (87-95 ms normalize + 29-31 ms wire, O(document), plus ~180 k arena
  pool entries per call). Incremental model extraction over an
  unchanged-subtree-aware tree (or normalizing into a scratch arena so
  the session arena does not accumulate it) is the next lever; it is
  expressir-side.
- **Strict O(changed region) bookkeeping**: the two linear passes per
  edit (memo-table translation ~2 ms, arena span shift ~1.4 ms on 408
  KB) scale with the document. A lazy edit frame (as the walker's
  `DenseCache` has) or offset-based arena frames would remove them;
  the current acceptance (≤ 1/10 of full parse) is met without them.
- **Cold-open overhead** (+23%: 188 ms vs 153 ms): session mode
  disables the adaptive gate on the cold parse too (1.86 M misses vs
  140 k gated lookups, 103 k stores vs 33 k). Keeping the gate for
  lookups on the cold parse (store-always only) would recover most of
  it without affecting edit parses, which reset the gate.
- General-regex read extents are bounded by the stopping probe (the
  walker's rule); a grammar whose regex backtracks far past a shorter
  match could reuse an entry it should not on an edit beyond that
  bound. EXPRESS compiles to no general regex (3 single-class
  fast-path atoms).

Receipt path: `benchmarks/sota/results/2026-12-30-incremental-vm-reuse.md`.
