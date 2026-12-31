# The candidate-prefix trie mask — measured (2026-12-14, rs#743 successor lever)

The 2026-11-28 head-to-head's named successor lever — "suffix-only
candidate parsing: a parser resume mechanism that does not exist yet" —
bounded and built. The question: how much of the SessionOracle's
~1.27 ms/token at 32k vocab is re-deriving the SHARED prefix per
candidate (128k candidates × the prefix walk), and can a shared
prefix-surface remove it?

## The design that landed (one parse surface, not per-candidate parses)

`SessionOracle::mask_for` now walks ONE candidate-prefix trie instead of
re-parsing per token:

1. **The quotient trie** (`QuotientTrie::build`, `constrain.rs`): the
   vocabulary's token strings index into a prefix trie whose EDGES are
   CHARACTER-CLASSES derived from the grammar's own terminals
   (`CharEquiv::from_grammar`): characters indistinguishable to every
   `Str`/`Re` literal/class/HIR-atom in the grammar share one edge
   (json: 256 single-byte tokens collapse to ~12 classes; the zz
   filler tokens share one edge each by position). Token ids live at
   the node their FULL text ends at, in a contiguous id-indexed
   subtree (precomputed bitmask past 64 ids).
2. **Exact-EOF observation** (`ProbeState`, `portable/parser/mod.rs`):
   during the prefix parse (and each probe), the failing terminals at
   the END OF INPUT record exactly which byte they wanted — literals
   (the next expected byte), classes/CharPatterns (the full frontier
   bitmap), string kernels (an interior quote hit EOF — an UNCLOSED
   string, whose only continuation is its own quote), bulk runs (the
   class set at EOF), neg-scans. A grammar-blind corner is recorded
   conservatively (`mark_eof_all`), never guessed.
3. **The walk**: `mask_for` parses the prefix ONCE (collecting the
   frontier + keeping its arena-free success entries below the
   boundary in the shared cache), then walks the trie from the root's
   ACTIVE children only (frontier-intersected — at
   `{"key": t` the fillers and dead classes never probe). Each probe
   appends the representative char to the SAME scratch text and runs
   one masked root derivation over the shared cache: `early_live`
   (a successful match crossing the boundary while no EOF is touched
   yet → the whole subtree is live, pruned in ONE probe) and
   `AllDead`/`AllLive` close subtrees wholesale. The wire semantics
   are the recovery envelope's exact rule (a full parse is ok; else
   the probe's own `max_end > boundary`).

## The differential gates (the wire is unchanged)

- `the_quotient_trie_matches_stateless_wire_on_json_and_escapes`:
  19 prefixes × 289-token json vocab (every byte + escapes, `\"`,
  `A`, `\u00`, `\q`, unclosed-string tails, partial true/false/
  null, multi-byte `é`/`中`/`😀`, sparse duplicate-text ids) — the
  session wire is BYTE-IDENTICAL to the stateless oracle's.
- `the_quotient_trie_matches_stateless_on_lookahead_and_exact_root`:
  a neg-lookahead grammar (the conservatively-refused class) and an
  exact-quote grammar (the unclosed-string quote at the root) — both
  byte-identical.
- All previous gates hold: `the_session_oracle_matches_the_stateless_wire`,
  `the_session_generation_walk_matches_fresh_oracles`, the FFI
  `c_mask_wire_matches_the_rust_emitter`, the ISBN/JSON loops, the
  relaxed-rollout recovery. Full lib 726/726.

## The A/B (the receipted harness, same subprocess protocol, this host)

mask µs/token, median over 28 steps, json trajectory:

| vocab | stateful (receipted, 2026-11-29) | trie (this branch) | xgrammar | llguidance |
|---|---|---|---|---|
| 32k | ~1,270–1,340 | **~1,580–2,240 (4 legs, host loaded)** | 1.0–1.5 | 7.4–8.4 |
| 128k | ~6,000–8,600 | **~2,040–2,060** | 1.4–3.9 | 20.6–23.4 |

- **128k: 2.9–4.2× FASTER than the receipted stateful floor** (6,000 →
  2,040), now ~100× from llguidance and ~1,400× from xgrammar (was
  ~1,250×). The Llama-scale wall dropped by the quotient: 128k fillers
  share the trie's filler chains and die in wholesale subtree prunes.
- **32k: NOT improved** (~1,580–2,240 vs 1,270–1,340 receipted — and
  the 4 legs sat on a LOADED host, so the honest read is a wash, not a
  regression). The bound: at 32k the mask cost is dominated by the
  ~12 live string-interior chains × ~40 probes each (the walk's
  per-probe derivation over a long prefix), NOT by vocab width — the
  quotient already removed the filler cost. Cutting 32k below ~1 ms
  needs the actual RESUME (parse from the frontier's item set, not a
  masked re-derivation of the prefix+candidate text) — a parser
  resume mechanism that still does not exist; the trie is the
  scaffolding it would ride.
- The ≤75 µs/token stretch box (the 2026-11-29 acceptance's): **not
  met** — the remaining gap is ~20× at 32k, and it is the resume
  mechanism, not the trie.

## Status

Landed in `perf/constrain-trie-mask` (rs-constrain-trie worktree).
The compile leg (mask_open: trie build + equivalence partition, once)
reads 48–307 ms across the legs — at the receipted stateful build's
level; it scales with vocab size and is once-per-session.

Honest verdict for the scoreboard: the 128k Llama-scale wall is
real progress (2.9–4.2×); the 32k number is a wash against a loaded
host and the named lever (suffix-only candidate parsing) remains
unbuilt — this receipt bounds what the trie alone buys and what the
resume must still do.
