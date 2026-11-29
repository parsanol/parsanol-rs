# The ok-row protocol fix (2026-11-30): the recall re-baselined honestly

The recall scorer scored clean-parse (ok) rows as recall 0 in BOTH
engines' runners — a still-valid document (a 1-byte delete inside a
long hash string keeps the JSON parseable) contributed zero recall
despite being fully recovered. rs#768 named this as the recall
deficit's first leg. The fix, symmetric across both runners:

- the parsanol runner's ok rows now emit the clean shape tree's spans;
- the ts runner's ok rows now emit the full named-node tree's spans;
- the scorer reads ok-row spans from parts[4] (fail rows keep the
  first_err column at parts[4], spans at parts[5]).

## The re-baselined numbers (the 48-case corrupted corpus)

| engine | recall (old protocol) | recall (ok-row protocol) |
|---|---|---|
| parsanol (1.5.34) | 71.5% | **87.4%** |
| tree-sitter | 72.2% | **97.2%** |

Both engines' numbers rise; the criterion's 74.1% target was an
old-protocol number and is re-baselined by this receipt: under the
honest protocol, tree-sitter's comparator stands at 97.2% and parsanol
at 87.4%.

## The remaining gap, scoped

parsanol's ok-row recall trails ts's by ~10pp with the EMITTED COUNTS
matching the ground-truth counts exactly (320 = 320 on doc0.delete-1)
— the containment failures are BOUNDARY differences: parsanol's shape
spans and ts's named-node spans draw object/array boundaries
differently (trailing newlines inside vs outside), and parsanol's
flattened representation emits fewer intermediate spans. The scoped
lever: `collect_shape_offsets` emitting ts-density node accounting
(every intermediate + boundary-matched spans). Not yet implemented;
receipted here as the criterion-2 remaining lever.

The suffix column is untouched (97.3% / 95.6% — the ok rows' covered
accounting is unchanged).

## The density lever LANDED (2026-11-30, later): the bottom-up container spans

The scoped density gap decomposed: parsanol's shape wire carries NO
offset fields on containers (only span-backed leaves) — the emitted
set was leaves-only, leaving every ground-truth structural span
(objects/arrays, ~47% of the gt set) unmatched. The fix, runner-side
only: `collect_shape_offsets` returns each node's extent bottom-up —
span-backed extents win when present; containers COMPUTE theirs from
their children's extents (first start, last end) — so containers nest
correctly and the root covers the document.

| engine | recall (leaves-only) | recall (container spans) |
|---|---|---|
| parsanol (1.5.34) | 87.4% | **91.5% (+4.1pp)** |
| tree-sitter | — | 97.2% |

Suffix unchanged (97.3); identity untouched (a runner-side emission
change; the engine's wire is identical). The remaining ~5.7pp: the
computed container extents start at the first leaf — the member KEY
strings and the container delimiters sit outside them (the shape wire
does not carry member-level offsets; enriching it is engine-side, the
shape contract). That is the criterion-2 remaining lever, now precise:
member-level span accounting in the shape wire.

## The remaining 5.7pp is OWNER-GATED (the shape-wire contract)

The wire renderer (`ast_to_value`, suite.rs) renders leaves as
`{value, line, column, offset, length}` — offset-bearing — but
containers as PLAIN JSON: Array → bare array (a JSON array cannot
carry fields), Hash → bare object (an added "offset" key would
collide with member names — a member literally named "offset" breaks
the round-trip). Carrying member-level and container-brace spans
therefore requires a SHAPE-CONTRACT CHANGE (a v3 wrapper form or a
side-channel) — the wire is the public artifact contract (checksums,
the browser compiler's equality test, every consumer's shape
reader), so this is the owner's decision, exactly the PN 2 class.

The criterion-2 state is therefore: the harness work landed (the
ok-row protocol + the container spans, 87.4 → 91.5, runner-side
only); the final lever is owner-gated on the shape-wire contract.
