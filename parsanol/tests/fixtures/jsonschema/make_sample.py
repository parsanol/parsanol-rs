#!/usr/bin/env python3
"""Build the committed deterministic MaskBench sample for the JSON
Schema lowering differential test (parsanol-rs#1227).

Usage:
    python3 make_sample.py <maskbench_data_dir> <output.jsonl> [stride]

Selects every `stride`-th task file of the GUIDANCE-aI JSONSchemaBench
MaskBench data (sorted by file name), keeps only tasks whose tests all
agree with the 2020-12 oracle the dataset was built with (jsonschema
Draft 2020-12 with the format checker, via `validator_for` on the
schema's declared dialect), and caps each kept task at 32 KB of JSON so
the fixture stays lean. Deterministic: same input directory, same
output bytes.

The emitted JSONL line:
  {"name": <stem>, "schema": <schema value>,
   "tests": [{"valid": <bool>, "data": <instance value>}, ...]}
"""
import json
import os
import sys

from jsonschema import Draft202012Validator
from jsonschema.validators import validator_for

FC = Draft202012Validator.FORMAT_CHECKER
MAX_LINE = 32 * 1024


def oracle_valid(schema, data):
    V = validator_for(schema)
    v = V(schema, format_checker=FC)
    return not list(v.iter_errors(data))


def main():
    root, out_path = sys.argv[1], sys.argv[2]
    stride = int(sys.argv[3]) if len(sys.argv) > 3 else 40
    files = sorted(f for f in os.listdir(root) if f.endswith(".json"))
    selected = files[::stride]
    kept = 0
    skipped_oracle = 0
    skipped_size = 0
    with open(out_path, "w") as out:
        for f in selected:
            try:
                task = json.load(open(os.path.join(root, f)))
            except Exception:
                continue
            schema = task.get("schema")
            tests = task.get("tests") or []
            if schema is None:
                continue
            try:
                V = validator_for(schema)
                V(schema, format_checker=FC)
            except Exception:
                skipped_oracle += 1
                continue
            ok = True
            for t in tests:
                try:
                    if oracle_valid(schema, t.get("data")) != bool(t.get("valid")):
                        ok = False
                        break
                except Exception:
                    ok = False
                    break
            if not ok:
                skipped_oracle += 1
                continue
            record = {
                "name": f[:-5],
                "schema": schema,
                "tests": [
                    {"valid": bool(t.get("valid")), "data": t.get("data")} for t in tests
                ],
            }
            line = json.dumps(record, separators=(",", ":"), ensure_ascii=False)
            if len(line) > MAX_LINE:
                skipped_size += 1
                continue
            out.write(line + "\n")
            kept += 1
    print(
        json.dumps(
            {
                "files": len(files),
                "selected": len(selected),
                "kept": kept,
                "skipped_oracle": skipped_oracle,
                "skipped_size": skipped_size,
            }
        )
    )


if __name__ == "__main__":
    main()
