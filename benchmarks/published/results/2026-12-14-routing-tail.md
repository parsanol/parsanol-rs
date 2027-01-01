# Receipt: the routing-tail tranche 1 (2026-12-14) — fixed-sequence regexes and empty Str

## The census, re-architected to the lowering

The old census mirrored the lowering in the test (`rule_lr_provability`,
a shape walk beside the real one); the residue table was a mirror's
opinion. The tranche moves the census INTO the lowering: `Lowering`
records the first refusing atom (the root cause — errors propagate
unchanged), `lowering_refusal_site` reads it, and
`lr_routing_tail_census` (compiler tests) walks every Named rule over
the in-repo conformance corpus, the benchmark JSON artifact, and the whole
pubid fleet (61 artifacts), classifying each refused site by the
lowering's OWN reason + the refusing atom's shape. `PARG_SURVEY_DIAG=1`
prints every refused site.

## The census (2559 rule sites, 115 grammars)

| lane / class | count |
|---|---|
| LR lane (LrRun, the default ShiftPreferenceOnly) | **1895** (was 1887) |
| — lowers under Strict | 1012 (was 1008) |
| — lowers under ShiftPreferenceOnly | 883 (was 879) |
| resolved-only (P3(b)/P3(c): documented-refused) | 274 (was 269) |
| classic (refused) | **387** (was 400) |
| neg-scan lane / string-shape lane | 1 / 2 |

The residue, by class:

| refusal class | count | disposition |
|---|---|---|
| `neg-lookahead` atoms in the rule closure | 269 | **documented refusal** — lookahead is a parse-time context test, not a generative symbol; PARG lookahead is unbounded and call-site-dependent by design (see below) |
| bounded repetition past the unroll cap (max−min > 8) | 68 | **documented refusal** — the flattening law is table explosion, not a PEG divergence (see below) |
| shift/shift conflict (ordered choice at a shared lead byte) | 46 | documented refusal — the PEG ordered-choice class at Strict; the resolved surface's greedy direction is the P3(b) class, FALSIFIED (2026-11-27 receipt) |
| lookahead (positive) | 1 | documented refusal, same class as neg-lookahead |
| lookbehind+neg-lookahead / neg-lookahead+trivia-capture | 2 | documented refusal, same class |
| trivia | 1 | documented refusal — the trivia channel is a scanner-side channel, not a syntax symbol |

**Tranche 1 cleared 13 classic-refused sites (400 → 387): 8 now route on
the LR lane (1887 → 1895: +3 in-repo conformance 53 → 56, +5 fleet
1834 → 1839), and 5 now clear lowering and reach the P3(b)/P3(c)
resolved-only boundary (269 → 274).** Two lowering shapes landed, each a
generalization with a proof, no special cases:

1. **Fixed-sequence regexes** (`fold_literal_symbols` rebuilt on the
   `regex_syntax` HIR): literals, case-folded literals
   (`(?i:café)`, `(?i:true)`), and concatenations of literals and
   Unicode classes lower to exact LR symbols — Byte runs and
   Class/Ranges symbols — whose acceptance is the regex crate's own
   HIR semantics. This replaces the old hand-rolled ASCII-only parser
   (which also carried a reversed-bound `(lower, upper)` bug on ASCII
   letters and refused non-ASCII like `unicode_fold:main`'s
   `(?i:café)`), taking `undecodable regex class` 1 → 0.
2. **Empty Str atoms** (`pattern == ""`): the classic walker matches
   zero-width without consuming; the classic bytecode compiler emits
   `Instruction::any(0)` for it. The LR lowering previously refused it;
   now it lowers as an epsilon production (`rhs: []`) with
   `ProductionKind::Span`, producing the classic's zero-width
   `InputRef` (`zero_width_marker:present` and
   `ieee:printed_month_year`), taking `empty-str` 2 → 0.

## The proof obligation

- Full lib suite **726/726** (the survey, the differential, the
  conformance corpus, the incremental edit sequences all byte-identical).
- The live 44-flavor pubid fleet corpus gate (`parg_corpus` with
  `PARG_ARTIFACT_DIR`/`PARG_CORPUS_DIR`) — **every case replays
  identically** through the newly-lowered rules.
- Two new regression specs pin the tranche:
  `fold_literal_symbols_decodes_ascii_and_unicode_case_fold` (both
  `(?i:true)` and `(?i:café)`, matching `PortableParser` on valid and
  invalid inputs) and `empty_str_lowers_and_matches_the_walker`
  (tree-level: the named empty marker's `Span` is `start == end`).
- The census pin rises: `in_repo_lowered >= 56` (was `>= 1`; pre-tranche
  53).

## The residue, documented (the plan's exit criterion)

1. **Lookahead/neg-lookahead/trivia (273 sites: 269 neg-lookahead + 1
   lookahead + 1 lookbehind+neg-lookahead + 1 neg-lookahead+trivia-capture
   + 1 trivia).** A PARG lookahead is an arbitrary sub-grammar tested at
   parse time without consuming (`Lookahead { atom, positive }`),
   including zero-width successes and call-site-dependent shapes. An LR
   table is a fixed generative automaton; lookbehind additionally reads
   backwards, and trivia rides a scanner-side channel. The classic/VM
   walker keeps these rules; writing the refusal down is the plan's own
   exit for them.
2. **Bounded repetitions past the unroll cap (68 sites, all in
   `fleet/ashrae`).** `max − min > 8` — up to `max = 50` and `max = 200`
   (`atom[202]`, `atom[1535]`). Lowering them needs `(max − min)`
   auxiliary chain states per site, causing state-table blowup; the
   classic bytecode `RepCount` instruction is the right representation
   for counted repetitions. The cap is a deliberate builder budget.
3. **Shift/shift conflicts (46 sites, down from 56).** Ordered choice
   at a shared lead byte: two alternatives compete for the same first
   byte. Strict and ShiftPreferenceOnly refuse by design; the Resolved
   greedy direction (P3(b)) was FALSIFIED (2026-11-27 receipt).
   Documented refusal.
4. **Resolved-only P3(b)/P3(c) (274 sites).** Already closed by the
   2026-11-27 falsification / documented-refusal receipt.

## Status against the plan's exit

2,559 sites censused across 115 grammars (the plan's 1,492 was the
earlier corpus): 1,895 LR + 274 documented-refused (P3(b)/(c)) + 273
documented-refused (predicates/trivia) + 68 documented-refused (unroll
budget) + 46 documented-refused (ordered-choice shift/shift) + 1
neg-scan + 2 string-shape = **2,559 / 2,559 — every site routed or
carrying a documented refusal reason (0 unexplained residue)**. Program
1's exit criterion is MET.
