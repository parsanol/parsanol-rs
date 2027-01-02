# The MaskBench differential sample

`maskbench_sample.jsonl` is a deterministic sample of the JSONSchemaBench
/ MaskBench tasks (`guidance-ai/jsonschemabench` at commit
`9a94995b9279ae3af3aed4b2629172790b968d14`, `maskbench/data/`), used
by `parsanol/tests/jsonschema_conformance.rs` to pin the JSON Schema
lowering (rs#1227) differentially: for every supported schema, every
oracle-valid test instance is accepted by the lowered PARG grammar and
every invalid instance is rejected.

## Generation

```sh
python3 -m venv venv && venv/bin/pip install "jsonschema[format]==4.23.0"
venv/bin/python -I make_sample.py <jsonschemabench>/maskbench/data maskbench_sample.jsonl 70
```

`make_sample.py` selects every 70th task file (sorted by name), keeps
only tasks whose `tests` all agree with the 2020-12 oracle the dataset
was built with — Python `jsonschema`'s `validator_for(schema)` (the
draft the schema's `$schema` declares) with the 2020-12
`FORMAT_CHECKER` — and drops tasks whose JSON line exceeds 32 KB.

The last run selected 162 of 11,306 files and kept 158 (4 over the
32 KB line cap), 605,496 bytes.

## Format

One JSON object per line:

```json
{"name": "<task stem>", "schema": <schema value>,
 "tests": [{"valid": true, "data": <instance value>}, ...]}
```

The test serializes `data` compactly (serde_json, in the file's key
order) and asks the artifact's `main` entry to parse it.
