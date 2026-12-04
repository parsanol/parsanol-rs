# The deferred failure labels (2026-12-04, #836)

## The finding

parsanol#836 profiled a 3MB EXPRESS parse (expressir's `parse_loop`):
`note_failure_ref` 10.5% self plus ~4% label hashing — ~15% of a
SUCCESSFUL parse spent on failure diagnostics that a successful parse
never renders. Every failed atom attempt paid an FNV mix over its
label bytes, a dedup hash-set probe and the bounded rank insert.

## The repair

The terminal failure note (`note_terminal_failure`, the hot path) now
tracks only the deepest failure POSITION under the deferred mode — an
integer compare per failed attempt. When the ROOT parse fails, a cold
sibling parser re-runs the same derivation with the labels collected
(`collect_failure_surface`) and its surface — the deepest label set,
the ranked multi-error set, the legacy buffer, the recovery stash and
the max-end tracker — replaces the light one. A successful parse never
pays the bookkeeping; a failing parse pays one extra derivation.

Exactness: the label pass is a COLD parser over the same grammar,
input, arena, compatibility, diagnostics policy, reporter, ascii-state
atoms, mode flags and analysis; the derivation is deterministic, so
the notes are the ones the single-pass engine would have taken.

The deferral is gated OFF where a second derivation is not faithful to
the first:

- grammars carrying dynamic callbacks (`Atom::Dynamic`) — a callback is
  user code and may be stateful;
- the artifact layer's grammars (`Atom::StateMatch`) — their recovery
  surfaces read the notes of successful partial parses;
- parsers built over a retained cache (`snapshots_in_live`) — the
  incremental session and the constrained-decoding oracle; their warm
  derivations are not reproducible cold;
- fragment sub-parsers (`parse_fragment`) — a fragment's failures ARE
  the parent's diagnostics and always collect.

The direct `note_failure`/`note_failure_ref` APIs keep collecting (the
legacy replay and the diagnostics unit tests drive them).

## Measurement

The issue's workload: expressir's `parse_loop` on the 3MB STEPMod
`mim_concatenated.exp`, and a 377-byte schema for the fixed per-parse
cost. Every version's parse_loop binary built once; four rotated
rounds (each round's order differs, so each round's load hit every
version); CLOCK_PROCESS_CPUTIME_ID, warm, one parse per process per
round.

| parsanol | 3MB parse (median of 4 rotated rounds) | 377B x 2000 (median of 3) |
|---|---|---|
| 1.5.37 | 13.25 s | 5.95 s |
| 1.5.40 | 13.40 s | - |
| 1.5.41 | 14.15 s | 6.17 s |
| **this branch** | **10.10 s (-29%)** | **4.46 s (-28%)** |

The bisect pins the regression the issue reported to the 1.5.40 ->
1.5.41 step: 1.5.41 is +6.8% over 1.5.37 (13.25 -> 14.15), and that
step is the in-place spine patch (rs#832), whose `AstArena::index_leaf`
inserted every array-slot leaf into the slot->position map on every
plain parse. With the map lazy again, a plain parse pays what 1.5.40
did; the deferred labels then take the rest:

- the leaf-index insert: -4.5% (the bisect's 1.5.37 -> 1.5.41 delta)
- the deferred failure labels: the remaining -24-25%

The branch is 24% below the 1.5.22 ceiling the issue measured (13.41 s
on its harness): the issue's "nothing since the cliff fix improved
throughput on EXPRESS" is answered on its own workload and harness.


## Tests

Lib 642/642 (the two diagnostics-machinery suites run with the
collecting mode where they drive the note APIs directly; the
dynamic-fragment tests exercise the gated-off path).
