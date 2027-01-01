# Compact batch/slice parse API (rs#1263)

Downstream Rust crates (the LutaML LML wire, for one) parse many
documents against one compiled grammar and want the parser's compact
flat output without a larger owned representation. The `parsanol::batch`
module is that stable public entry: a reusable, shareable compiled
grammar handle, the tagged-u64 flat tree with zero-copy slices of the
input, and a batch loop that bounds its allocations.

```rust
use parsanol::batch::{BatchGrammar, FlatEvent};

// Compile an artifact entry once (or from_grammar / from_grammar_json).
let grammar = BatchGrammar::from_artifact_json(ARTIFACT_JSON, Some("main"))
    .expect("artifact entry compiles");

// Parse many inputs; the cell buffer is reused across the loop.
let mut tree = parsanol::batch::FlatTree::default();
for document in documents {
    grammar.parse_into(document, &mut tree).expect("parses");
    tree.visit(document, |event| {
        if let FlatEvent::Str(slice) = event {
            // `slice` is a zero-copy slice of `document`.
            consume(slice);
        }
    })
    .expect("valid flat wire");
}
```

`BatchGrammar` is `Send + Sync + Clone` (the compiled grammar and its
precomputed parser analyses are shared through `Arc`s), so one handle
can be shared across a worker pool: clone it or wrap it in an `Arc` and
parse from many threads at once.

## The handle

| Constructor | Use |
|---|---|
| `BatchGrammar::from_grammar(Grammar)` | a decoded portable grammar |
| `BatchGrammar::from_grammar_json(&str)` | a grammar object's JSON text |
| `BatchGrammar::from_artifact(&PargArtifact, entry)` | one entry of a verified artifact |
| `BatchGrammar::from_artifact_json(json, Option<&str>)` | artifact JSON; `None` takes the baked `default_entry` |

Construction decodes and analyses the grammar once; a parse never
re-reads the grammar source. `BatchGrammar::grammar()` returns the
compiled grammar.

## Parsing

| Method | Output |
|---|---|
| `parse(&str) -> Result<FlatTree, BatchError>` | one fresh tree |
| `parse_into(&str, &mut FlatTree) -> Result<(), BatchError>` | clears and reuses the tree's cell buffer |
| `parse_cells(&str, &mut Vec<u64>) -> Result<(), BatchError>` | the raw cell buffer |
| `parse_raw` / `parse_raw_into` / `parse_raw_cells` | the C ABI's collapsed raw tree (`parsanol_c_parse`) |
| `parse_batch(inputs)` | one tree per input |
| `parse_batch_each(inputs, |index, input, result| ...)` | a single reused tree per input |

`parse`/`parse_into` emit the parslet-compatible batch encoding (the
same transformation and bytes as `ffi::shared::parse_and_transform_flat`
and the native batch doors). `parse_raw*` emit the collapse-only
encoding the C ABI's `parsanol_c_parse` writes. Both are pinned
byte-for-byte against the one-shot doors in `parsanol/tests/batch_api.rs`.

## The flat tree

`FlatTree::cells()` is a `&[u64]` of tagged cells:

| Tag | Cell layout |
|---|---|
| `TAG_NIL` `0x00` | the tag alone |
| `TAG_BOOL` `0x01` | tag, 0 or 1 |
| `TAG_INT` `0x02` | tag, value |
| `TAG_FLOAT` `0x03` | tag, IEEE-754 bits |
| `TAG_STRING` `0x04` | tag, input byte offset, byte length |
| `TAG_ARRAY_START` `0x05` … `TAG_ARRAY_END` `0x06` | children in between |
| `TAG_HASH_START` `0x07` … `TAG_HASH_END` `0x08` | `TAG_HASH_KEY` + value pairs |
| `TAG_HASH_KEY` `0x09` | tag, byte length, `ceil(length / 8)` little-endian u64 chunks |
| `TAG_INLINE_STRING` `0x0A` | tag, byte length, chunks |
| `TAG_SYMBOL` `0x0B` | tag, byte length, chunks (name without the leading `:`) |

`TAG_STRING` cells are byte ranges into the parsed input.
`FlatTree::visit(input, |event| ...)` walks the tree in cell order and
resolves them to `FlatEvent::Str(&str)` slices of `input` — zero copy.
Inline strings, symbols and hash keys are decoded into a reusable
scratch buffer and lent to the callback (`FlatEvent::Inline`,
`Symbol`, `Key`). `FlatTree::input_slice(cell, input)` resolves one
`TAG_STRING` cell directly if you prefer to walk `cells()` yourself.

`visit` returns `FlatDecodeError` on a truncated, out-of-range or
unknown-tag stream rather than panicking.

## Bounded allocations

`parse_into` clears the tree and keeps its cell capacity, so a loop over
documents allocates only when a larger document arrives:

```rust
let mut tree = FlatTree::default();
for document in documents {
    grammar.parse_into(document, &mut tree)?;
    // tree.cells() now holds this document's cells
}
```

`parse_batch_each` does the same with one internal buffer; the callback
receives `Result<&FlatTree, BatchError>` per input.

## Limits and notes

- Dynamic/custom atoms that need a host callback are not callable from
  a pure-Rust parse (the same limit as the rest of the Rust API).
- `parse_into` takes the input by `&str`; the `TAG_STRING` offsets refer
  to that input and must be resolved against the same string (the
  `FlatEvent::Str` slices borrow it directly).
- `BatchGrammar` carries no mutable parse state; sharing it across
  threads is safe and each parse allocates its own arena.

## Benchmark

```
cargo bench -p parsanol --bench batch-api
```

The bench compares the reusable handle (`parse_into`) with the one-shot
`parse_and_transform_flat` (which re-decodes the grammar JSON per call)
and the `FlatTree::visit` decode walk, on a ~2 KB and a ~105 KB JSON
document parsed with the `constrain_fixtures/json.json` artifact.
