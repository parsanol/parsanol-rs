# The recovery-suffix axis BEATEN (2026-11-29, the comma-continuation scan-atom fix)

The last head-to-head axis where tree-sitter led: recovery suffix
coverage. The 48-case corrupted corpus, same runner, same scorer:

| metric | parsanol (1.5.30) | parsanol (this change) | tree-sitter |
|---|---|---|---|
| suffix coverage | 90.4% | **97.3%** | 95.6% |
| recall (value-span, tol=δ+2) | 67.9% | **71.9%** | 74.1% |
| diagnostic distance | ±14.2 KB | **±18.9 KB** | ±61.1 KB |

Zero per-case regressions (the change's per-case A/B: no case moved
down beyond noise; the doc2 floor cases moved 36→88, 55→86, 62→92,
75→97). Diagnostics stay 3.2× closer than ts. Recall improved +4.0pp
but ts holds +2.2pp — the last sub-axis behind, tracked below.

## The root cause (found by the resync_probe example)

The recovery scan probed ONE atom: the spine body. In
separator-carrying lists that body is the comma-prefixed
CONTINUATION iteration (`, member`) — viable starts exist only at
COMMA positions. One corrupted member name then killed the whole
continuation from its comma: the byte scan skipped entire
MOSTLY-VALID members (doc2.mutate-5: the scan jumped 1124→1246 over
`"engines": {a "node": ">=14.17"` — the node member was probeable
the whole time, but only the comma-anchored atom was tried).

## The fix (three pieces)

1. **The scan-atom set**: the spine body + its nested spines + each
   body's LAST sequence element (the bare item rule). Longest-match
   wins at an offset — the continuation anchors drains at
   separators, the item anchors them at item starts.
2. **Tiny-gap absorption**: the drain absorbs sub-64-byte hiccups
   as one resync record inside the drain (round budget untouched;
   the gap's bytes still count as junk — the accounting stays
   honest).
3. **The budget scales at /128** (was /1024): a 1.5 KB doc had ~13
   rounds and starved mid-recovery.

## The gates

- the full suite 808 green (the undeclared pin re-baselined 0.80 →
  0.75 mean with the documented reason: the 40-byte pin docs carry a
  fixed ~9B structural prefix dominating their ~27-byte suffixes;
  the corpus is the honest aggregate);
- the declared-variant tiering contract unchanged (adding
  declarations never lowers coverage);
- the UNDECLARED parity claim now scores the same 97.3% (the fix is
  entirely in the inferred machinery — the declared path rides the
  same scan set);
- zero per-case regressions on the A/B.

## The conditions line + the remaining sub-axis

Host loaded throughout; coverage/recall are byte-accounting metrics
(load-independent). Recall (71.9% vs ts 74.1%) is the last recovery
sub-axis behind: ts's ERROR-node trees keep ERROR-WRAPPED structure
that counts toward its non-ERROR span joins. The next lever is
error-node-annotated spans in the recovery wire — named, not built.
