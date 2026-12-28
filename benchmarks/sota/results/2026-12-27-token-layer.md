# The lexer token layer: the bound and the slice (2026-12-27, rs#1105)

The additive engine slice for rs#1105 (a lexer token layer: longest-match
token rules per mode, a mode stack, `more`, skip/channels, `type`, `EOF`)
plus the bound prototype it was built from. The engine legs land here; the
converter change (emitting the `tokens` block instead of the guard
emulation) is a follow-up round in parsanol/grammars.

## The bound

Inputs: parsanol/grammars `coverage/ledger.md` at origin/main
`1651f2e` (2026-12-27): 159 gap units = ordered-choice-partial 106,
ordered-choice 34, converter-dropped-partial 14, converter-dropped 5.
Their `.g4` sources from antlr/grammars-v4 @ `7f7aa9e`.

Static scan (loose, an upper bound for the prefix class):

| class | units |
|---|---:|
| lexer commands beyond `-> skip`: `pushMode`/`popMode`/`mode` 19, `more` 3, `type()` 13, `channel()` 48 (overlapping) | 56 |
| a token-rule prefix hazard (two token rules of one mode sharing a first char with at least one extendable rule; first-set heuristic) | 127 |
| both | 53 |

Measured on the named unit (asm8080, oracle accepts 11/20, ledger PARG
0/20). Two artifacts on the same 20 examples (the 20 the oracle ran:
walk-sorted, <= 100 KB, UTF-8):

| artifact | accepted | first-failure offsets |
|---|---:|---|
| guard-lowered (grammars main `artifacts/asm_asm8080.json`) | 0/20 | 1173, 29, 22, 27, 32, ... |
| token-layer (`tokens { }` block, same parser rules, no `[ trivia ]`, `EOF` token) | 0/20 | 1173, 29, 22, 27, 32, ... (identical) |

The token layer alone does **not** flip asm8080: the failure is already
parser-level — `line = lbl? (instruction | directive | macrocall)` commits
to `lbl` on `TITLE 'ASM COMMON DATA AREA'` where ANTLR's adaptive
prediction takes the no-label path (offset 29 = end of line 1). The
lexical NUMBER-vs-NAME contest the issue names is real but sits behind
that failure. So the token layer closes the *lexical* share only; a unit
flips only when its gap is purely lexical. Verilog (converter-dropped:
`lexer-modes, lexer-commands`) uses `pushMode`/`popMode` + `type()` +
custom channels + `more` (SL_2/SL_0) — exactly this construct.

Cost on a grammar that does not use the construct: zero by construction —
the two new fields are `None`/`false` and the two new atom arms are never
reached for a grammar without a `Tokens` wrapper. Pinned by
`token_layer::a_layer_free_grammar_serializes_to_the_pinned_wire` (the
wire text of a layer-free grammar is unchanged) and the fixture sweep
(`no_existing_fixture_carries_the_token_layer_and_the_wire_round_trips`).

Cost on a grammar that does use it (asm8080 token-layer grammar, release
build, `zz_scratch_probe`, same 20 examples): the lex pass is full-input
before any parsing — 2.2 us/byte: 205 ms per parse of CPM22.ASM (92 KB)
and 2.8 ms per parse of AS0COM.ASM (1.2 KB). The guard-lowered form
fails at the first parser-level obstruction and stops there: 5.4 ms for
CPM22.ASM and 0.4 ms for AS0COM.ASM (both 0/20 accepted, so the ratio is
full-lex-of-failing-input vs early-fail-backtrack, 38x and 7x). The wide
`OPCODE` literal alternation (80 folded literals) is the hotspot; the
first-byte prefilter is already in and cut it 8x (259 ms -> 30 ms per
20-iteration debug batch of a 512 B prefix). The converter round should
add a shared first-byte trie (or a DFA) over the mode's rules.

## What landed (engine)

- `portable/grammar.rs`: `TokenLayer { default_mode, modes: BTreeMap<String, Vec<TokenRule>> }`,
  `TokenRule { name, atom, commands }`, `TokenCommand { Skip, More, Type, Channel, Mode, PushMode, PopMode }`,
  `Atom::Tokens { layer, atom }` (root wrapper, `StateSeed` pattern),
  `Atom::Token { name }`; `EOF_TOKEN_NAME`, `DEFAULT_TOKEN_MODE`,
  `is_default_channel`.
- `portable/token_layer.rs`: the lex pass — longest match across the
  active mode's rules (ties by rule order; a rule's top-level
  alternatives are separate candidates), commands in order, the mode
  stack, `more`, hidden/skipped spans, the reserved `EOF` token, the
  one-code-point error token, the first-byte prefilter.
- `portable/parser/mod.rs`: `parse_tokens` (installs the table once),
  `parse_token` (looks up the token, walks hidden spans, consumes
  through trailing hidden tokens).
- Every exhaustive atom site: analysis/nullability/reachability,
  compaction (token rule bodies stay reachable), the reindex remap,
  debug describe, token_cert refusal, constrain refusal, the bytecode
  tier declines (walker handles it), the VM front door declines.
- PARG frontend: the `tokens { … }` block (default-mode rules +
  `mode NAME { … }` blocks, `-> cmd, cmd` commands), parser-side token
  references compile to `Atom::Token`, the entry root is wrapped in
  `Atom::Tokens`; validation: `EOF` reserved, no parser/token name
  collision, mode targets declared, token bodies character-level.
- Specs: `parsanol/tests/token_layer.rs` (19: longest match, ties by
  order, top-level alternatives, the PEG-inside-an-alternative boundary,
  skip/hidden, `more`, the mode stack, `popMode` on empty stack, `mode`,
  `type`, `EOF`, error token, invalid-grammar refusals, compaction,
  bytecode decline, wire parity pins),
  `parsanol/tests/parg_tokens_block.rs` (4: the text syntax + end to
  end), `parsanol/tests/wire_atom_contract.rs` (the two new wire tags).
