# Packed artifacts (format v2)

A compiled grammar is a **checksummed artifact**. Until format v2 every
runtime loaded it as JSON text. The packed artifact is the same artifact
as bytes: one digest over the file, and a load that does not build the
whole tree.

- **The load drops 87-93%** on the real artifacts (the largest, 364 KB:
  4.44 ms -> 0.32 ms of CPU).
- **Nothing about the contract changes.** The envelope, its members, the
  canonical `checksum` the compiler computes and the
  [parsanol-tree/v2](PARSANOL-SHAPE-v2.md) output contract are exactly
  what they were; a packed load is indistinguishable from the JSON load
  of the artifact it was packed from. JSON artifacts stay loadable
  forever.
- **Provenance stays.** Only an artifact that passed the JSON load's own
  verification is ever packed. The digest over the packed bytes is the
  byte-exact proof (the sealed-bake model); the canonical checksum rides
  inside as provenance.

## Why a binary encoding alone was not enough

Building the envelope's tree is the cost of a load, not parsing the text.
Measured on the 364 KB `ieee` artifact (release build, min of 15):

| text -> tree | ms |
|---|---|
| JSON text -> `Value` | 3.34 |
| MessagePack bytes -> the same `Value` | 3.07 |
| CBOR bytes -> the same `Value` | 4.19 |

The tree is ~45,000 allocations (12k objects, 21k strings, 8.6k numbers).
So the packed format is organized so that **a load never builds it**: the
small envelope decodes at load, and each entry's grammar decodes from its
own block the first time that entry is used.

## The format

```text
offset  size
0       8      magic "PARGBIN1"
8       32     sha256 over everything after it
40      4      index length, little-endian
44      ...    index     MessagePack: format version, the SMALL envelope,
                          the body blocks, each touched entry's member order
44+n    ...    body      the entry grammar bodies, MessagePack, concatenated
```

- **The small envelope** is the artifact envelope with every entry's
  `grammar` and `resync` members taken out — and, in index format 2
  (rs#1009), the four compile-time metadata members (`lint`, `source`,
  `docs`, `tests`) moved to their own lazy blocks. What remains is the
  scalars (`shape`, `version`, `schema_version`, `grammar`, `checksum`,
  `compiler_version`, `edition`, `binding_version`, `source_hash`,
  `semantics_hash`), the entries' other members (`root`, `bindings`),
  `preprocess`, `tables`, `render`, `derive`, `default_entry`.
- **The body blocks** are the removed members, one block each, with their
  offset and length in the index: the entry `grammar`/`resync` bodies,
  and (index format 2) the top-level metadata fields.
- **The member order** of every touched entry and the envelope's original
  top-level member order are recorded, so the whole
  tree reassembles in the order the JSON had it.
- The encoding is MessagePack through serde (`rmp-serde`): a standard
  self-describing format. The tree is a `serde_json::Value` on every
  side of it, so the same bytes decode to the same tree everywhere.
- **Packing is deterministic**: the same artifact packs to the same
  bytes, so a packed file caches and verifies like any build output.
- **The file is `<name>.pargc`** -- the compiled form of a `<name>.parg`
  -- and it is a build output: never committed to a source repository;
  produced locally, or shipped inside a package payload (a gem, a wheel,
  an npm package) for the runtimes that load it.

The container version is the magic's last byte; the index carries its own
`format` version. Format 2 adds the lazy metadata blocks; a loader
accepts formats 1 and 2 (a format-1 file keeps its metadata inline in
the small envelope) and refuses any other. A pre-#1009 engine asked to
load a format-2 file refuses it loudly ("unsupported format version")
rather than silently loading a tree without its metadata members.

## The verification model

| | JSON artifact | packed artifact |
|---|---|---|
| verified by | the byte tier (a sealed bake) or the canonical tier (the JSON walk) | one sha256 over the file's bytes |
| grammar bodies | in the text | decode on first use |
| compile-time metadata | skipped on a sealed load (raw JSON slices, decode on first read); part of the canonical payload on an unsealed load | lazy block (index format 2), decodes on first read |
| a flipped byte | refuses (`ChecksumMismatch` / `ChecksumCompilerMismatch`) | refuses (`ChecksumMismatch`), whatever region it lies in |
| canonical `checksum` | verified | carried as provenance; verified before packing |

`PargArtifact::pack(json)` runs `from_json` first -- every JSON tier,
byte or canonical -- and packs only a verified envelope. There is no
other way to produce a packed artifact from this engine, so a packed
file's provenance chain is its JSON's.

## What a load costs

Process CPU p50, 6 rotated rounds x 11 loads, host load 13-17. "First
use" is `prepared_grammar` on every entry, where the packed load pays its
block decodes.

| artifact | bytes | load JSON | load packed | | first use JSON -> packed | load + first use |
|---|---|---|---|---|---|---|
| ieee | 364,001 | 4.44 ms | **0.32 ms** | -93% | 2.76 -> 4.65 ms | 7.20 -> 4.96 ms (-31%) |
| nist | 190,025 | 1.94 ms | **0.18 ms** | -91% | 0.99 -> 1.65 ms | 2.93 -> 1.84 ms (-37%) |
| iso | 174,197 | 2.07 ms | **0.28 ms** | -87% | 0.97 -> 1.71 ms | 3.04 -> 1.99 ms (-35%) |
| bsi | 139,448 | 1.40 ms | **0.13 ms** | -90% | 0.66 -> 1.17 ms | 2.06 -> 1.30 ms (-37%) |
| iec | 93,832 | 1.09 ms | **0.11 ms** | -90% | 0.58 -> 1.01 ms | 1.67 -> 1.12 ms (-33%) |

**The trade, stated:** a packed load moves each entry's grammar decode to
that entry's first use, which costs about what the JSON parse of that
part cost. Load plus the first use of every entry still drops 31-37%,
and a consumer that loads an artifact and uses one of several entries
pays less still. At ~0.9 us/KB a 3 MB artifact loads in ~2.7 ms.

## Compile-time metadata on the runtime path (rs#1009)

Four top-level envelope members are compile-time-only — never read while
parsing: `lint` (order-dependence warnings), `source` (the embedded PARG
text), `docs` (rule doc comments) and `tests` (the inline test list).
On a large grammar the lint payload alone can dwarf the runtime grammar
(the EXPRESS artifact was ~963 KB, ~812 KB of it lint). Both carriers now
keep those four fields off the load path:

- **JSON load.** A sealed artifact (one with `byte_checksum`) verifies
  its bytes first; the loader then parses the envelope with the four
  fields kept as raw JSON text (`serde_json::value::RawValue` slices,
  validated but never decoded into a `Value` tree). A metadata accessor,
  `tests()`, `source()` or the whole-envelope read decodes a field on its
  first ask; a load that only parses never decodes them. An **unsealed**
  artifact's canonical `checksum` covers the whole payload including the
  metadata, so it keeps the full-tree parse (and the canonical walk) —
  the checksum contract is unchanged. `artifact.metadata_skipped()` says
  whether the load took the skipping path.
- **Packed load (index format 2).** `pack` moves the metadata fields to
  lazy body blocks like an entry's grammar; the small envelope keeps
  every runtime member in its original order (the original top-level
  member order rides the index). Format-1 files (metadata inline) still
  load.
- **Stripping helper.** `PargArtifact::strip_metadata_json(text)` loads
  and verifies a JSON artifact, removes the four fields and re-derives
  the canonical `checksum` over the runtime payload — the runtime
  artifact the sidecar contract describes (parsanol-ruby#640). The
  emitted text is re-sealed with the byte tier using the same
  `Compiler.seal_json` protocol as `parg compile --lint-sidecar`
  (parsanol-ruby#650), so the stripped artifact loads on the sealed fast
  path; `artifact.metadata_stripped_envelope()` returns the same
  envelope without the seal. `source_hash`, `semantics_hash` and the
  bindings pairing pins are kept; stripping is a representation change,
  not a grammar change. `PargArtifact::strip_metadata_with_lint_sidecar(text)`
  also returns the `parg.lint-meta` sidecar text (sorted keys, trailing
  newline, `artifact_checksum` bound to the stripped artifact's
  checksum), byte-compatible with the Ruby compiler's
  `Compiler.lint_meta_json`.
- **Compatibility.** A metadata-absent artifact (the sidecar emission)
  loads and parses identically — trees are byte-identical; `source()`
  and `tests()` simply answer `None` / empty. Legacy artifacts with
  `lint`/`source` still load and expose their metadata lazily. The
  `schema_version` gate runs on both carriers and both paths.

`PargArtifact::strip_metadata_json` does not decode the skipped
metadata, so stripping a sealed EXPRESS-sized artifact is a load plus a
serialization, not a full metadata parse.

Documented cold-load ceilings (release; `parsanol/tests/parg_load_budget.rs`
scales them ×200 for debug builds): JSON `2.0 ms floor + 0.02 ms/KB`,
packed `.pargc` `0.5 ms floor + 0.002 ms/KB`. The EXPRESS-sized
measurements, the small/medium/express bench (`benches/artifact-load.rs`)
and the probe (`parsanol/examples/artifact_load_probe.rs`) are in
`benchmarks/published/results/2026-12-18-artifact-metadata-load.md`.

## Rust

```rust,ignore
use parsanol::PargArtifact;

// Produce: verify the JSON artifact with the JSON load's own tiers,
// then pack it. Deterministic bytes.
let text = std::fs::read_to_string("calculator.json")?;
let bytes = PargArtifact::pack(&text)?;

// Load: the digest over the bytes and the envelope checks.
let artifact = PargArtifact::from_bytes(&bytes)?;
assert!(artifact.is_packed());

// Or let the file decide: `from_path` loads whichever format it is.
let artifact = PargArtifact::from_path("calculator.pargc")?;
```

- `PargArtifact::from_bytes(&[u8])` -- the packed load.
- `PargArtifact::pack(json: &str)` / `artifact.to_binary()` -- produce
  the bytes from a verified artifact.
- `PargArtifact::from_path(path)` -- reads the file; the magic opens a
  packed artifact, anything else is JSON text.
- `PargArtifact::is_packed()`, `parsanol::parg::packed::is_packed(&[u8])`,
  `parsanol::parg::packed::MAGIC`.
- `artifact.envelope_value()` -- the whole tree; on a packed load it is
  assembled once, in the original member order, for the pure functions
  that take it (export, schema).
- `artifact.small_envelope()` -- the envelope without the grammar bodies
  on a packed load (the whole envelope otherwise).
- Everything else -- `grammar`, `prepared_grammar`, `parse_shape`,
  `apply_bindings`, `render_string`, `derive_string`, `run_tests`,
  `export`, `entry_names`, `checksum`, `source_hash` -- reads exactly as
  on a JSON load.
- `PargArtifact::metadata_skipped()` -- whether the load skipped
  compile-time metadata (kept lazily).
- `PargArtifact::strip_metadata_json(json)` /
  `PargArtifact::strip_metadata_with_lint_sidecar(json)` /
  `artifact.metadata_stripped_envelope()` -- the runtime-artifact
  stripping helper (rs#1009). `parg::metadata::strip_runtime`,
  `parg::metadata::lint_sidecar_json` and
  `parg::metadata::METADATA_FIELDS` are the primitives.

## The C ABI

The artifact functions that take JSON take it as NUL-terminated C
strings; a packed artifact carries NUL bytes, so it has byte-based doors
(`parsanol-ffi/include/parsanol.h`):

| function | |
|---|---|
| `parsanol_parg_pack(artifact_json, &out_len)` | verify a JSON artifact, then pack it: an owned buffer of `*out_len` bytes |
| `parsanol_parg_pack_free(bytes, len)` | free that buffer, once |
| `parsanol_parg_artifact_load(bytes, len)` | load a packed artifact once: an owned handle, or NULL and the last error |
| `parsanol_parg_artifact_prepare(artifact, entry)` | an entry as the **existing** prepared-grammar handle (`parsanol_parg_parse_prepared`, `parsanol_parg_error_prepared`, `parsanol_parg_grammar_free`); the block decodes here, once |
| `parsanol_parg_artifact_small_envelope_json(artifact)` | the envelope without the grammar bodies, as JSON text (owned; `parsanol_parg_free`) |
| `parsanol_parg_artifact_envelope_json(artifact)` | the whole envelope as JSON text (owned; `parsanol_parg_free`) |
| `parsanol_parg_artifact_free(artifact)` | free the handle, once |

A runtime that holds its envelope as data loads the small envelope once
and prepares each entry it parses; one that needs the whole tree asks
for it and pays the decode.

## WebAssembly

| export | |
|---|---|
| `packArtifact(artifactJson)` | `Uint8Array`: the packed bytes of a verified JSON artifact |
| `packedArtifactFromBytes(bytes)` | a loaded packed artifact, as a `PargArtifactJs` (whose constructor takes JSON text, as before) |
| `wasmParserFromPackedArtifact(bytes, entry)` | a `WasmParser` over one entry; the block decodes here |
| `artifact.smallEnvelopeJson()` / `artifact.envelopeJson()` | the envelope without the grammar bodies / the whole envelope |

The two loaders are free functions on purpose: wasm-bindgen places an
associated function of an `impl` block on the prototype, where a factory
cannot be called; a free function returning the type is the door.

## Ruby (the extension)

The Ruby runtime's engine tier is the Magnus extension, so the packed
artifact's doors live there (`Parsanol::PARG::Packed` binds them):

| door | |
|---|---|
| `_parg_pack(json)` | verify a JSON artifact with the JSON load, then pack it |
| `_parg_artifact_load(bytes)` | load once: the digest over the bytes and the envelope checks; a handle |
| `_parg_artifact_small_envelope_json(handle)` | the envelope without the grammar bodies |
| `_parg_artifact_entry_body_json(handle, entry)` | that entry's `grammar` and `resync` members, decoded on first ask |
| `_parg_artifact_entry_grammar_json(handle, entry)` | that entry's portable grammar wire as JSON text, nil when absent |
| `_parg_artifact_envelope_json(handle)` | the whole tree, assembled on this call |
| `_parg_artifact_release(handle)` | free the handle |

The doors follow the extension's grammar-handle conventions (a
plain-data registry behind a mutex, an atomic counter), so they are
Ractor-callable and no Ruby object crosses them. The per-entry doors are
what let a runtime that reads the envelope as data parse entry by entry
without assembling the tree: `Parsanol::PARG::Artifact` holds the small
envelope and takes one entry's wire at a time.

## Compatibility

- **JSON artifacts do not change** and stay loadable by every engine.
  A `.json` and a `.pargc` of the same artifact carry the same envelope
  and the same canonical `checksum`.
- The artifact's shape contract
  ([parsanol-tree/v2](PARSANOL-SHAPE-v2.md)) is untouched: the carrier
  changed, not the contract.
- A loader refuses: a damaged magic ("not a packed artifact"), a digest
  mismatch, an index that overruns the file, an unsupported index format,
  a block that overruns the body, JSON text handed to `from_bytes`.
- Index format 2 (rs#1009) adds lazy metadata blocks; a loader accepts
  formats 1 and 2 and refuses any other. A pre-#1009 engine refuses a
  format-2 file loudly instead of loading it without its metadata
  members.
- Adding a packed file beside the JSON is additive: every loader that
  sniffs the magic (`PargArtifact::from_path`) keeps loading the JSON
  files it loaded before.

## Provenance

The format and its entry points landed in rs#863 (engine 1.7.0); the
envelope accessors followed in the same release. The measurements above
are the PR's rotated A/B -- three arms: v1.6.1's JSON load, the
branch's JSON load (the control, equal to v1.6.1's) and the branch's
packed load. The corpus gate replays every pubid-grammar artifact through
both loads with identical trees, bound maps, renders and derivations.

The metadata-skipping load path, the index format 2 metadata blocks, the
stripping helper / `parg.lint-meta` sidecar, the load budgets and the
EXPRESS-sized load gate landed in rs#1009 (engine 1.8.15); the receipt is
`benchmarks/published/results/2026-12-18-artifact-metadata-load.md`.
