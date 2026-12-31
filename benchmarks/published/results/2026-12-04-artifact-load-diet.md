# The artifact-load diet, slice 1 (2026-12-04, #799)

## The finding

`PargArtifact::from_json` on an UNSEALED artifact (no `byte_checksum`,
the shape of every pubid-grammar bake) paid the canonical tier on every
load, and the tier paid twice: `verify_checksum` deep-cloned the whole
envelope `Value` to remove two keys, then `checksum_hex` materialized
the entire canonical JSON as a `String` only to sha256 it. On the
364 KB `ieee` artifact the canonical tier was ~4.9 ms of a 7.75 ms load
(the `PARG_ARTIFACT_LOAD` instrument, pre-fix build). The sealed path
paid its own copy: `str::replace` materialized a zero-holed copy of the
whole text before hashing.

## The repair

1. **The canonical writer emits into a sink.** `write_canonical` writes
   into a `CanonicalSink`: the canonical text (`String`) or a sha256 fed
   straight off the traversal (`HashSink`). One traversal, two sinks --
   `checksum_hex` no longer materializes the canonical text, and
   `canonical_json` is unchanged byte for byte.
2. **The envelope digest excludes keys during the traversal.**
   `envelope_checksum_hex(envelope, &["checksum", "byte_checksum"])`
   emits the same canonical bytes as clone-and-remove did, with no clone.
   `verify_checksum` uses it.
3. **The byte tier streams.** `byte_tier_digest` hashes the text in
   segments, emitting 64 zeros at each occurrence of the stored value --
   the zero-hole protocol without the replaced copy (`match_indices`
   yields the same non-overlapping left-to-right matches as
   `str::replace`).
4. **The byte-tier digest overlaps the parse.** On envelopes >= 64 KB
   the digest runs on a scoped thread while serde parses the same
   immutable text. A pre-parse raw scan supplies the stored value as a
   HINT; the digest is adopted only when the parsed envelope carries the
   same value, and any disagreement falls back to the sequential tier
   (the hint never decides). wasm has no threads and runs in sequence.
5. **The instrument.** `PARG_ARTIFACT_LOAD=1` prints one phase line per
   load (`read`, `parse+digest`, `canonical` / `byte-tier`, and the
   per-entry `compile` on first use).

## Measurement

The five largest pubid-grammar artifacts, `PargArtifact::from_json`,
process CPU time (`getrusage`, user+sys), 11 loads per round, 5 rounds
with the arm order rotated every round; the host was loaded (load
average ~140), which is why the protocol is CPU time, not wall.

| artifact | bytes | main 3de8919 | this branch | load |
|---|---|---|---|---|
| ieee.json | 364,001 | 7.19 ms | **4.73 ms** | **-34%** |
| nist.json | 190,025 | 2.75 ms | **2.07 ms** | **-25%** |
| iso.json | 174,197 | 3.16 ms | **2.26 ms** | **-28%** |
| bsi.json | 139,448 | 2.01 ms | **1.53 ms** | **-24%** |
| iec.json | 93,832 | 1.64 ms | **1.15 ms** | **-30%** |

The phase line on `ieee` (364 KB): `total=4.7ms parse+digest=2.7ms
canonical=2.0ms` -- the canonical tier went from ~4.9 ms to 2.0 ms; the
remaining 2.0 ms is the canonical traversal itself (the sink removed the
clone and the text, not the walk). First-use compile is unchanged within
the round spread (2.83 -> 2.98 ms on `ieee`'s four entries).

Against the issue's term: at ~13 us/KB the load projects to ~8 ms at
622 KB and ~13 ms at 1 MB -- under the 20 ms target. The 3 MB end of the
acceptance range projects to ~39 ms and stays with the binary wire (the
owner-gated format decision); the JSON DOM parse (`parse+digest` above)
is 57% of the remaining load.

## Tests

`byte_tier_tests`: the ruby-baked envelope still loads via the byte
tier; a tampered `byte_checksum` still refuses; the streaming digest
equals the zero-hole replace on repeated occurrences; the raw scan reads
the key through whitespace. `canonical_digest_tests`: the exclusion
digest equals the clone-and-remove reference across every canonical
scalar and container shape (floats, escapes, nesting), for the full
exclusion, a narrower one and none. Lib 645/645; the artifact, bindings,
compatibility, recovery, C ABI, export/compile parity suites; the FFI
suite.

**The wasm boundary (the first CI run caught it):** the instrument's
first cut started a clock on every load, and `Instant::now` panics on
`wasm32-unknown-unknown` -- the WASM Tests job died with
`RuntimeError: unreachable ... Instant::now ... PargArtifact::from_json`
while the wasm type-check was green. `LoadInstrument` now touches the
clock only when the instrument is on, and the job's pipeline reproduced
locally (wasm build -> bindgen 0.2.130 -> `package-wasm-ci.py` ->
`check-wasm-node.mjs`) reports `ok: true` on all 40 node checks.

## Slice 2, measured negative (2026-12-06)

Two follow-ups to the canonical tier were built and measured on the
same harness, and neither moved it:

- a chunked digest sink (one hash update per emitted character -> one
  per 8 KiB): the canonical phase stayed at 1.95-1.98 -> 1.96-1.97 ms on
  `ieee`; the whole load's apparent -5% was noise (the host sat at load
  ~19; the phase lines are the verdict);
- allocation-free number formatting (u64/i64 digits straight into the
  sink): the same.

The tier's cost is the traversal itself (the DOM walk, the key ordering
and the string escaping), not the hash boundary or the per-number
allocations. Both changes were reverted; what stays is the exactness
spec they produced (`canonical_sink_tests`: the digest equals the sha256
of the canonical TEXT -- every integer spelling, the escapes, a 20 KB
string), a pin the first slice did not have. The remaining load levers
are unchanged: the sealed path (a sealed bake skips the canonical tier
outright) and the binary wire.


## Lever 1, measured negative (2026-12-06): canonicalizing from the text

The next lever -- compute the canonical digest from the artifact's RAW
text and skip the DOM walk -- was built in three designs and measured
on the same harness (process CPU p50, 5 rotated rounds x 11 loads,
v1.6.1 vs the reader, host load 15-30):

| design | ieee scan | ieee hash | whole load |
|---|---|---|---|
| DOM walk (v1.6.1) | 1.35-1.40 | 0.6-0.9 | 4.43 ms |
| 1. serde decode per escaped string and per key | 2.3 | 0.35 | 6.5 ms (+40%) |
| 2. raw escape-by-escape transformer (no decode) | 2.3 | 0.35 | 5.32 ms (+20%) |
| 3. single pass with rollback marks | 3.1 | 0.2 | 6.5 ms |
| **floor: one branch per byte + string-state** | **0.70** | -- | -- |

All five largest artifacts lost by 14-20% on design 2, with disjoint
ranges. The DOM walk wins because the parsed map is already sorted and
its strings already decoded; a text reader must re-find every token
boundary, re-sort every object and re-classify every number, and at
this shape (12k objects, 21k strings, 8.6k numbers in 364 KB) the
per-token constant dominates, not byte throughput. Design 3 assumed
the compiler emits canonical key order; the text is in insertion order
(`{"name":..,"atom":..}`), so streaming fell back to buffering.

**The bound:** a reader AT the floor (0.70 ms scan + ~0.2 ms hash)
would take the canonical phase from ~2.0 to ~0.9 ms, the `ieee` load
from 4.4 to ~3.3 ms (-25%), and the unsealed 3 MB load from ~37 to
~28 ms -- the <= 20 ms term still fails, because the DOM parse that
supplies the artifact's values is the floor. The reader was exact (the
digest asserted equal to the DOM tier's on `ieee`; the whole corpus
loaded through it) and was reverted; the three designs and the probe
are kept as a patch for the day a lazy envelope needs a floor-speed
text verifier (`scratch/canonical-from-text-measured-negative.patch`).
The remaining levers are the lazy envelope (an API-level change) and
the binary wire (the format decision).
