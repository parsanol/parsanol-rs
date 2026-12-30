# The shaped-tree wire floor: the binary shaped-tree wire (rs#1172)

Issue `parsanol/parsanol-rs#1172` ("SOTA 2028 (fourth edition)/5: the
shaped-tree wire floor for the Python parse call"). The engine half:
`parsanol::parg::binary_wire` (the `PSW1` wire, encode + validating
decode), the additive C ABI doors `parsanol_parg_parse_binary`,
`parsanol_parg_parse_prepared_binary`, `parsanol_parg_binary_free` (the
JSON wire stays the default for `parsanol_parg_parse` /
`parsanol_parg_parse_prepared`), and the Python half in
`parsanol-python` (the extension decodes the binary wire in one pass; the
receipt is `benchmarks/receipts/2026-12-30-shaped-wire-floor.md` there).

Engine tree: `feat/shaped-wire-floor-1172` (two commits on 1.8.36:
`548277a` the wire + C ABI, `bcc6ef1` the worker-side encode + encoder
diet). Host: shared macOS 23.1.0, Apple M1 Max (10 cores), 75 users;
every table carries the `uptime` line its run printed.

## The wire (`PSW1`)

`parsanol/src/parg/binary_wire.rs` is the format reference. After a
4-byte magic (`PSW1`): a key table, a string table, a shape table (the
distinct object key sequences), then the root value as typed tokens —
null/bool, i64 (zigzag varint) or u64 varint, f64 (8 bytes LE), string
table index, array, or object (shape index + one value per key). The
tables are what a decoder turns into shared Python/Ruby objects in one
pass: each key string is created once, each distinct string value once,
and re-encoded object values carry no keys at all.

`Outcome` now serializes to the requested wire **inside the parser-worker
call** (`ShapeJson` / `ShapeBinary` at `finish_shape`), so the calling
thread pays neither the encode nor the value's drop — the handoff floor
the 2026-12-30 PyO3 receipt measured.

## Engine-side probe

`parsanol/examples/binary_wire_probe.rs` (release, `cargo run --release
--example binary_wire_probe -- <artifact.json> <input.txt> 15 3`), on
`tests/constrain_fixtures/json.json` with the two Python-harness
documents (`benchmarks/parse_call_bench.py`). Thread CPU time,
interleaved per round (load averages 43.88 49.06 51.90):

| lane | input | JSON wire | binary wire | ratio | JSON encode | binary encode | parse+JSON wire | parse+binary wire |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1k | 1,034 B | 3,476 B | **1,574 B** | **0.453** | 4.44 µs | 5.22 µs | 228.0 µs | 233.3 µs |
| 100k | 110,349 B | 1,061,094 B | **259,124 B** | **0.244** | 1,575.2 µs | 1,703.2 µs | 165.2 ms | 168.4 ms |

(min of 15 rounds; medians were 4.85/5.79 µs at 1k and 1.61/1.77 ms at
100k; the parse+wire lanes are dominated by the engine parse, and the
100k median parse+wire 277.9 ms binary vs 344.3 ms JSON reflects the
host's burst load, not the wire). The binary encode is 1.2× the JSON
encode at 1k and 1.08× at 100k while the wire is 0.45×/0.24× the bytes,
and its encode and value drop both run on the worker.

## The Python cell (summary; full tables in the parsanol-python receipt)

With the compiled PyO3 extension decoding the binary wire
(`parsanol-python` branch `feat/pyo3-shared-wire-1172`), calling-thread
CPU per call, interleaved legs on this host (load 27–31):

| lane | 1.8.36 wheel cell | in-process JSON-wire leg | **binary-wire cell** | acceptance |
|---|---:|---:|---:|---|
| 1k | 22.29 µs (receipt 18.36 µs) | 16.6–18.9 µs | **11.01 µs min** (repeats 9.28–11.13) | ≤ 12 µs: **met** |
| 100k | 6.22 ms (receipt 6.05 ms) | 5.77 ms | **3.32 ms min** | ≤ 4.5 ms: **met** |

Python-side (cell − handoff): 1k 11.01 − 5.04 = **5.97 µs** (≤ 8 µs
met); 100k 3.32 − 0.036 = **3.29 ms**. The 1.8.36 wheel and the
in-process JSON-wire leg bound the same tree; the difference between
them is the `artifact.parse` fast path, which applies to both wires.

## Tests

- `parsanol/tests/parg_binary_wire.rs` — **6 passed**: encode/decode
  round-trip over every value kind in key order, extreme numbers
  (i64 min/max, u64 large, floats), string-table dedupe, malformed-wire
  refusals, and the C ABI parity against the JSON wire on the fixture,
  the one-shot door, a rejected input and a packed artifact entry.
- `parsanol/tests/parg_c_abi.rs` — **7 passed** (the existing C ABI pins
  with the Outcome refactor).
- Python: `pytest tests -q` — **185 passed, 13 skipped** with the
  extension + vendored cdylib and the corpus linked (the 13 skips are the
  environment-gated ones; see the Python receipt).
