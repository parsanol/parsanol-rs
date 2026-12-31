# P3(a)'s wide flavor bake (2026-11-30, deep-quiet window: load 3.6-4.0)

The last quiet-window item of criterion 4: the shift-preference
construction (P3(a), owner-authorized as the unconditional default) —
its receipt-grade absolutes on the class-heavy flavors whose rules it
un-refused (bsi 73 shift-buildable rules, nist 48, per the P3(a)
sizing).

The harness: `examples/bake_flavor.rs` (one canonical identity pass —
the shape JSON of every parse hashed in order — then min-of-200
whole-corpus rounds), run against the pubid bsi/nist artifacts from
the pg-mode-five worktree.

| flavor | cases | bytes | identity checksum | best | ns/B |
|---|---|---|---|---|---|
| bsi | 5 | 66 | `8a78561b692f1071` | 117.9 us | 1787 |
| nist | 28 | 485 | `4b0472e606a2a216` | 675.3 us | 1392 |

The identity passes are the byte-identical differential at the
DEFAULT construction: every parse of every accept-case hashed in
order, one checksum per flavor, stable across the 200 rounds. The
ns/B figures are identifier-scale (66/485-byte corpora — the pubid
identifiers are short strings; the number measures per-identifier
parse cost, not throughput-lane speed).

## The A/B note

The shift-preference vs strict A/B is structurally closed: the flip
made shift-preference the unconditional default (the strict builder
remains only in the survey's diagnostic path), so the runtime has no
"off" arm to compare. The pre-flip evidence: the lib fleet
620/620 + the conformance corpus green with the gate ON (byte-
identical), the ieee A/B −2.3%, and the LR rule coverage 1628 → 2127
(the census receipts). Tonight's capture adds the class-heavy
flavors' receipt-grade absolutes at deep quiet, with the identity
checksums pinning the differential at the default.

## The conditions line

Host load 3.51-3.66 (the deep-quiet window, criterion 4's letter);
the flavor corpora are the pg-mode-five worktree's accept-cases (5
bsi / 28 nist — the flavors' full accept sets).
