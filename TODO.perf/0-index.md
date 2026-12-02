# TODO.perf — remaining performance work (SSOT)

Supersedes the backlog sections of TODO.max-perf/{4,5,7,8} (those
files keep their shipped history; their open items live here). MECE
decomposition of everything left on parsanol performance:

| # | Item | Supersedes | Status |
|---|------|------------|--------|
| 1 | Compiled-program artifact cache | TODO.max-perf/8 | SHIPPED (0.7.5) |
| 2 | SIMD token-class scanning | TODO.max-perf/5 (SIMD half) | SHIPPED (this round) |
| 3 | Codegen: shared-prefix split | TODO.max-perf/5 (JIT half) | SHIPPED (this round); cranelift deferred, see item |
| 4 | Incremental reparsing by edit span | TODO.max-perf/7 | SHIPPED (this round) |
| 5 | VM host-callable Dynamic contexts | TODO.max-perf/4 remainder | SHIPPED (this round) |
| 6 | Wide scan kernels (32-byte blocks) | follow-up of 2 | SHIPPED (verified 2026-11-27: the asm inspection + the 13.8x A/B) |
| 7 | Dense rule-call memo for the VM | follow-up of the phase-2 wiring | measured negative; reverted (see item) |
| 8 | Incremental latency benchmark | follow-up of 4 | SHIPPED (this round) |
| 9 | Prefix-tree reuse | the measured ceiling of 4/8 | LANDED — the lazy edit frame (rs#811 + rs#812, #798 slice 11): doc0 57-59 -> 27-31 us p50, doc3 760 -> 185 us interleaved at load 5.5; tree-sitter on the host 12.0 / 78.6 (gap 4.9x / 9.8x -> 2.3x / 2.3x); the per-edit prune 37 -> 2-5 us, the re-key every 32 edits; exactness pinned by the cache-level differential (9 defects, each a spec); receipt benchmarks/sota/results/2026-12-03-lazy-frame.md; remaining levers are micro (per-edit rebuild ~5, compaction translation, cand 2, patch 5) — the quiet bake at the merged state is the open formality |
| 10 | Success-path diagnostics overhead | rs#533 receipt (VM tracks every failed alternative) | SHIPPED (VM 6.2x) |
| 11 | Determinism dispatch: Switch tables + Scan runs | rs#533 receipt (Lark 3.1x ahead = strategy tax) | LANDED (8.7x cum. + the charset merge + the Entity-extraction leg, 2026-11-27) |
| 12 | Recognition/construction split + pooled tree writes | rs#533 receipt | CLOSED (2026-11-27: the post-Scan re-run keeps construction second-order; the ≥30% gate unmet) |
| 13 | Deterministic-subset codegen (LR tables / native SM) | item 3's codegen line; the tree-sitter endgame | LANDED (the DFA loop lane + the LR rule lane LIVE; the census both-lane complete 2026-11-27); the residue (P3(b)/(c) + the zero-width architecture) CLOSED-WITH-REASON 2026-12-03 (rs#800): lead-extending on a won axis (1.80x), not required for the SOTA claim; the design space stays recorded in 13's tail and the lane reopens on demand |

Done items stay done: lead-byte dispatch, parser hot path, the
bytecode VM phases 1-4, the handle API, pure-Ruby posture, and
expressir-core (TODO.max-perf/1-4, 6, 9) all shipped.

## Deferred

- cranelift JIT (item 3's original form) only if a fresh profile
  shows dispatch — not backtracking — dominating a real corpus
  again. **Revisit check 2026-11-12 (jit#458): the condition was met
  on the iso corpus (dispatch-dominant by count) and the
  operand-specialized dispatch still measured NEGATIVE (+48–55%) —
  release LLVM already fuses the terminal dispatch; the plan table
  added cold indirection. Closed with the mechanism recorded in
  item 3; the harness (jit_profile.rs) ships for the next rerun.**
  SVE scan kernels once stable on aarch64 targets matter.

- 2026-11-12 (rs#464 round 1): the remap-shaped pre-drop retain measured
  NEGATIVE in both tiers (interleaved min-of-3, bucketed late band:
  retained 19.34->20.23 ms median, snapshot 40.4->46.7 ms) — the 4 MB
  remap vector's random access loses to the sequential rebuild at 10^6
  entries. REVERTED; recorded in TODO.perf/9. Open: the position-bucketed
  retention index (skips whole buckets), then the dense suffix memo
  re-test. Baseline: retained late band min 18.78 ms.
