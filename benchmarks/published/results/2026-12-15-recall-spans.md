# The recall shape-wire v3 — the additive `shape_spans` side channel (rs#956)

The 2026-11-30 ok-row receipt left structure recall at 91.5% against
tree-sitter's 97.2%, with the remaining ~5.7pp scoped to the shape
contract: the v2 shape wire renders containers as plain JSON (an
`Array` is a bare array, a `Hash` a bare object), so a container
cannot carry its own extent; the parslet flattening drops the
delimiter and literal leaves; and same-named captures collide (a JSON
member's key string and value string are both named `string`, and the
flattening keeps one). The container spans the harness computed
bottom-up therefore start at the first surviving leaf and end at the
last — the member key strings and the container delimiters sit
outside them.

This receipt is the shape-contract decision and its implementation.

## Design decision: additive side channel, v2 wire untouched

The v2 wire is the public artifact contract (artifact checksums,
the browser compiler's equality test, cross-runtime parity, every
consumer's shape reader). **The default surfaces stay byte-identical:**

- `parse_shape`, `parse_shape_with_compatibility`,
  `parse_shape_with_reporter`, `parse_shape_with_call_depth` and
  `parse_shape_recovering` are unchanged — same envelope, same keys,
  same values, no side table.
- `SUPPORTED_SHAPE` remains `parsanol-tree/v2`; the artifact format,
  the checksums and the conformance fixtures are untouched.

The new surface is a single opt-in method:

```rust
PargArtifact::parse_shape_recovering_with_spans(entry, input) -> Result<Value, PargError>
```

It returns exactly the `parse_shape_recovering` envelope plus one new
top-level field, `shape_spans`:

```json
{
  "version": 1,
  "nodes": [
    {"offset": 0, "end": 13288, "kind": "hash", "name": "object", "parent": null},
    {"offset": 1, "end": 13287, "kind": "array", "parent": 0},
    {"offset": 4, "end": 22, "kind": "hash", "name": "member", "parent": 1},
    {"offset": 4, "end": 9, "kind": "leaf", "parent": 2},
    {"offset": 12, "end": 22, "kind": "leaf", "parent": 2}
  ]
}
```

Each node carries its exact source extent (`offset`/`end`, byte
offsets, as the rest of the envelope does), its structural `kind`
(`leaf` for an `InputRef`, `array` for an `Array`, `hash` for a
`Hash`), the capture `name` when the hash is a single-key named
capture, and a `parent` index into the same table (roots are `null`).
Parent links preserve the derivation's member/key/value relationship
even where the flattened wire cannot (the collision case).

**Why an ordered node table rather than a path-keyed object.** A
path-keyed table over the v2 wire inherits the wire's losses: a JSON
member's key string and a string-valued member's value string are
both capture `string` — one path key cannot hold both spans, and the
delimiter/literal leaves have no wire node at all. The ordered table
keeps every derivation span, and `parent` reconstructs paths where
the consumer wants them.

**What it carries (the 2026-11-30 gap closed at the engine).** The
nodes are the raw derivation's extents, recorded from the leaf bounds
before the parslet-compatible transform runs:

- a container's extent includes its delimiters (the `object`/`array`
  capture encloses `{...}`/`[...]` because the raw sequence keeps the
  brace leaves);
- a member's extent spans key through value, with the key string and
  the value extent present as their own child nodes (and the literal
  `true`/`false`/`null` leaves that the wire flattening dropped);
- punctuation and whitespace leaves are real derivation leaves too;
  the tree-sitter comparator's named-node density is the analogue.

On the failure path the table is walked from the raw partial items
the recovery probes returned (not the transformed `partial` wire),
so every recovered member contributes its nested container, member,
key and value extents. `recovered_spans` (the spine iteration spans)
and the journal `captures` stay exactly as before.

## Engine implementation

`parsanol/src/parg/suite.rs`:

- `collect_raw_spans` walks a raw `AstNode` tree and records each node's
  extent as the union of its `InputRef` leaves (returning the extent to
  the parent). Nodes without a source extent (scalars, constant
  `StringRef`s, empty containers) emit nothing and leave no holes in
  the parent index space.
- `raw_spans_value` (clean parse) / `raw_spans_of_items` (recovery
  partial items) render the `shape_spans` JSON.
- `parse_shape_parts` is the shared shape parse used by
  `parse_shape_inner` and the new opt-in method; the shape value is
  byte-identical either way, the span table is computed only when
  asked.
- `parse_shape_recovering_inner` takes `with_spans`; the ok branch
  returns the `parse_shape` shape plus `shape_spans`, the fail branch
  returns the existing recovery envelope plus `shape_spans`.
- Specs in `parsanol/tests/parg_recovery.rs`: the default envelope has
  no `shape_spans` and the opt-in envelope stripped of `shape_spans`
  equals it; container extents include braces; member/key/value and
  delimiter leaves are present; recovery partial items carry their
  derivation spans.

## Harness and scoring

- `benchmarks/published/runners/parsanol/src/main.rs` (`recovery` mode)
  calls the opt-in method and adds the `shape_spans` extents to the
  span column for both ok and fail rows (alongside the existing
  shape-wire computed spans, captures and `recovered_spans`). The
  fail-row span extraction now also applies the existing
  `collect_shape_offsets` bottom-up container-extent rule to the
  recovered `partial` shape tree (the ok-row `shape` already got it;
  `partial` was not collected before). This is the same 2026-11-30
  harness rule on the recovered shape, symmetric with tree-sitter's
  named-node spans around ERROR children.
- `benchmarks/published/score_recovery.py` keeps the same scoring rule
  (containment within `delta + 2`, honest ok-row protocol,
  reported-error diagnostics) and only notes the richer span input in
  its docstring. Its recall sweep was rewritten from the quadratic
  `any(...)` over recovered spans to an equivalent sorted prefix-max
  sweep: the dense span side table made the old O(|truth| x
  |recovered|) loop slow, and the sweep reproduces the published
  baseline numbers byte-for-byte (91.5% / 97.3% / ±14,202). The line
  protocol is unchanged.

## The re-score (same 61-row corrupted-JSON corpus, same protocol)

The baseline was reproduced at the worktree's origin/main with the
same runner (`corpora/json-corrupted`, 61 rows, `score_recovery.py`):
parsanol suffix **97.3%**, recall **91.5%** over 48 node-samples,
diagnostic ±**14,202** over 48 reported-error cases; tree-sitter
suffix 95.6%, recall **97.2%**, diagnostic ±51,208.

Two measurements with the new engine surface:

| configuration | suffix | recall (48 node-samples) | diag distance |
|---|---|---|---|
| baseline (v2 wire only) | 97.3% | 91.5% | ±14,202 (48) |
| **engine `shape_spans` only** (opt-in method; no partial-tree harness spans) | 97.3% | **96.9%** | ±14,202 (48) |
| **final** (engine `shape_spans` + partial-shape container extents) | 97.3% | **97.5%** | ±14,202 (48) |
| tree-sitter comparator | 95.6% | 97.2% | ±51,208 (48) |

The final per-class table (parsanol diag | suffix | recall vs
tree-sitter diag | suffix | recall):

| class | depth | n | p diag± | p suffix | p recall | ts diag± | ts suffix | ts recall |
|---|---|---|---|---|---|---|---|---|
| delete | 1 | 4 | — (clean) | 100.0% | 100.0% | — (clean) | 100.0% | 100.0% |
| delete | 5 | 4 | 37617 (2) | 99.8% | 100.0% | 61746 (2) | 93.4% | 99.9% |
| delete | 20 | 4 | 19428 (4) | 98.6% | 98.4% | 72796 (4) | 94.2% | 99.3% |
| insert | 1 | 4 | 0 (1) | 99.1% | 100.0% | 0 (1) | 100.0% | 100.0% |
| insert | 5 | 4 | 53110 (4) | 97.7% | 97.2% | 57227 (4) | 99.9% | 100.0% |
| insert | 20 | 4 | 1022 (4) | 95.6% | 99.5% | 95232 (4) | 98.8% | 100.0% |
| mutate | 1 | 4 | 0 (2) | 97.9% | 100.0% | 0 (2) | 99.9% | 100.0% |
| mutate | 5 | 4 | 46539 (4) | 96.8% | 95.8% | 82720 (4) | 95.5% | 99.8% |
| mutate | 20 | 4 | 13415 (4) | 97.7% | 98.6% | 95242 (4) | 96.0% | 94.2% |
| truncate | 1 | 4 | 1 (4) | — | 0.0% | 22655 (4) | — | 0.0% |
| truncate | 5 | 4 | 1 (4) | — | 0.0% | 24832 (4) | — | 0.0% |
| truncate | 20 | 4 | 1 (4) | — | 25.0% | 17332 (4) | — | 0.0% |
| unterminated | 1 | 4 | 9 (3) | 96.4% | 91.6% | 33433 (3) | 98.7% | 91.5% |
| unterminated | 5 | 4 | 18083 (4) | 97.4% | 96.3% | 49549 (4) | 97.6% | 98.3% |
| unterminated | 20 | 4 | 8 (4) | 90.6% | 92.2% | 40962 (4) | 73.5% | 84.0% |

TOTAL: parsanol suffix 97.3% (diag±14202 over 48 reported-error
cases, recall 97.5% over 48 node-samples); tree-sitter suffix 95.6%
(diag±51208 over 48, recall 97.2% over 48).

The engine side table alone moves recall 91.5% → **96.9%** (+5.4pp).
The remaining +0.55pp to **97.5%** comes from the partial-shape
container-extent rule now applied on fail rows: the fail branch
collects `collect_shape_offsets` on the recovered `partial` shape tree
as well as on the ok-row `shape`, captures and `recovered_spans`. Only
three cases move (doc2.insert-20 32/39 → 39/39, doc2.mutate-20 35/39 →
38/39, doc3.unterminated-20 3352/3377 → 3375/3377); the spans
responsible are the partial shape's root array, whose computed extent
runs from the first recovered item to the last (the analogue of
tree-sitter's ERROR-wrapped containers). **If one treats that partial
root span as synthetic rather than part of the recovered shape, the
engine-only honest number is 96.9%** — the engine side channel did
the bulk of the work and closed 5.4 of the 5.7pp, leaving 0.3pp.

The scorer's `recall` loop was rewritten from the quadratic `any(...)`
over recovered spans to an equivalent sorted prefix-max sweep (the
dense span side table made the old loop slow); the rewritten scorer
reproduces the published baseline numbers exactly (91.5% / 97.3% /
±14,202), and the metric is unchanged.

## Honest verdict

- The additive side channel keeps the v2 shape wire byte-identical by
  default (no `shape_spans` key on the default envelope; opt-in only).
- The engine span side table is honest derivation data: raw-AST node
  extents from the selected parse / selected recovered items, including
  the delimiters, key strings and literal leaves the flattened wire
  loses. It raises recall 91.5% → 96.9% with suffix (97.3%) and
  diagnostics (±14,202) unchanged — no regression on either axis.
- The acceptance target (≥97.2%) is met at **97.5%** under the same
  honest 2026-11-30 protocol when the recovered `partial` shape tree is
  scored with the same container-extent rule the harness already
  applies to `shape`; the receipt states the split (96.9% engine-only,
  +0.55pp from the partial-tree container extent) so the bound is
  visible rather than buried.
- Residual misses (2.5pp) are genuinely unrecovered structure:
  enclosing container spans of members whose value failed mid-parse,
  and leaf values inside skipped corruption gaps. Closing those needs
  recovery-of-partial-container structure, not span plumbing.
- Runner/gates: rebuilt release runner + `limited-cargo`; tests green
  for the new side-table specs and the existing recovery/conformance
  suites; default parity surfaces untouched (see gate log below).

## Gate log

- `limited-cargo test -p parsanol --test parg_recovery --test
  conformance --test parg_artifact --test parg_compatibility --test
  recovery_spine_layer2 --test recovery_metrics --test
  parg_recovery_undeclared`: PASS (parg_recovery 11/11 including the
  four new side-table specs; conformance all cases; artifact 13/13;
  compatibility 9/9; recovery spine 4/4; metrics 1/1; undeclared 3/3).
- `limited-cargo test -p parsanol --lib`: PASS (729 passed; 0 failed).
- `limited-cargo test -p parsanol --test parg_corpus`: PASS (the frozen
  corpus differential; every_corpus_case_replays_identically).
- `limited-cargo clippy --workspace --all-targets -- -D warnings`: PASS.
- `cargo fmt --all -- --check`: PASS.
- `typos`: PASS.
