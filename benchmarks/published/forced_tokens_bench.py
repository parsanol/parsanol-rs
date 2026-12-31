#!/usr/bin/env python3
"""The forced-token benchmark (parsanol-rs#1229).

Measures forced-token (jump-forward) detection on MaskBench-class
material: the guidance-ai/jsonschemabench `maskbench/data` task files,
a HuggingFace tokenizer (the MaskBench table's Llama-3 vocabulary), and
the valid instances the MaskBench runner serializes
(`json.dumps(data, ensure_ascii=False)` — the "regular JSON" table; pass
`--compact` for its `separators=(",", ":")` twin).

MaskBench's data holds full JSON Schemas; the engine's JSON Schema
lowering is rs#1227, so this bench carries a deliberately small,
bench-local schema -> PARG source emitter (objects with all properties
required and `additionalProperties: false`, arrays, strings, numbers,
booleans, null, enums/consts, `{}` — nothing else; every other schema is
skipped and counted). The PARG source is compiled by the engine's own
`compile_parg` example (`parsanol/parg/frontend/envelope.rs`).

The simulation (run on both engines, over the same compiled schemas,
instances, vocabulary, and deterministic "model"):

  * the "model" at a branching state is the longest vocabulary token that
    is a prefix of the remaining instance text (a pure function of the
    vocabulary list and the text — the same sampler on both sides);
  * if the engine reports a forced run at the current state, its tokens
    are appended without a model step (counted as forced tokens/bytes);
  * otherwise one "model" token is sampled and appended;
  * the loop ends when the instance text is consumed.

Outputs the forced-token share (forced tokens / all emitted tokens), the
forced-byte share, the model calls skipped against the greedy baseline,
and the parsanol forced-step cost against the plain mask advance.

Cargo examples it drives (build first: `cargo build -p parsanol
--example compile_parg --example forced_tokens_probe`):
  --compiler <target>/examples/compile_parg
  --probe    <target>/examples/forced_tokens_probe
"""

from __future__ import annotations

import argparse
import collections
import json
import os
import subprocess
import sys


# ---------------------------------------------------------------------------
# The bench-local JSON Schema -> PARG source emitter (rs#1227 is the real
# lowering). Every unsupported schema is skipped; the skip reasons are
# counted in the report.
# ---------------------------------------------------------------------------

ANNOTATIONS = {
    "title", "description", "$schema", "$id", "id", "$comment",
    "default", "examples", "definitions", "$defs",
    "x-intellij-html-description",
}
SUPPORTED = {
    "type", "properties", "required", "additionalProperties", "items",
    "enum", "const",
} | ANNOTATIONS

HELPERS = """\
  ws = *( %x20 / %x09 / %x0A / %x0D )
  digit = %x30-39
  int = %x30 / ( %x31-39 *digit )
  frac = %x2E 1*digit
  exp = ( %x65 / %x45 ) [ %x2B / %x2D ] 1*digit
  number = ( [ %x2D ] int [ frac ] [ exp ] )
  string_body = *( %x20-21 / %x23-5B / %x5D-10FFFF / %x5C ( %x22 / %x5C / %x2F / %x62 / %x66 / %x6E / %x72 / %x74 / ( %x75 4*( %x30-39 / %x41-46 / %x61-66 ) ) ) )
  string = ( %x22 string_body %x22 )
  true_lit = ( %x74 %x72 %x75 %x65 )
  false_lit = ( %x66 %x61 %x6C %x73 %x65 )
  null_lit = ( %x6E %x75 %x6C %x6C )
  value = ( object_any / array_any / string / number / true_lit / false_lit / null_lit )
  object_any = ( %x7B ws [ member_any *( ws %x2C ws member_any ) ] ws %x7D )
  member_any = ( string ws %x3A ws value )
  array_any = ( %x5B ws [ value *( ws %x2C ws value ) ] ws %x5D )
"""


class Unsupported(Exception):
    pass


def _literal_bytes(text: str) -> str:
    out = ["%x22"]
    for ch in text:
        o = ord(ch)
        if ch in ('"', "\\") or o < 0x20 or o >= 0x7F:
            raise Unsupported(f"string literal char {ch!r} not ASCII-printable")
        out.append("%%x%02X" % o)
    out.append("%x22")
    return " ".join(out)


def _literal_char_string(text: str) -> str:
    out = []
    for ch in text:
        o = ord(ch)
        if o < 0x20 or o >= 0x7F:
            raise Unsupported(f"literal char {ch!r} not ASCII-printable")
        out.append("%%x%02X" % o)
    return " ".join(out)


def _literal_scalar(value) -> str:
    if value is True:
        return "true_lit"
    if value is False:
        return "false_lit"
    if value is None:
        return "null_lit"
    if isinstance(value, str):
        return _literal_bytes(value)
    if isinstance(value, int):
        return _literal_char_string(json.dumps(value))
    if isinstance(value, float):
        return _literal_char_string(repr(value))
    raise Unsupported(f"non-scalar literal {value!r}")


def emit_parg(schema, name: str = "MaskBenchSchema") -> str:
    rules = []
    counter = [0]

    def new_rule(expr: str) -> str:
        rule = f"s{counter[0]}"
        counter[0] += 1
        rules.append((rule, expr))
        return rule

    def emit_value(node) -> str:
        if node is True:
            return "value"
        if node is False:
            raise Unsupported("false schema")
        if not isinstance(node, dict):
            raise Unsupported("non-object schema")
        unknown = set(node) - SUPPORTED
        if unknown:
            raise Unsupported(f"keywords {sorted(unknown)}")
        if "enum" in node:
            values = node["enum"]
            if not isinstance(values, list) or not values:
                raise Unsupported("empty enum")
            return new_rule("( " + " / ".join(f"( {_literal_scalar(v)} )" for v in values) + " )")
        if "const" in node:
            return new_rule(f"( {_literal_scalar(node['const'])} )")
        t = node.get("type")
        if t is None:
            if "properties" in node or "required" in node or "additionalProperties" in node:
                t = "object"
            elif "items" in node:
                t = "array"
            else:
                return "value"
        if isinstance(t, list):
            if not t:
                raise Unsupported("empty type list")
            alts = []
            for tt in t:
                sub = dict(node)
                sub["type"] = tt
                alts.append(f"( {emit_value(sub)} )")
            return new_rule("( " + " / ".join(alts) + " )")
        if t == "object":
            props = node.get("properties")
            required = node.get("required") or []
            ap = node.get("additionalProperties")
            if props:
                if not isinstance(props, dict):
                    raise Unsupported("properties not an object")
                if set(props) != set(required):
                    raise Unsupported("not all properties required")
                if ap is not False:
                    raise Unsupported("properties with additionalProperties not false")
                parts = ["%x7B", "ws"]
                for i, (key, sub) in enumerate(props.items()):
                    if i > 0:
                        parts += ["ws", "%x2C", "ws"]
                    parts.append(_literal_bytes(key))
                    parts += ["ws", "%x3A", "ws"]
                    parts.append("( " + emit_value(sub) + " )")
                parts += ["ws", "%x7D"]
                return new_rule("( " + " ".join(parts) + " )")
            if ap is False:
                return new_rule("( %x7B ws %x7D )")
            if isinstance(ap, dict):
                raise Unsupported("additionalProperties schema")
            return "object_any"
        if t == "array":
            items = node.get("items")
            if isinstance(items, list):
                raise Unsupported("tuple items")
            item = emit_value(items) if items is not None else "value"
            return new_rule(f"( %x5B ws [ ( {item} ) *( ws %x2C ws ( {item} ) ) ] ws %x5D )")
        if t == "string":
            return "string"
        if t in ("number", "integer"):
            return "number"
        if t == "boolean":
            return new_rule("( true_lit / false_lit )")
        if t == "null":
            return "null_lit"
        raise Unsupported(f"type {t!r}")

    root = emit_value(schema)
    body = "\n".join(f"  {rule} = {expr}" for rule, expr in rules)
    return (
        f'grammar {name} version "1.0.0" edition 2 {{\n'
        f"{HELPERS}{body}\n"
        f"  main = ( ws ( {root} ) ws )\n"
        f"  entry main: main\n"
        f"}}\n"
    )


def valid_instances(task: dict, compact: bool = False) -> list[str]:
    out = []
    for test in task.get("tests") or []:
        if test.get("valid"):
            if compact:
                out.append(
                    json.dumps(test.get("data"), separators=(",", ":"), ensure_ascii=False)
                )
            else:
                out.append(json.dumps(test.get("data"), ensure_ascii=False))
    return out


def select_tasks(data_dir: str, samples: int, compact: bool):
    files = sorted(f for f in os.listdir(data_dir) if f.endswith(".json"))
    reasons = collections.Counter()
    emitted = []
    for f in files:
        try:
            with open(os.path.join(data_dir, f)) as fh:
                task = json.load(fh)
        except Exception:
            reasons["bad json"] += 1
            continue
        meta = task.get("meta") or {}
        if not set(meta.get("features") or []) <= {"additionalProperties", "items", "enum"}:
            reasons["features"] += 1
            continue
        instances = valid_instances(task, compact=compact)
        if not instances:
            reasons["no valid"] += 1
            continue
        try:
            source = emit_parg(task["schema"], name="MaskBench")
        except Unsupported as e:
            reasons["unsupported: " + str(e)[:50]] += 1
            continue
        emitted.append({"file": f, "split": f.rsplit("_", 1)[0], "source": source,
                        "instances": instances})
    total_instances = sum(len(e["instances"]) for e in emitted)
    if samples and len(emitted) > samples:
        step = len(emitted) / samples
        sample = [emitted[int(i * step)] for i in range(samples)]
    else:
        sample = emitted
    jobs, instances = [], {}
    for i, e in enumerate(sample):
        name = f"mb{i:04d}"
        jobs.append({"name": name, "source": e["source"], "file": e["file"], "split": e["split"]})
        instances[name] = e["instances"]
    summary = {
        "files": len(files),
        "emitted_schemas": len(emitted),
        "emitted_instances": total_instances,
        "sample_schemas": len(jobs),
        "sample_instances": sum(len(v) for v in instances.values()),
        "splits": dict(collections.Counter(e["split"] for e in emitted).most_common(12)),
        "skip_reasons": dict(reasons.most_common(12)),
    }
    return jobs, instances, summary


# ---------------------------------------------------------------------------
# Tokenizer vocabulary (the engine's [{"id","text"}] wire)
# ---------------------------------------------------------------------------

def build_vocab(tokenizer_json: str, out_path: str) -> dict:
    from tokenizers import Tokenizer

    tk = Tokenizer.from_file(tokenizer_json)
    n = tk.get_vocab_size(with_added_tokens=True)
    entries = []
    skipped_empty = 0
    skipped_invalid = 0
    for i in range(n):
        s = tk.decode([i], skip_special_tokens=False)
        if not s:
            skipped_empty += 1
            continue
        if "\ufffd" in s:
            skipped_invalid += 1
            continue
        entries.append({"id": i, "text": s})
    with open(out_path, "w") as fh:
        json.dump(entries, fh, ensure_ascii=False)
    return {
        "vocab_size": n,
        "kept": len(entries),
        "skipped_empty": skipped_empty,
        "skipped_invalid_utf8": skipped_invalid,
    }


# ---------------------------------------------------------------------------
# llguidance comparator
# ---------------------------------------------------------------------------

def run_llguidance(data_dir, jobs, instances, vocab_path, tokenizer_json, out_path):
    import llguidance as llg
    from tokenizers import Tokenizer

    vocab = json.load(open(vocab_path))
    text_map = {e["text"]: e["id"] for e in vocab}
    max_len = max(len(t) for t in text_map)
    backend = Tokenizer.from_file(tokenizer_json)
    backend.no_padding()
    backend.no_truncation()
    eos = backend.token_to_id("<|end_of_text|>")
    lt = llg.LLTokenizer(backend.to_str(), eos_token=eos, slices=None)

    def greedy(rest):
        for length in range(min(max_len, len(rest)), 0, -1):
            tid = text_map.get(rest[:length])
            if tid is not None:
                return tid, length
        return None

    def baseline_tokens(text):
        pos = n = 0
        while pos < len(text):
            pick = greedy(text[pos:])
            if pick is None:
                break
            pos += pick[1]
            n += 1
        return n

    per_instance = []
    failed = 0
    totals = {"instances": 0, "schemas": 0, "tokens": 0, "forced_tokens": 0,
              "forced_bytes": 0, "model_calls": 0, "baseline_tokens": 0}
    for job in jobs:
        name = job["name"]
        task = json.load(open(os.path.join(data_dir, job["file"])))
        grammar = llg.LLMatcher.grammar_from_json_schema(task["schema"])
        for idx, text in enumerate(instances[name]):
            m = llg.LLMatcher(lt, grammar)
            if m.is_error():
                failed += 1
                per_instance.append({"schema": name, "instance": idx, "ok": False})
                continue
            pos = tokens = forced_tokens = forced_bytes = model_calls = 0
            raw = text.encode()
            ok = True
            while pos < len(text):
                ff = m.compute_ff_tokens()
                if ff:
                    covered = b"".join(
                        backend.decode([i], skip_special_tokens=False).encode() for i in ff
                    )
                    if not raw[pos:].startswith(covered) or m.try_consume_tokens(ff) != len(ff):
                        ok = False
                        break
                    forced_tokens += len(ff)
                    forced_bytes += len(covered)
                    tokens += len(ff)
                    pos += len(covered)
                    continue
                pick = greedy(text[pos:])
                if pick is None or not m.consume_token(pick[0]):
                    ok = False
                    break
                pos += pick[1]
                model_calls += 1
                tokens += 1
            if not ok:
                failed += 1
                per_instance.append({"schema": name, "instance": idx, "ok": False})
                continue
            per_instance.append({
                "schema": name, "instance": idx, "ok": True, "bytes": len(text),
                "baseline_tokens": baseline_tokens(text), "tokens": tokens,
                "forced_tokens": forced_tokens, "forced_bytes": forced_bytes,
                "model_calls": model_calls,
            })
            totals["instances"] += 1
            totals["tokens"] += tokens
            totals["forced_tokens"] += forced_tokens
            totals["forced_bytes"] += forced_bytes
            totals["model_calls"] += model_calls
            totals["baseline_tokens"] += baseline_tokens(text)
            totals["schemas"] = len({e["schema"] for e in per_instance if e["ok"]})
    json.dump({"engine": "llguidance", "totals": totals, "failed": failed,
               "instances": per_instance}, open(out_path, "w"), indent=2)
    return totals


# ---------------------------------------------------------------------------
# Analysis
# ---------------------------------------------------------------------------

def analyze(rs, llg):
    rs_by = {(e["schema"], e["instance"]): e for e in rs["instances"] if e.get("ok")}
    llg_by = {(e["schema"], e["instance"]): e for e in llg["instances"] if e.get("ok")}
    common = sorted(set(rs_by) & set(llg_by))
    out = {"common_instances": len(common), "common_schemas": len({k[0] for k in common}),
           "rs_ok": len(rs_by), "llg_ok": len(llg_by)}
    agg = {}
    for name in ("rs", "llg"):
        agg[name] = {f: 0 for f in ("tokens", "forced_tokens", "forced_bytes", "bytes",
                                    "model_calls", "baseline_tokens")}
    rs_extra = {f: 0 for f in ("forced_calls", "advance_calls", "forced_call_ns",
                               "plain_calls", "plain_call_ns")}
    for key in common:
        r, l = rs_by[key], llg_by[key]
        for dst, src in ((agg["rs"], r), (agg["llg"], l)):
            for f in ("tokens", "forced_tokens", "forced_bytes", "model_calls", "baseline_tokens"):
                dst[f] += src[f]
            dst["bytes"] += r["bytes"]
        for f in rs_extra:
            rs_extra[f] += r.get(f, 0)
    agg["rs"].update(rs_extra)
    for name, a in agg.items():
        a["forced_token_share"] = a["forced_tokens"] / a["tokens"] if a["tokens"] else 0.0
        a["forced_byte_share"] = a["forced_bytes"] / a["bytes"] if a["bytes"] else 0.0
        a["model_call_share"] = a["model_calls"] / a["tokens"] if a["tokens"] else 0.0
        a["model_calls_skipped"] = a["baseline_tokens"] - a["model_calls"]
        a["skipped_share"] = (a["model_calls_skipped"] / a["baseline_tokens"]
                              if a["baseline_tokens"] else 0.0)
    r = agg["rs"]
    if r["advance_calls"]:
        r["forced_call_ns_per_call"] = r["forced_call_ns"] / r["advance_calls"]
        r["forced_call_ns_per_emitted_token"] = r["forced_call_ns"] / max(r["tokens"], 1)
        r["forced_call_ns_per_forced_token"] = r["forced_call_ns"] / max(r["forced_tokens"], 1)
        r["plain_call_ns_per_call"] = r["plain_call_ns"] / max(r["plain_calls"], 1)
    out["summary"] = agg
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--maskbench-data", required=True)
    ap.add_argument("--tokenizer", required=True)
    ap.add_argument("--compiler", required=True, help="the compile_parg example binary")
    ap.add_argument("--probe", required=True, help="the forced_tokens_probe example binary")
    ap.add_argument("--work-dir", required=True)
    ap.add_argument("--samples", type=int, default=120)
    ap.add_argument("--compact", action="store_true")
    ap.add_argument("--skip-llguidance", action="store_true")
    ap.add_argument("--skip-probe", action="store_true")
    args = ap.parse_args()

    work = args.work_dir
    os.makedirs(work, exist_ok=True)
    artifacts = os.path.join(work, "artifacts")
    os.makedirs(artifacts, exist_ok=True)
    jobs, instances, selection = select_tasks(args.maskbench_data, args.samples, args.compact)
    print("selection:", json.dumps(selection, indent=2))
    json.dump(jobs, open(os.path.join(work, "jobs.json"), "w"))
    json.dump(instances, open(os.path.join(work, "instances.json"), "w"))
    vocab_path = os.path.join(work, "vocab.json")
    vocab_info = build_vocab(args.tokenizer, vocab_path)
    print("vocab:", json.dumps(vocab_info))

    subprocess.run(
        [args.compiler, os.path.join(work, "jobs.json"), artifacts],
        check=True,
    )
    compiled = sorted(f[:-5] for f in os.listdir(artifacts) if f.endswith(".json"))
    missing = [j["name"] for j in jobs if j["name"] not in set(compiled)]
    if missing:
        print(f"compile failed for {len(missing)} schemas: {missing[:8]}", file=sys.stderr)
    report = {"selection": selection, "vocab": vocab_info,
              "compiled_schemas": len(compiled)}

    if not args.skip_probe:
        rs_path = os.path.join(work, "rs.json")
        subprocess.run(
            [args.probe, artifacts, os.path.join(work, "instances.json"), vocab_path, rs_path],
            check=True,
        )
        rs = json.load(open(rs_path))
        report["rs_totals"] = rs["totals"]
    else:
        rs = None
    if not args.skip_llguidance:
        llg_path = os.path.join(work, "llg.json")
        report["llg_totals"] = run_llguidance(
            args.maskbench_data, jobs, instances, vocab_path, args.tokenizer, llg_path
        )
        llg = json.load(open(llg_path))
        if rs is not None:
            report["analysis"] = analyze(rs, llg)
    json.dump(report, open(os.path.join(work, "report.json"), "w"), indent=2)
    print(json.dumps(report.get("analysis", report), indent=2))


if __name__ == "__main__":
    main()
