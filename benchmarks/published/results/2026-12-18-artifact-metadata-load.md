# Compile-time metadata off the runtime load path — EXPRESS-sized load budgets (rs#1009)

The PARG envelope's compile-time metadata (`lint`, `source`, `docs`,
`tests`) is never read while parsing; it can dwarf the runtime grammar
(the EXPRESS artifact was ~963 KB, ~812 KB of it lint). This issue moves
that payload off the load path on both carriers and adds the stripping
helper, sidecar pairing, budgets and an EXPRESS-sized load gate.

- **Sealed JSON load** parses the top-level object with the four fields
  kept as raw JSON text (`serde_json::value::RawValue`), decoded only on
  a metadata accessor / whole-envelope read.
- **Packed load (index format 2)** moves the metadata fields to lazy
  body blocks; format-1 `.pargc` files still load.
- **`PargArtifact::strip_metadata_json`** emits the runtime artifact
  (metadata removed, canonical checksum re-derived, text re-sealed with
  the byte tier like Ruby's `Compiler.seal_json`) and
  **`strip_metadata_with_lint_sidecar`** the `parg.lint-meta` sidecar
  bound to the stripped artifact's checksum (parsanol-ruby#650).

## Protocol

Artifacts (sha256 of the exact file):

| artifact | bytes | shape | sha256 |
|---|---|---|---|
| `express-grammar.artifact.json` (lutaml/expressir) | 1,140,235 | sealed (`byte_checksum`), lint 940 KB + source 24 KB | `442178edeaf75b14eff89463a0da22e5922775a9545323b2b8ad031cc1d3d892` |
| `express.json` (lutaml/expressir-grammar) | 963,436 | unsealed (canonical tier), lint 812 KB + source 34 KB | `27f7ce885a6c4c1c69df8f637f3c3da7061c551fec4608dc196cd461a55c8425` |

- Harness: `cargo run --release --example artifact_load_probe -- <artifact> 15`
  (this PR). CPU is this process's user+sys via `getrusage`; wall is shown
  beside it; allocation count/bytes are the global allocator's delta
  across the call. Each leg is the minimum over 15 rounds. Host: macOS,
  112 users, load average 96–132 during the runs.
- `json.legacy-equivalent` reproduces the pre-#1009 sealed load shape in
  the probe: full `Value` parse + the zero-hole byte digest overlapped on
  a scoped thread + the top-level shape presence check.
- `json.stripped.load` loads `PargArtifact::strip_metadata_json`'s output
  (byte-sealed runtime artifact).
- `packed.load` / `packed.stripped.load` use `PargArtifact::pack` then
  `from_bytes` (index format 2; the legacy packed small envelope no
  longer carries the metadata).
- `json.load+materialize` is a skipping load followed by
  `envelope_value()` — the metadata decoded back into the tree.

## Sealed EXPRESS artifact (`express-grammar.artifact.json`, 1,140,235 B)

| leg | artifact bytes | CPU ms | wall ms | allocs | alloc MB |
|---|---|---|---|---|---|
| pre-#1009 equivalent | 1,140,235 | 3.978 | 3.477 | 46,324 | 7.71 |
| **`json.load` (metadata skipped)** | 1,140,235 | **2.966** | **2.341** | **38,833** | **6.55** |
| `json.full-value` (tree only) | 1,140,235 | 2.083 | 2.186 | 46,317 | 7.71 |
| `json.load+materialize` | 1,140,235 | 6.860 | 6.228 | 92,075 | 14.59 |
| **stripped JSON (re-sealed)** | **183,638** | **1.901** | **1.775** | **38,818** | **5.64** |
| **packed legacy (format 2)** | 1,076,587 | **0.527** | **0.527** | **101** | **1.04** |
| **packed stripped** | **127,409** | **0.065** | **0.065** | **70** | **0.13** |

The delta on the same artifact, same process, interleaved legs:

- metadata-skipping JSON load vs pre-#1009 equivalent: **−25% CPU**
  (3.98 → 2.97 ms), **−33% wall** (3.48 → 2.34 ms), **−16% allocations**
  (46.3k → 38.8k), **−15% allocated bytes** (7.71 → 6.55 MB). The
  structural parse loses ~1.2 ms (the metadata tree is never built); the
  fixed byte digest (~1.8 ms CPU on this host) is the remainder.
- the whole-tree read costs 6.86 ms — 2.3× the skipping load — proving
  the metadata stays undecoded at load.
- the stripped runtime artifact is **−84% bytes** and loads in 1.90 ms
  CPU (−36% vs the skipping legacy load, −52% vs pre-#1009).
- packed legacy: 0.53 ms CPU, 101 allocations, 1.04 MB (‑87% CPU vs
  pre-#1009, 460× fewer allocations) — metadata and grammar bodies both
  lazy.
- packed stripped: **0.065 ms CPU, 70 allocations, 0.13 MB** (61× faster
  CPU and 59× less allocated memory than the pre-#1009 load).

## Unsealed legacy EXPRESS artifact (`express.json`, 963,436 B)

An unsealed artifact's canonical `checksum` covers the whole payload
including metadata, so the loader must keep the full-tree canonical walk
for it; the stripping helper is what takes the metadata off that path.

| leg | artifact bytes | CPU ms | wall ms | allocs | alloc MB |
|---|---|---|---|---|---|
| `json.load` (canonical, full tree) | 963,436 | 6.362 | 6.363 | 44,375 | 5.72 |
| stripped JSON (re-sealed) | 123,988 | 1.275 | 1.180 | 25,272 | 3.44 |
| packed legacy | 918,513 | 0.450 | 0.451 | 81 | 0.88 |
| packed stripped | 87,011 | **0.045** | **0.045** | **56** | **0.09** |

Stripping an unsealed legacy artifact drops its load **−80% CPU**
(6.36 → 1.28 ms); the packed stripped runtime artifact loads in
**0.045 ms CPU** (−99.3%).

## Documented load-time budgets

Release cold load; enforced by `parsanol/tests/parg_load_budget.rs`
(debug builds scale the ceiling ×200):

| carrier | budget (ceiling) | at EXPRESS sizes | measured |
|---|---|---|---|
| JSON (sealed legacy or stripped + sealed) | 2.0 ms floor + 0.02 ms/KB | 24.3 ms @ 1.14 MB; 5.6 ms @ 184 KB | 2.97 / 1.90 ms |
| packed `.pargc` | 0.5 ms floor + 0.002 ms/KB | 0.75 ms @ 127 KB | 0.065 ms |

The test also asserts the EXPRESS-sized load takes the metadata-skipping
path (`metadata_skipped()`), that the stripped artifact parses to
byte-identical trees and pairs with its bindings artifact, that the
sidecar binds the stripped checksum, and that `schema_version` gates
(unsupported and malformed) still refuse through the skipping path.

## Synthetic sizes (criterion bench)

`cargo bench -p parsanol --no-default-features --bench artifact-load`
(`benches/artifact-load.rs`, sample-size 10, same loaded host, wall
medians — heavy-load noise; the process-CPU probe above is the
comparator). Sizes per size: sealed JSON / stripped JSON / sealed packed /
stripped packed.

| size | bytes | sealed JSON | stripped JSON | sealed packed | stripped packed |
|---|---|---|---|---|---|
| small (8 rules) | 17,251 / 14,570 / 12,926 / 10,160 | 268 µs | 243 µs | 25.6 µs | 32.0 µs |
| medium (32 rules, 512 warnings) | 110,888 / 49,328 / 94,634 / 34,090 | 1.015 ms | 1.045 ms | 67.6 µs | 34.7 µs |
| express (128 rules, 7,503 warnings) | 996,753 / 190,544 / 925,610 / 129,804 | 5.22 ms | 3.82 ms | 584 µs | 72.1 µs |

(`bench` prints the four byte counts per size; `json.full-value` is the
pre-#1009 tree pass for reference: 0.24 / 1.36 / 4.86 ms.) Microsecond
rows are sample-size noise; the packed carrier is sub-millisecond at every
size and 72 µs for the stripped EXPRESS grammar.

## Reproduce

```
cargo run --release --example artifact_load_probe -- \
  /path/to/express-grammar.artifact.json 15
cargo bench -p parsanol --no-default-features --bench artifact-load \
  -- --sample-size 10 --measurement-time 1 --warm-up-time 0.3 --noplot
cargo test -p parsanol --no-default-features --test parg_load_budget
```
