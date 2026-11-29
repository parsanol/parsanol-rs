# The recall-lever anatomy (2026-11-30): the intra-region form falsified, the deficit re-scoped

The scoped recall lever (intra-region partial recovery: probe the scan
atoms' sub-atom vocabulary INSIDE the resync-skipped spans, emit the
intact sub-structure's spans) was implemented three ways and A/B'd on
the 48-case corrupted corpus:

1. **The vocabulary in the MAIN scan set** (longest-match-wins): suffix
   97.3 → 100.0% (the vocabulary anchors drains tighter — a real
   finding) but recall 71.5 → 57.3% — the sub-atom values polluted the
   member-shaped partial tree (the wire's own offsets degraded).
2. **Spans-only for vocabulary matches** (the tie-break preferring the
   core atom): recall still 57.9% — the pollution is the drain-path
   fragmentation, not the items.
3. **The two-tier form** (the main drain core-only; a side-pass probes
   the vocabulary inside each skipped span with its own parser, spans
   only): recall exactly the baseline (71.5%) — the side-pass emitted
   spans that hit NOTHING new. One integration bug found and fixed on
   the way (the side-pass spans disordered the wire's recovered_spans,
   deflating the furthest-recovery accounting — the spans are now
   sorted).

**The falsification's root: the skipped spans in this corpus are
STRUCTURAL, not value-bearing.** The doc2.mutate-5 skip regions are
`": {\n    "` separators (8-12 bytes of braces and colons between the
consumed key and the resume point) — there is no intact value inside
them to recover. The recall deficit (71.5 vs ts 72.2, both behind the
74.1 receipt target) lives elsewhere:

- **The ok-row symmetry**: clean-parse rows emit no spans in EITHER
  engine's runner (the protocol), scoring recall 0 on cases where the
  corruption kept the document valid — both engines affected equally,
  but it caps the measurable recall for both.
- **The failed-member keys behind tight tolerance**: the tiny-gap
  spans DO hold intact keys, but the containment tolerance (delta+2)
  is tight relative to key lengths, and the fragments' containment
  coverage repeats what the core spans already hit.

The honest next form (when this lever reopens): score the ok rows by
their FULL tree (both engines — the symmetric protocol fix), which is
a harness change requiring both runners to re-emit, not an engine
change; and the error-node-annotated spans lever remains the engine
side. The gate state: suite 626 green at the committed 985102d; the
suffix/recall receipts stand at their published values.
