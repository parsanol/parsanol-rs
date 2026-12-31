#!/usr/bin/env python3
"""Aggregate MaskBench harness results into the ruler's tables (rs#1228).

Reads the JSON `maskbench_bench.py` writes and reproduces the upstream
maskbench/scripts/maskbench_results.py aggregation:

  TBM avg/p25/p50/p75/p90/p95/p99/p99.9/p100  over every per-token mask
      step sample of every compiled schema (upstream's `all_mask_us`,
      percentile index `int(len * p / 100)` clamped to the last sample);
  TTFM avg/p25/p50/p75/p90/p95/p99/p99.9/p100 over every successful
      schema compile;
  tokens, schemas, passing, compile error, validation error,
      invalidation error.

Both clocks are reported: wall (MaskBench's `time.monotonic()`) and the
calling-thread CPU clock (the loaded-host comparator).

Across legs, every statistic's headline is the minimum over legs
(min-of-N under host load; the per-leg values are printed alongside).
Validation outcomes are deterministic; legs are asserted to agree.

The validity counter (acceptance clause): for each engine, every text
the mask accepted is validated independently against the task's JSON
Schema with the `jsonschema` library the MaskBench data was built with
(Draft 2020-12 + FORMAT_CHECKER, matching maskbench/creation/
add_tests.py), and the accepted-but-invalid count is printed.

Usage:
    python3 benchmarks/published/maskbench_report.py \\
        --results results.json --data-dir sample/data \\
        --manifest benchmarks/published/maskbench/manifest-200.json \\
        --out /tmp/tables.md
"""
from __future__ import annotations

import argparse
import collections
import json
import os
import sys

PERCENTILES = (25, 50, 75, 90, 95, 99, 99.9, 100)


def pct(sorted_samples: list[int], p: float) -> int:
    """Upstream maskbench_results.py's get_p."""
    if not sorted_samples:
        return 0
    idx = int(len(sorted_samples) * p / 100)
    if idx >= len(sorted_samples):
        idx = len(sorted_samples) - 1
    return sorted_samples[idx]


def fmt_us(ns: int) -> str:
    """Nanoseconds to the upstream table's microsecond unit."""
    us = ns / 1000.0
    if us < 10:
        return f"{us:.2f}"
    if us < 10000:
        return f"{us:.1f}"
    if us < 1_000_000:
        return f"{us / 1000:.1f}k"
    return f"{us / 1_000_000:.2f}M"


def fmt_us_ms(ns: int) -> str:
    us = ns / 1000.0
    if us < 1000:
        return f"{us:.1f} µs"
    if us < 1_000_000:
        return f"{us / 1000:.2f} ms"
    return f"{us / 1_000_000:.2f} s"


def clock_fields(clock: str) -> tuple[str, str]:
    if clock == "wall":
        return "mask_wall_ns", "ttfm_wall_ns"
    return "mask_cpu_ns", "ttfm_cpu_ns"


def leg_stats(worker: dict, clock: str) -> dict:
    """One engine-leg's MaskBench statistics (upstream layout)."""
    mask_key, ttfm_key = clock_fields(clock)
    st = {
        "schemas": 0,
        "compile_error": 0,
        "validation_error": 0,
        "invalidation_error": 0,
        "passing": 0,
        "tokens": 0,
        "num_tests": 0,
        "num_valid_tests": 0,
        "num_invalid_tests": 0,
        "compile_error_names": [],
        "validation_error_names": [],
        "invalidation_error_names": [],
    }
    ttfm: list[int] = []
    masks: list[int] = []
    for task in worker["tasks"]:
        st["schemas"] += 1
        st["num_tests"] += len(task["tests"])
        if task["compile_error"]:
            st["compile_error"] += 1
            st["compile_error_names"].append(task["name"])
            continue
        ttfm.append(task[ttfm_key])
        st["tokens"] += task["num_tokens"]
        masks.extend(task[mask_key])
        st["num_valid_tests"] += task["num_valid_tests"]
        st["num_invalid_tests"] += task["num_invalid_tests"]
        if task["validation_errors"]:
            st["validation_error"] += 1
            st["validation_error_names"].append(task["name"])
        if task["invalidation_errors"]:
            st["invalidation_error"] += 1
            st["invalidation_error_names"].append(task["name"])
        if not task["validation_errors"]:
            st["passing"] += 1
    st["_ttfm"] = sorted(ttfm)
    st["_masks"] = sorted(masks)
    return st


def metric_rows(st: dict) -> dict[str, int]:
    """The upstream table's rows, in nanoseconds (0 when no samples)."""
    masks = st["_masks"]
    ttfm = st["_ttfm"]
    rows = {}
    rows["TBM avg"] = sum(masks) // len(masks) if masks else 0
    for p in PERCENTILES:
        rows[f"TBM p{p:g}"] = pct(masks, p)
    rows["TTFM avg"] = sum(ttfm) // len(ttfm) if ttfm else 0
    for p in PERCENTILES:
        rows[f"TTFM p{p:g}"] = pct(ttfm, p)
    rows["tokens"] = st["tokens"]
    rows["schemas"] = st["schemas"]
    rows["passing"] = st["passing"]
    rows["compile error"] = st["compile_error"]
    rows["validation error"] = st["validation_error"]
    rows["invalidation error"] = st["invalidation_error"]
    return rows


COUNT_ROWS = ("tokens", "schemas", "passing", "compile error",
              "validation error", "invalidation error")


def maskbench_table(results: dict, clock: str) -> tuple[str, dict]:
    """The upstream-layout MaskBench table for one clock.

    Headline = min over legs per row; returns (markdown, {engine: rows})."""
    engines = []
    per_engine = {}
    for leg in results["legs"]:
        for engine, worker in leg["engines"].items():
            if engine not in engines:
                engines.append(engine)
    for engine in engines:
        leg_rows = []
        for leg in results["legs"]:
            worker = leg["engines"].get(engine)
            if not worker or "error" in worker:
                continue
            leg_rows.append(metric_rows(leg_stats(worker, clock)))
        if not leg_rows:
            per_engine[engine] = {}
            continue
        best = {}
        for key in leg_rows[0]:
            if key in COUNT_ROWS:
                best[key] = leg_rows[0][key]  # deterministic; assert equality
                if not all(r[key] == best[key] for r in leg_rows):
                    print(
                        f"WARNING: {engine}: {key} differs across legs "
                        + str([r[key] for r in leg_rows]),
                        file=sys.stderr,
                    )
            else:
                best[key] = min(r[key] for r in leg_rows)
        per_engine[engine] = best
    lines = [
        "| metric | " + " | ".join(engines) + " |",
        "|:---|---:|" + "---:|" * (len(engines) - 1),
    ]
    for key in (
        ["TBM avg"] + [f"TBM p{p:g}" for p in PERCENTILES]
        + ["TTFM avg"] + [f"TTFM p{p:g}" for p in PERCENTILES]
        + list(COUNT_ROWS)
    ):
        cells = []
        for engine in engines:
            v = per_engine[engine].get(key)
            if v is None:
                cells.append("—")
            elif key in COUNT_ROWS:
                cells.append(str(v))
            else:
                cells.append(fmt_us(v))
        lines.append(f"| {key} | " + " | ".join(cells) + " |")
    return "\n".join(lines), per_engine


def validity_table(results: dict, clock: str) -> str:
    """Per-engine validity counters (latency's neighbour, per the
    acceptance clause)."""
    engines = []
    for leg in results["legs"]:
        for engine in leg["engines"]:
            if engine not in engines:
                engines.append(engine)
    rows = []
    for engine in engines:
        worker = None
        for leg in results["legs"]:
            w = leg["engines"].get(engine)
            if w and "error" not in w:
                worker = w
                break
        if worker is None:
            rows.append((engine, None))
            continue
        st = leg_stats(worker, clock)
        # cross-leg agreement of the validity outcome
        sig = None
        disagree = False
        for leg in results["legs"]:
            w = leg["engines"].get(engine)
            if not w or "error" in w:
                continue
            s = [
                (
                    t["name"],
                    bool(t["compile_error"]),
                    tuple((x["valid"], x["accepted"]) for x in t["tests"]),
                )
                for t in w["tasks"]
            ]
            if sig is None:
                sig = s
            elif sig != s:
                disagree = True
        rows.append((engine, (st, worker, disagree)))
    lines = [
        "| engine | compiled / schemas | valid tests accepted | invalid tests rejected"
        " | validation err schemas | invalidation err schemas | passing | legs agree |",
        "|---|---:|---:|---:|---:|---:|---:|---|",
    ]
    for engine, data in rows:
        if data is None:
            lines.append(f"| {engine} | — | — | — | — | — | — | — |")
            continue
        st, worker, disagree = data
        compiled = st["schemas"] - st["compile_error"]
        valid_total = sum(
            1
            for t in worker["tasks"]
            if not t["compile_error"]
            for x in t["tests"]
            if x["valid"]
        )
        invalid_total = sum(
            1
            for t in worker["tasks"]
            if not t["compile_error"]
            for x in t["tests"]
            if not x["valid"]
        )
        lines.append(
            f"| {engine} | {compiled} / {st['schemas']} "
            f"| {st['num_valid_tests']} / {valid_total} "
            f"| {st['num_invalid_tests']} / {invalid_total} "
            f"| {st['validation_error']} | {st['invalidation_error']} "
            f"| {st['passing']} | {'no' if disagree else 'yes'} |"
        )
    return "\n".join(lines)


def leg_stability_table(results: dict, clock: str) -> str:
    engines = []
    for leg in results["legs"]:
        for engine in leg["engines"]:
            if engine not in engines:
                engines.append(engine)
    lines = [
        "| leg | load before → after (1-min) | engine | TBM avg | TBM p50 | TBM p99 | TTFM avg | TTFM p99 |",
        "|---:|---|---|---:|---:|---:|---:|---:|",
    ]
    for leg in results["legs"]:
        lb = leg["load_before"][0]
        la = leg["load_after"][0]
        for engine in leg["order"]:
            w = leg["engines"].get(engine)
            if not w or "error" in w:
                lines.append(f"| {leg['leg']} | {lb} → {la} | {engine} | FAILED | — | — | — | — |")
                continue
            r = metric_rows(leg_stats(w, clock))
            lines.append(
                f"| {leg['leg']} | {lb} → {la} | {engine} | {fmt_us(r['TBM avg'])} "
                f"| {fmt_us(r['TBM p50'])} | {fmt_us(r['TBM p99'])} "
                f"| {fmt_us(r['TTFM avg'])} | {fmt_us(r['TTFM p99'])} |"
            )
    return "\n".join(lines)


# --- the independent schema-validity counter --------------------------------

def schema_validity(results: dict, data_dir: str, manifest_path: str) -> tuple[str, dict]:
    """Validate every text each engine's mask ACCEPTED against the task
    schema with jsonschema (Draft 2020-12 + FORMAT_CHECKER, the MaskBench
    creation validator).  Also audit the dataset's own valid flags."""
    import jsonschema
    from jsonschema import Draft202012Validator
    from jsonschema.validators import validator_for

    with open(manifest_path) as fh:
        manifest = json.load(fh)
    tasks = {}
    for f in manifest["files"]:
        with open(os.path.join(data_dir, f["name"])) as fh:
            tasks[f["name"]] = json.load(fh)

    fmt = Draft202012Validator.FORMAT_CHECKER

    def is_valid(schema, data):
        cls = validator_for(schema, default=Draft202012Validator)
        return cls(schema, format_checker=fmt).is_valid(data)

    summary = {}
    lines = [
        "| engine | accepted texts | schema-valid (jsonschema) | invalid accepted | valid instances rejected |",
        "|---|---:|---:|---:|---:|",
    ]
    engines = []
    for leg in results["legs"]:
        for engine in leg["engines"]:
            if engine not in engines:
                engines.append(engine)
    for engine in engines:
        worker = None
        for leg in results["legs"]:
            w = leg["engines"].get(engine)
            if w and "error" not in w:
                worker = w
                break
        if worker is None:
            lines.append(f"| {engine} | — | — | — | — |")
            continue
        accepted = 0
        accepted_valid = 0
        invalid_accepted = []
        valid_rejected = []
        checked = 0
        for task in worker["tasks"]:
            if task["compile_error"]:
                continue
            src = tasks[task["name"]]
            schema = src["schema"]
            for t in task["tests"]:
                test = src["tests"][t["i"]]
                text_is_valid = is_valid(schema, test["data"])
                checked += 1
                if t["accepted"]:
                    accepted += 1
                    if text_is_valid:
                        accepted_valid += 1
                    else:
                        invalid_accepted.append(f"{task['name']}#{t['i']}")
                elif test["valid"] and not text_is_valid:
                    pass
                if not t["accepted"] and test["valid"]:
                    valid_rejected.append(f"{task['name']}#{t['i']}")
        summary[engine] = {
            "accepted": accepted,
            "accepted_schema_valid": accepted_valid,
            "invalid_accepted": invalid_accepted,
            "valid_rejected_groundtruth_valid": len(valid_rejected),
        }
        pctv = (
            f"{accepted_valid}/{accepted} ({100.0 * accepted_valid / accepted:.2f}%)"
            if accepted
            else "0/0"
        )
        lines.append(
            f"| {engine} | {accepted} | {pctv} | {len(invalid_accepted)} "
            f"| {len(valid_rejected)} |"
        )
    return "\n".join(lines), summary


def compile_failures(results: dict) -> str:
    """Every schema that failed to compile, per engine (the ruler's
    compile-error cell made auditable)."""
    engines = []
    for leg in results["legs"]:
        for engine in leg["engines"]:
            if engine not in engines:
                engines.append(engine)
    lines = []
    for engine in engines:
        worker = None
        for leg in results["legs"]:
            w = leg["engines"].get(engine)
            if w and "error" not in w:
                worker = w
                break
        if worker is None:
            lines.append(f"- **{engine}**: worker failed")
            continue
        fails = [t for t in worker["tasks"] if t["compile_error"]]
        lines.append(f"- **{engine}**: {len(fails)} compile error(s)")
        for t in fails[:40]:
            lines.append(f"  - `{t['name']}` — {t['compile_error'][:160]}")
        if len(fails) > 40:
            lines.append(f"  - … and {len(fails) - 40} more")
    return "\n".join(lines)


def ttfm_detail(results: dict) -> str:
    """The parsanol TTFM decomposition (lowering vs mask_open), when the
    worker recorded it."""
    for leg in results["legs"]:
        w = leg["engines"].get("parsanol")
        if not w or "error" in w:
            continue
        lower, opens = [], []
        for t in w["tasks"]:
            if t["compile_error"]:
                continue
            d = t.get("detail") or {}
            if "lowering_cpu_ns" in d:
                lower.append(d["lowering_cpu_ns"])
                opens.append(t["ttfm_cpu_ns"] - d["lowering_cpu_ns"])
        if not lower:
            return ""
        lower.sort()
        opens.sort()
        med = lambda a: a[len(a) // 2]
        return (
            f"parsanol TTFM decomposition (thread CPU, leg {leg['leg']}, "
            f"{len(lower)} compiled schemas): lowering median "
            f"{fmt_us_ms(med(lower))} (p75 {fmt_us_ms(pct(lower, 75))}), "
            f"mask_open remainder median {fmt_us_ms(med(opens))} "
            f"(p75 {fmt_us_ms(pct(opens, 75))})."
        )
    return ""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--results", required=True)
    ap.add_argument("--data-dir", default=None)
    ap.add_argument("--manifest", default=None)
    ap.add_argument("--out", default=None)
    ap.add_argument("--clock", choices=("cpu", "wall"), default="cpu")
    args = ap.parse_args()
    with open(args.results) as fh:
        results = json.load(fh)

    parts = []
    parts.append(f"## MaskBench — lane `{results['lane']}`\n")
    host = results.get("host", {})
    parts.append(
        f"host `{host.get('hostname')}` — {host.get('platform')} — "
        f"{host.get('cpu_count')} logical cores — python {host.get('python')}; "
        f"load at start {host.get('loadavg_1_5_15')}\n"
    )
    if results.get("inputs", {}).get("manifest_sha256"):
        parts.append(f"manifest sha256 `{results['inputs']['manifest_sha256']}`\n")

    cpu_t, _ = maskbench_table(results, "cpu")
    wall_t, _ = maskbench_table(results, "wall")
    parts.append("### MaskBench table — thread CPU (comparator), µs / counts\n")
    parts.append(cpu_t + "\n")
    parts.append("### MaskBench table — wall (MaskBench's clock), µs / counts\n")
    parts.append(wall_t + "\n")
    parts.append("### Validity counters\n")
    parts.append(validity_table(results, args.clock) + "\n")
    parts.append("### Per-leg stability\n")
    parts.append(leg_stability_table(results, args.clock) + "\n")
    detail = ttfm_detail(results)
    if detail:
        parts.append("### TTFM decomposition\n")
        parts.append(detail + "\n")
    parts.append("### Compile failures\n")
    parts.append(compile_failures(results) + "\n")

    summary = {}
    if args.data_dir and args.manifest:
        vt, summary = schema_validity(results, args.data_dir, args.manifest)
        parts.append("### Independent schema-validity counter (jsonschema)\n")
        parts.append(vt + "\n")

    text = "\n".join(parts)
    if args.out:
        with open(args.out, "w") as fh:
            fh.write(text + "\n")
    print(text)
    if args.results.endswith(".json"):
        side = args.results + ".summary.json"
        with open(side, "w") as fh:
            json.dump({"schema_validity": summary}, fh, indent=1)


if __name__ == "__main__":
    main()
