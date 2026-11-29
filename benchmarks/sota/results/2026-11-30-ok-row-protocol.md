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
