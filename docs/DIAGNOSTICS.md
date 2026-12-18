# Structured parse diagnostics and recovery (rs#1010)

`parsanol-rs#1010` / `parsanol-ruby#646`: every runtime returns a
machine-readable diagnostic on a parse failure. The Rust engine is the
source of truth; the Ruby FFI error object, the C ABI, and the wasm
bindings forward the same JSON object.

## The diagnostic object

```json
{
  "code": "unexpected_token",
  "offset": 7,
  "line": 1,
  "column": 8,
  "expected": ["';'"],
  "rule_path": ["main", "pair"],
  "message": "Parse failed at offset 7 (line 1, column 8): expected ';'",
  "severity": "error"
}
```

| field | meaning |
|---|---|
| `code` | stable machine-readable code (catalog below) |
| `offset` | UTF-8 byte offset into the input |
| `line` | 1-based line |
| `column` | 1-based character column since the last newline |
| `expected` | expected terminal labels at the failure, deduplicated and sorted in byte order |
| `rule_path` | grammar rule names outermost-first (empty for bare portable grammars) |
| `message` | canonical message, identical for identical fields |
| `severity` | always `"error"` for parse diagnostics |

Determinism: `expected` is sorted/deduplicated; `offset` is bytes and
`column` counts characters; identical inputs on the tree walker, the
bytecode VM, and the PARG artifact wire produce byte-identical
objects.

## Severity / code catalog

All parse diagnostics have severity `error`. Lint diagnostics are a
separate, warning-tier surface.

| code | severity | meaning |
|---|---|---|
| `unexpected_token` | error | a terminal failed before the end of input |
| `unexpected_eof` | error | a terminal failed at the end of input |
| `trailing_input` | error | the root matched but input remained unconsumed |
| `invalid_grammar` | error | the grammar itself was rejected |
| `internal_error` | error | an internal engine invariant failed |
| `input_too_large` | error | input exceeded the configured size limit |
| `recursion_limit` | error | rule recursion exceeded its budget |
| `call_depth_limit` | error | engine call depth exceeded its budget |
| `timeout` | error | the parse exceeded its time budget |
| `memory_limit` | error | the parse exceeded its memory budget |
| `builder_error` | error | a streaming builder rejected a node |

The constants live in `parsanol::portable::diagnostic::codes` (the
`codes::ALL` slice is the catalog order the Ruby/TypeScript/Python
mirrors pin).

## Rust API

- `parsanol::ParseDiagnostic` — the serialisable struct
  (`serde_json` gives the JSON object above; `to_json()` / `to_value()`
  helpers included).
- `PortableParser::structured_diagnostic(&error)` — the diagnostic for
  a failed parse (fields filled from the parser's deepest-failure wire
  and rule stack).
- `PortableParser::set_rule_names(Arc<Vec<Option<String>>>)` — atom id
  → rule name table enabling `rule_path` tracking.
- `BytecodeVM::set_rule_names(...)`, `BytecodeVM::failure_rule_path()`,
  and `parse_with_vm_structured(program, input, arena, rule_names)` —
  the same fields from the bytecode VM.
- `PargError::diagnostic()` — `Some(ParseDiagnostic)` for `ParseWire`,
  `RecursionLimitExceeded`, and `CallDepthLimitExceeded`.
- `PargArtifact::parse_diagnostic(entry, input)` — `Ok(None)` on
  acceptance, `Ok(Some(diagnostic))` on a syntax rejection, `Err` for
  artifact/runtime aborts.
- `PargArtifact::rule_name_table(entry)` — the verified rule-name
  table derived from the envelope source (also feeds the PARG suite's
  rule paths).
- `PargError::ParseWire` carries `code`, `rule_path`, and `message`
  alongside the legacy `offset`/`line`/`column`/`expected`/`ranked`
  fields.

## Language doors

### Ruby FFI

The error raised from the Ruby extension keeps its legacy message
prefix and position marker, and appends one marker line:

```text
@@parsanol_diag:{"code":"unexpected_token",...}
```

Ruby's `raise_native_parse_error` strips the marker, builds the same
cause tree as before, and attaches the parsed object as
`Parsanol::ParseFailed#diagnostic` (`#to_h` in Ruby). Grammar wires
emitted by the Ruby compiler at parse time carry an optional
`rule_names` object (`{"rule_names": {"<atom id>": "<rule name>"}}`)
so native parses report `rule_path`; the baked envelope wire is
unchanged.

### C ABI

- `parsanol_parg_error` (and `parsanol_parg_error_prepared`) returns
  the failure wire JSON with the legacy `offset`/`ranked` keys **plus**
  `code`, `line`, `column`, `expected`, `rule_path`, `message`, and
  `severity`.
- `parsanol_parg_parse_with_reporter` /
  `parsanol_parg_parse_with_compatibility` envelope `error` objects
  carry the same fields.
- `parsanol_parg_parse_recovering` error objects carry `code`,
  `rule_path`, `message`, and `severity` in addition to
  `offset`/`line`/`column`/`expected`.

### WASM

- `parseShapeReport` (and the compatibility/call-depth wrappers) error
  objects carry the structured fields.
- `parseShapeDiagnostic(entry, input)` returns
  `{"ok": true, "shape": ...}` on acceptance or
  `{"ok": false, "diagnostic": {...}}` on a syntax rejection.

## Recovery / partial-parse hooks

The recovery machinery is unchanged in semantics and now documented as
the partial-parse contract:

- `PargArtifact::parse_shape_recovering(entry, input)` — `{"ok": true,
  "shape": ...}` on success; `{"ok": false, "partial": ..., "error":
  {...}, "resyncs": [...], "captures": {...}, "consumed_upto": ...}`
  on failure. The partial tree is the deepest root-repetition prefix
  matched before the failure, shaped like the root.
- `PargArtifact::parse_shape_recovering_with_spans(entry, input)` —
  the same envelope plus the additive `shape_spans` side table.
- `PargError::ParseWire` / `PargError::diagnostic()` expose the
  recovery error wire's structured fields.
- Declared recovery productions (`resync <rule> = <pattern>` in PARG)
  are documented in the PARG language guide and `docs/RECOVERY.md`;
  the recovery metric gate is `tests/recovery_metrics.rs`.
- `parse_shape_recovering` never fabricates success: the `ok: false`
  marker and `error` object are always present on a failed parse.

## Cross-runtime parity

`parsanol/tests/parg_diagnostics.rs` asserts one shared fixture
(`parsanol/tests/fixtures/parg_diagnostics_parity.json`) across:

1. the PARG `ParseWire` error,
2. `PargArtifact::parse_diagnostic`,
3. the `PortableParser` walker with its rule-name table,
4. the bytecode VM via `parse_with_vm_structured`.

The Ruby spec
`spec/parsanol/parg/structured_diagnostics_spec.rb` reads the mirrored
fixture (`spec/fixtures/parg_diagnostics_parity.json`) and asserts the
Ruby artifact parse path returns the identical object. Python and
TypeScript consume the same JSON wire through the C ABI / wasm doors;
their conformance suites can pin the same fixture without new code.
