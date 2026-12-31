#!/usr/bin/env python3
"""The same-host head-to-head (rs#1101, SOTA-2028/6).

Every competitor row in `docs/BENCHMARKS.md` was measured on a different
host — often a different session — than parsanol's current row, so a
loaded-host win can read as a clean-host tie. This driver closes that
gap: ONE command runs every lane of the matrix with every competitor AND
both parsanol engines in the same session on the receipt host, the
engines' legs alternating wherever the lane allows, and writes the dated
receipt — the host header (CPU, OS, load average before/after every
lane, every engine and interpreter version, the engine commit, the
input hashes) plus one
table per axis with both sides from THIS run and an explicit verdict.

Nothing is carried over: a cell is a number from this session or it is
`FAILED` / `not measured`. No competitor code is touched — every lane
invokes the engine's own runner as the existing harness does, and the
exact command lines are written into the receipt.

Lanes (each lane's legs are run back to back, the engine order rotated
per leg so a host-load drift lands on every engine):

  parse        `bench.py corpora/json json-artifact.json main <rounds>` —
               parsanol VM + interpreter (rust), Lark LALR, tree-sitter
               (rust binding), ANTLR 4.13 (python3 target); one pass per
               leg, min-of-<rounds> per document inside a pass.
  keystroke    `run_parsanol incremental` / `run_ts incremental` over the
               doc0 (13 KB) and doc3 (152 KB) 200-edit traces; the whole
               trace per leg, tree identity asserted per step.
  constrained  `constrained_decode_bench.py --vocab-size {32768,131072}
               --steps 28` — parsanol (published py binding), xgrammar
               `GrammarMatcher`, llguidance `LLMatcher`; one pass per leg.
  load         `competitor_matrix.py load-packed <legs>` — parsanol
               packed + json, ANTLR, Lark, tree-sitter `require`; one
               process per engine per leg, process CPU the comparator.

Usage (from the repository root; see the receipt for the full recipe):

  python3 benchmarks/published/same_host_headtohead.py \\
      --python /path/to/headtohead-venv/bin/python \\
      --node-path /path/to/node_modules \\
      --out benchmarks/published/results/<date>-same-host-headtohead.md \\
      --json-out <scratch>/same-host-headtohead.json

`--lanes parse,keystroke` restricts the run; `--legs` sets the leg count
per lane. The exit code is non-zero only when a lane's runner fails.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
RUNNERS = HERE / "runners"
CORPUS = HERE / "corpora" / "json"
TRACES = HERE / "corpora" / "traces"
ARTIFACT = HERE / "json-artifact.json"

PARSE_ENGINES = {
    # bench.py's row label -> the receipt's row key
    "parsanol VM (rust)": "parsanol-vm",
    "parsanol interpreter (rust)": "parsanol-interpreter",
    "tree-sitter (rust)": "tree-sitter",
    "Lark LALR (python)": "lark",
    "ANTLR 4.13 (python3 target)": "antlr",
}
PARSE_LABELS = {
    "parsanol-vm": "parsanol VM (rust)",
    "parsanol-interpreter": "parsanol interpreter (rust, compiled front door)",
    "tree-sitter": "tree-sitter (rust binding, C automaton)",
    "lark": "Lark LALR (python)",
    "antlr": "ANTLR 4.13 (python3 target)",
}
LOAD_LABELS = {
    "parsanol-packed": "parsanol packed (`.pargc`)",
    "parsanol-json": "parsanol JSON artifact",
    "antlr": "ANTLR 4.13 (runtime + lexer + parser)",
    "lark": "Lark (grammar build)",
    "tree-sitter": "tree-sitter (`require`, no artifact, no checksum)",
}
CONSTRAINED_LABELS = {
    "parsanol": "parsanol (published py binding)",
    "xgrammar": "xgrammar `GrammarMatcher`",
    "llguidance": "llguidance `LLMatcher`",
}
KEYSTROKE_DOCS = ("doc0", "doc3")
VOCABS = (32768, 131072)

# The verdict band: inside ±10% the two engines are at parity — the
# loaded-host noise floor the keystroke receipts observed on identical
# arms is wider than that, so a tighter band would publish noise.
PARITY_BAND = 0.10


# --- running things ----------------------------------------------------------


class Lane:
    """One lane's raw samples plus the host load seen while it ran."""

    def __init__(self, name: str, command: str):
        self.name = name
        self.command = command
        self.load_before = os.getloadavg()
        self.load_samples: list[tuple[float, float, float]] = []
        self.load_after: tuple[float, float, float] | None = None
        self.legs: list[dict] = []
        self.failed: list[str] = []


def sh(cmd: list[str], cwd: Path | None = None, env: dict | None = None,
       timeout: int = 7200) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd, capture_output=True, text=True, cwd=str(cwd or ROOT), env=env,
        timeout=timeout,
    )


def loadavg_text(sample) -> str:
    return f"{sample[0]:.2f} / {sample[1]:.2f} / {sample[2]:.2f}"


# --- the host header --------------------------------------------------------


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def command_output(cmd: list[str], env: dict | None = None) -> str | None:
    try:
        out = sh(cmd, env=env, timeout=120)
    except (subprocess.TimeoutExpired, OSError):
        return None
    if out.returncode != 0:
        return None
    return out.stdout.strip()


def pip_version(python: str, distribution: str) -> str | None:
    """The distribution's version as the target interpreter imports it
    (importlib.metadata resolves the venv's own copy before any
    system-site-packages copy, which is what the lanes use)."""
    out = command_output([
        python, "-c",
        "import importlib.metadata as m, sys; print(m.version(sys.argv[1]))",
        distribution,
    ])
    if not out:
        return None
    return out.splitlines()[-1].strip()


def crate_version(lockfile: Path, crate: str) -> str | None:
    """The resolved version of `crate` in a runner's Cargo.lock — the
    tree-sitter rust binding's exact version is only pinned there."""
    if not lockfile.is_file():
        return None
    text = lockfile.read_text()
    match = re.search(rf'\[\[package\]\]\nname = "{re.escape(crate)}"\nversion = "([^"]+)"', text)
    return match.group(1) if match else None


def node_package_version(node_path: str | None, package: str) -> str | None:
    env = dict(os.environ)
    if node_path:
        env["NODE_PATH"] = node_path
    out = command_output(
        ["node", "-e", f"console.log(require('{package}/package.json').version)"],
        env=env,
    )
    return out.splitlines()[-1] if out else None


def host_header(args, python: str) -> dict:
    cpu = command_output(["sysctl", "-n", "machdep.cpu.brand_string"])
    ncpu = command_output(["sysctl", "-n", "hw.ncpu"])
    memsize = command_output(["sysctl", "-n", "hw.memsize"])
    sw_vers = command_output(["sw_vers"])
    rustc = command_output(["rustc", "--version"])
    cargo = command_output(["cargo", "--version"])
    node = command_output(["node", "--version"])
    engine_commit = command_output(["git", "rev-parse", "HEAD"])
    engine_subject = command_output(["git", "log", "-1", "--format=%s"])
    python_version = command_output([python, "-c", "import platform,sys;print(sys.version.split()[0], platform.machine())"])
    distributions = {}
    for dist in ("parsanol", "xgrammar", "llguidance", "lark", "antlr4-python3-runtime", "torch"):
        distributions[dist] = pip_version(python, dist)
    crates = {
        "tree-sitter": crate_version(RUNNERS / "ts-rust" / "Cargo.lock", "tree-sitter"),
        "tree-sitter-json": crate_version(RUNNERS / "ts-rust" / "Cargo.lock", "tree-sitter-json"),
    }
    npm = {
        "tree-sitter": node_package_version(args.node_path, "tree-sitter"),
        "tree-sitter-json": node_package_version(args.node_path, "tree-sitter-json"),
    }
    inputs = {
        "json-artifact.json": (ARTIFACT.stat().st_size, sha256_file(ARTIFACT)),
    }
    for path in sorted(CORPUS.glob("*.json")):
        inputs[f"corpora/json/{path.name}"] = (path.stat().st_size, sha256_file(path))
    for name in KEYSTROKE_DOCS:
        path = TRACES / f"{name}-trace.json"
        inputs[f"corpora/traces/{path.name}"] = (path.stat().st_size, sha256_file(path))
    return {
        "date": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "load_at_start": os.getloadavg(),
        "hostname": platform.node(),
        "os": f"{sw_vers.splitlines()[0].split(':')[-1].strip()} {sw_vers.splitlines()[1].split(':')[-1].strip()}"
        if sw_vers else platform.platform(),
        "kernel": platform.release(),
        "cpu": cpu or platform.processor(),
        "ncpu": ncpu,
        "mem_gb": round(int(memsize) / 2**30, 1) if memsize else None,
        "rustc": rustc,
        "cargo": cargo,
        "node": node,
        "engine_commit": engine_commit,
        "engine_commit_subject": engine_subject,
        "python": python_version,
        "python_executable": python,
        "distributions": distributions,
        "crates": crates,
        "npm": npm,
        "inputs": inputs,
    }


# --- lane 1: raw parse --------------------------------------------------------


def parse_lane(args, python: str) -> Lane:
    rounds = str(args.parse_rounds)
    cmd = [python, str(HERE / "bench.py"), str(CORPUS), str(ARTIFACT), "main", rounds]
    lane = Lane("parse", " ".join(["python3", "benchmarks/published/bench.py", "corpora/json",
                                   "json-artifact.json", "main", rounds]))
    for leg in range(args.legs):
        print(f"[parse] leg {leg + 1}/{args.legs}", file=sys.stderr, flush=True)
        lane.load_samples.append(os.getloadavg())
        proc = sh(cmd, env=bench_env(args))
        if proc.returncode != 0:
            lane.failed.append(f"leg {leg + 1}: bench.py exit {proc.returncode}: {proc.stderr[-600:]}")
            continue
        samples = {}
        for line in proc.stdout.splitlines():
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if len(cells) != 4 or cells[0] not in PARSE_ENGINES:
                continue
            try:
                bytes_, ns = int(cells[1].replace(",", "")), int(cells[2].replace(",", ""))
            except ValueError:
                continue
            samples[PARSE_ENGINES[cells[0]]] = {"bytes": bytes_, "ns": ns,
                                                "us_per_byte": ns / bytes_ / 1000.0}
        if set(samples) != set(PARSE_ENGINES.values()):
            lane.failed.append(f"leg {leg + 1}: missing rows {sorted(set(PARSE_ENGINES.values()) - set(samples))}")
        lane.legs.append(samples)
    lane.load_after = os.getloadavg()
    return lane


def bench_env(args) -> dict:
    """bench.py resolves its ANTLR interpreter at the documented
    `runners/antlr/.venv/bin/python`; the driver points that path at the
    head-to-head venv when the flag is given."""
    env = dict(os.environ)
    if args.node_path:
        env["NODE_PATH"] = args.node_path
    return env


# --- lane 2: keystroke incremental -------------------------------------------


def keystroke_summary(stdout: str) -> dict | None:
    # The runners' SUMMARY line is `SUMMARY <key> <value> <key> <value> …`
    # (`SUMMARY steps 200 incr_p50 12300 …`), so the pairs start at
    # index 1, not 2.
    for line in stdout.splitlines():
        if line.startswith("SUMMARY "):
            parts = line.split()
            summary = {}
            for i in range(1, len(parts) - 1, 2):
                key, value = parts[i], parts[i + 1]
                try:
                    summary[key] = int(value)
                except ValueError:
                    summary[key] = value
            if "steps" not in summary:
                return None
            return summary
    return None


def keystroke_lane(args) -> Lane:
    parsanol_bin = RUNNERS / "parsanol" / "target" / "release" / "run_parsanol"
    ts_bin = RUNNERS / "ts-rust" / "target" / "release" / "run_ts"
    lane = Lane(
        "keystroke",
        "benchmarks/published/runners/parsanol/target/release/run_parsanol incremental "
        "json-artifact.json corpora/traces/<doc>-trace.json corpora/json/<doc>.json ; "
        "benchmarks/published/runners/ts-rust/target/release/run_ts incremental "
        "corpora/traces/<doc>-trace.json corpora/json/<doc>.json",
    )
    for doc in KEYSTROKE_DOCS:
        trace = TRACES / f"{doc}-trace.json"
        source = CORPUS / f"{doc}.json"
        for leg in range(args.legs):
            engines = ("parsanol", "tree-sitter") if leg % 2 == 0 else ("tree-sitter", "parsanol")
            print(f"[keystroke] {doc} leg {leg + 1}/{args.legs} ({', '.join(engines)})",
                  file=sys.stderr, flush=True)
            lane.load_samples.append(os.getloadavg())
            samples = {"doc": doc, "leg": leg + 1}
            for engine in engines:
                if engine == "parsanol":
                    cmd = [str(parsanol_bin), "incremental", str(ARTIFACT), str(trace), str(source)]
                else:
                    cmd = [str(ts_bin), "incremental", str(trace), str(source)]
                proc = sh(cmd)
                if proc.returncode != 0:
                    lane.failed.append(f"{doc} leg {leg + 1} {engine}: exit {proc.returncode}: {proc.stderr[-400:]}")
                    continue
                summary = keystroke_summary(proc.stdout)
                if summary is None:
                    lane.failed.append(f"{doc} leg {leg + 1} {engine}: no SUMMARY line")
                    continue
                samples[engine] = summary
            lane.legs.append(samples)
    lane.load_after = os.getloadavg()
    return lane


# --- lane 3: constrained decoding -------------------------------------------


def constrained_lane(args, python: str) -> Lane:
    lane = Lane(
        "constrained",
        "python3 benchmarks/published/constrained_decode_bench.py "
        "--vocab-size <32768|131072> --steps 28 --json-out <scratch>/constrained-<vocab>-<leg>.json",
    )
    with tempfile.TemporaryDirectory(prefix="same-host-constrained-") as tmp:
        for vocab in VOCABS:
            for leg in range(args.legs):
                print(f"[constrained] vocab {vocab} leg {leg + 1}/{args.legs}",
                      file=sys.stderr, flush=True)
                lane.load_samples.append(os.getloadavg())
                out = Path(tmp) / f"constrained-{vocab}-{leg}.json"
                cmd = [python, str(HERE / "constrained_decode_bench.py"),
                       "--vocab-size", str(vocab), "--steps", "28",
                       "--artifact", str(ARTIFACT), "--json-out", str(out)]
                proc = sh(cmd, env=bench_env(args))
                if proc.returncode != 0 or not out.is_file():
                    lane.failed.append(f"vocab {vocab} leg {leg + 1}: exit {proc.returncode}: {proc.stderr[-600:]}")
                    continue
                results = json.loads(out.read_text())["results"]
                samples = {"vocab": vocab, "leg": leg + 1}
                for row in results:
                    if "error" in row:
                        lane.failed.append(f"vocab {vocab} leg {leg + 1} {row['engine']}: {row['error'][-200:]}")
                        continue
                    samples[row["engine"]] = {
                        "compile_us": row["compile_us"],
                        "mask_us_per_token": row["mask_us_per_token"],
                        "peak_rss_kb": row["peak_rss_kb"],
                        "steps": row["steps"],
                    }
                lane.legs.append(samples)
    lane.load_after = os.getloadavg()
    return lane


# --- lane 4: artifact load ----------------------------------------------------


def load_lane(args, python: str) -> Lane:
    lane = Lane(
        "load",
        f"python3 benchmarks/published/competitor_matrix.py load-packed {min(args.legs, 3)}",
    )
    for invocation in range(2):
        print(f"[load] invocation {invocation + 1}/2", file=sys.stderr, flush=True)
        lane.load_samples.append(os.getloadavg())
        cmd = [python, str(HERE / "competitor_matrix.py"), "load-packed", str(min(args.legs, 3))]
        proc = sh(cmd, cwd=ROOT, env=bench_env(args))
        if proc.returncode != 0:
            lane.failed.append(f"invocation {invocation + 1}: exit {proc.returncode}: {proc.stderr[-600:]}")
            continue
        samples = {}
        for line in proc.stdout.splitlines():
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if len(cells) != 4 or cells[0] not in LOAD_LABELS:
                continue
            cpu_match = re.match(r"([\d.]+) ms \[([\d.]+)-([\d.]+)\]", cells[1])
            wall_match = re.match(r"([\d.]+) ms", cells[2])
            rss_match = re.match(r"([\d.]+)", cells[3])
            if not (cpu_match and wall_match and rss_match):
                samples[cells[0]] = {"failed": cells[1]}
                continue
            samples[cells[0]] = {
                "cpu_ms_min": float(cpu_match.group(1)),
                "cpu_ms_range": [float(cpu_match.group(2)), float(cpu_match.group(3))],
                "wall_ms_min": float(wall_match.group(1)),
                "peak_rss_mb": float(rss_match.group(1)),
            }
        lane.legs.append(samples)
    lane.load_after = os.getloadavg()
    return lane


# --- lane 5: recovery quality (corrupted-JSON corpus) -------------------------


def recovery_lane(args, python: str) -> Lane:
    """The recovery axis is deterministic (quality, not timing) — one
    pass over the committed 61-row corrupted-JSON corpus with the same
    runners and the same scorer: parsanol `recovery` mode, tree-sitter
    `recovery` mode, `score_recovery.py`, and the ANTLR leg
    (`competitor_matrix.py recovery-antlr`)."""
    lane = Lane(
        "recovery",
        "runners/parsanol/target/release/run_parsanol recovery corpora/json-corrupted ; "
        "runners/ts-rust/target/release/run_ts recovery corpora/json-corrupted ; "
        "python3 score_recovery.py corpora/json-corrupted/manifest.json <parsanol-rows> <ts-rows> ; "
        "python3 competitor_matrix.py recovery-antlr corpora/json-corrupted "
        "corpora/json-corrupted/manifest.json <parsanol-rows>",
    )
    corpus = HERE / "corpora" / "json-corrupted"
    manifest = corpus / "manifest.json"
    parsanol_bin = RUNNERS / "parsanol" / "target" / "release" / "run_parsanol"
    ts_bin = RUNNERS / "ts-rust" / "target" / "release" / "run_ts"
    print("[recovery] 61-row corrupted-JSON corpus", file=sys.stderr, flush=True)
    lane.load_samples.append(os.getloadavg())
    with tempfile.TemporaryDirectory(prefix="same-host-recovery-") as tmp:
        p_rows = Path(tmp) / "parsanol-recovery.txt"
        t_rows = Path(tmp) / "ts-recovery.txt"
        proc = sh([str(parsanol_bin), "recovery", str(corpus)], cwd=HERE)
        if proc.returncode != 0:
            lane.failed.append(f"parsanol recovery: exit {proc.returncode}: {proc.stderr[-400:]}")
        p_rows.write_text(proc.stdout)
        proc = sh([str(ts_bin), "recovery", str(corpus)], cwd=HERE)
        if proc.returncode != 0:
            lane.failed.append(f"tree-sitter recovery: exit {proc.returncode}: {proc.stderr[-400:]}")
        t_rows.write_text(proc.stdout)
        sample = {"parsanol_rows": len(p_rows.read_text().splitlines()),
                  "tree_sitter_rows": len(t_rows.read_text().splitlines())}
        proc = sh([python, str(HERE / "score_recovery.py"), str(manifest), str(p_rows), str(t_rows)], cwd=HERE)
        if proc.returncode != 0:
            lane.failed.append(f"score_recovery.py: exit {proc.returncode}: {proc.stderr[-400:]}")
        else:
            total = [l for l in proc.stdout.splitlines() if l.startswith("TOTAL:")]
            if total:
                line = total[0]
                m = re.search(r"parsanol suffix ([\d.]+)% \(diag±(\d+) over (\d+)[^,]*, recall ([\d.]+)%", line)
                t = re.search(r"tree-sitter suffix ([\d.]+)% \(diag±(\d+) over (\d+)[^,]*, recall ([\d.]+)%", line)
                if m:
                    sample["parsanol"] = {"suffix_pct": float(m.group(1)), "diag_bytes": float(m.group(2)),
                                          "diag_cases": int(m.group(3)), "recall_pct": float(m.group(4))}
                if t:
                    sample["tree-sitter"] = {"suffix_pct": float(t.group(1)), "diag_bytes": float(t.group(2)),
                                             "diag_cases": int(t.group(3)), "recall_pct": float(t.group(4))}
                if not (m and t):
                    lane.failed.append(f"score_recovery TOTAL line unparsed: {line[:160]}")
            else:
                lane.failed.append("score_recovery.py: no TOTAL line")
        proc = sh([python, str(HERE / "competitor_matrix.py"), "recovery-antlr",
                   str(corpus), str(manifest), str(p_rows)], cwd=HERE)
        if proc.returncode != 0:
            lane.failed.append(f"recovery-antlr: exit {proc.returncode}: {proc.stderr[-400:]}")
        else:
            out = proc.stdout
            cov = re.search(r"mean suffix coverage: ([\d.]+)%", out)
            diag = re.search(r"mean diagnostic distance: (\d+) bytes over (\d+)", out)
            paired = re.search(r"paired, parsanol reported too \((\d+) cases\): ANTLR (\d+) / parsanol (\d+) bytes", out)
            antlr = {}
            if cov:
                antlr["suffix_pct"] = float(cov.group(1))
            if diag:
                antlr["diag_bytes"] = float(diag.group(1))
                antlr["diag_cases"] = int(diag.group(2))
            if paired:
                antlr["paired_cases"] = int(paired.group(1))
                antlr["paired_antlr_bytes"] = float(paired.group(2))
                antlr["paired_parsanol_bytes"] = float(paired.group(3))
            sample["antlr"] = antlr
        lane.legs.append(sample)
    lane.load_after = os.getloadavg()
    return lane


# --- aggregation + verdicts ---------------------------------------------------


def verdict(ours: float, theirs: float, band: float = PARITY_BAND,
            lower_is_better: bool = True) -> tuple[str, str]:
    """An explicit win / parity / loss for one cell: `ours` and `theirs`
    are the same metric from this session (µs, ms, %, bytes)."""
    if lower_is_better:
        ratio = ours / theirs
        if ratio <= 1 - band:
            return "win", f"{theirs / ours:.2f}× faster ({ours:.3g} vs {theirs:.3g})"
        if ratio <= 1 + band:
            return "parity", f"{ratio:.2f}× of the competitor, inside the ±{int(band * 100)}% band ({ours:.3g} vs {theirs:.3g})"
        return "loss", f"{ratio:.2f}× slower ({ours:.3g} vs {theirs:.3g})"
    ratio = theirs / ours
    if ratio <= 1 - band:
        return "win", f"{ours / theirs:.2f}× higher ({ours:.3g} vs {theirs:.3g})"
    if ratio <= 1 + band:
        return "parity", f"{ours / theirs:.2f}× of the competitor, inside the ±{int(band * 100)}% band ({ours:.3g} vs {theirs:.3g})"
    return "loss", f"{theirs / ours:.2f}× lower ({ours:.3g} vs {theirs:.3g})"


def median(values: list[float]) -> float:
    return statistics.median(values)


def summarize_parse(lane: Lane) -> dict:
    rows = {}
    for key in PARSE_LABELS:
        per_leg = [leg[key]["us_per_byte"] for leg in lane.legs if key in leg]
        totals = [leg[key]["ns"] for leg in lane.legs if key in leg]
        if not per_leg:
            rows[key] = None
            continue
        rows[key] = {
            "legs_us_per_byte": per_leg,
            "min_us_per_byte": min(per_leg),
            "median_us_per_byte": median(per_leg),
            "min_total_ns": min(totals),
        }
    return rows


def summarize_keystroke(lane: Lane) -> dict:
    rows = {}
    for doc in KEYSTROKE_DOCS:
        rows[doc] = {}
        for engine in ("parsanol", "tree-sitter"):
            legs = [s[engine] for s in lane.legs if s["doc"] == doc and engine in s]
            if not legs:
                rows[doc][engine] = None
                continue
            rows[doc][engine] = {
                "legs": len(legs),
                "wall_p50_us": [s["incr_p50"] / 1000 for s in legs],
                "wall_p95_us": [s["incr_p95"] / 1000 for s in legs],
                "cpu_p50_us": [s["cpu_p50"] / 1000 for s in legs] if "cpu_p50" in legs[0] else None,
                "identity_failures": sum(s["identity_failures"] for s in legs),
                "steps": sum(s["steps"] for s in legs),
            }
    return rows


def summarize_constrained(lane: Lane) -> dict:
    rows = {}
    for vocab in VOCABS:
        rows[vocab] = {}
        for engine in CONSTRAINED_LABELS:
            legs = [s[engine] for s in lane.legs if s["vocab"] == vocab and engine in s]
            if not legs:
                rows[vocab][engine] = None
                continue
            rows[vocab][engine] = {
                "legs": len(legs),
                "mask_us_per_token": [s["mask_us_per_token"] for s in legs],
                "mask_us_per_token_median": median([s["mask_us_per_token"] for s in legs]),
                "compile_us": [s["compile_us"] for s in legs],
                "peak_rss_mb": [s["peak_rss_kb"] / 1024 for s in legs],
            }
    return rows


def summarize_load(lane: Lane) -> dict:
    rows = {}
    for key in LOAD_LABELS:
        samples = [leg[key] for leg in lane.legs if key in leg and "failed" not in leg[key]]
        if not samples:
            rows[key] = {"failed": True}
            continue
        rows[key] = {
            "invocations": len(samples),
            "cpu_ms_min": min(s["cpu_ms_min"] for s in samples),
            "cpu_ms_per_invocation": [s["cpu_ms_min"] for s in samples],
            "wall_ms_min": min(s["wall_ms_min"] for s in samples),
            "peak_rss_mb": median([s["peak_rss_mb"] for s in samples]),
        }
    return rows


def summarize_recovery(lane: "Lane") -> dict:
    if not lane.legs:
        return {"failed": True}
    return lane.legs[0]


# --- the receipt --------------------------------------------------------------


def fmt_list(values: list[float], digits: int = 3) -> str:
    return ", ".join(f"{v:.{digits}f}" for v in values)


def render(header: dict, lanes: dict[str, Lane], summaries: dict[str, dict], args) -> str:
    date = dt.date.today().isoformat()
    out: list[str] = []
    w = out.append
    w(f"# The same-host head-to-head ({date}, rs#1101 — parsanol engine {parsanol_engine_version()})")
    w("")
    w("Every competitor in `docs/BENCHMARKS.md` measured on the receipt host in")
    w("one session, next to both parsanol engines, with the engines' legs")
    w("alternating wherever the lane allows. Both columns of every table below")
    w("are THIS run; nothing is carried over from another host or session.")
    w("")
    w("## The host (this session)")
    w("")
    w("| field | value |")
    w("|---|---|")
    w(f"| session start (local) | {header['date']} |")
    w(f"| load average at session start (1/5/15 min) | {loadavg_text(header['load_at_start'])} |")
    w(f"| host | {header['hostname']} |")
    w(f"| OS | {header['os']} ({header['kernel']}) |")
    w(f"| CPU | {header['cpu']}, {header['ncpu']} logical cores, {header['mem_gb']} GB |")
    w(f"| rustc | {header['rustc']} |")
    w(f"| cargo | {header['cargo']} |")
    w(f"| python | {header['python']} (`{header['python_executable']}`) |")
    w(f"| node | {header['node']} |")
    loads = {name: lane for name, lane in lanes.items()}
    load_cells = []
    for name, lane in loads.items():
        if lane.load_samples:
            one_min = [s[0] for s in lane.load_samples] + ([lane.load_after[0]] if lane.load_after else [])
            load_cells.append(f"{name} {min(one_min):.0f}–{max(one_min):.0f}")
    w(f"| load average (1-min) during the lanes | {', '.join(load_cells) or '—'} (the host runs other build/agent jobs; recorded, not controlled) |")
    w("")
    w("### Versions (pinned for this receipt)")
    w("")
    w("| component | version |")
    w("|---|---|")
    dists = header["distributions"]
    w(f"| parsanol (published py binding, PyPI) | {dists.get('parsanol') or '—'} |")
    w(f"| xgrammar (pip) | {dists.get('xgrammar') or '—'} |")
    w(f"| llguidance (pip) | {dists.get('llguidance') or '—'} |")
    w(f"| Lark (pip) | {dists.get('lark') or '—'} |")
    w(f"| ANTLR python3 runtime (pip) | {dists.get('antlr4-python3-runtime') or '—'} |")
    w(f"| torch (xgrammar's dependency, pip) | {dists.get('torch') or '—'} |")
    crates = header["crates"]
    w(f"| tree-sitter (rust crate, `runners/ts-rust/Cargo.lock`) | {crates.get('tree-sitter') or '—'} |")
    w(f"| tree-sitter-json (rust crate) | {crates.get('tree-sitter-json') or '—'} |")
    npm = header["npm"]
    w(f"| tree-sitter (npm, the load lane's `require`) | {npm.get('tree-sitter') or '—'} |")
    w(f"| tree-sitter-json (npm) | {npm.get('tree-sitter-json') or '—'} |")
    w(f"| parsanol engine (this worktree, `parsanol/Cargo.toml`) | {parsanol_engine_version()} (the runners build it from source) |")
    commit = header.get("engine_commit")
    subject = (header.get("engine_commit_subject") or "").replace("|", "\\|")
    commit_text = f"`{commit}` — {subject}" if commit and subject else (f"`{commit}`" if commit else "—")
    w(f"| parsanol engine commit (this worktree, `git rev-parse HEAD`) | {commit_text} |")
    w("")
    w("### Inputs (byte-identical for every engine; sha256)")
    w("")
    w("| input | bytes | sha256 |")
    w("|---|---:|---|")
    for name, (bytes_, digest) in header["inputs"].items():
        w(f"| `benchmarks/published/{name}` | {bytes_:,} | `{digest[:16]}…` |")
    w("")
    w("### Harness — the exact invocations (no competitor code changed)")
    w("")
    for name in ("parse", "keystroke", "constrained", "load", "recovery"):
        if name in lanes:
            w(f"- **{name}**: `{lanes[name].command}`")
    w("")
    w("## Axis 1 — raw parse throughput (JSON corpus, 447,801 B)")
    w("")
    if "parse" not in lanes:
        w("not measured in this session.")
    else:
        s = summaries["parse"]
        w("One `bench.py` pass per leg (min-of-15 per document inside a pass),")
        w(f"{len(lanes['parse'].legs)} legs back to back, every engine in the same")
        w("passes; µs/byte, the row is the min over the legs and the leg list is")
        w("shown. Full consumption asserted by every runner before timing.")
        w("")
        w("| engine | µs/byte (min) | legs | vs parsanol VM |")
        w("|---|---:|---|---|")
        vm = s["parsanol-vm"]["min_us_per_byte"] if s.get("parsanol-vm") else None
        for key in ("parsanol-vm", "tree-sitter", "parsanol-interpreter", "lark", "antlr"):
            row = s.get(key)
            if not row:
                w(f"| {PARSE_LABELS[key]} | FAILED | — | — |")
                continue
            if key == "parsanol-vm":
                w(f"| **{PARSE_LABELS[key]}** | **{row['min_us_per_byte']:.3f}** | {fmt_list(row['legs_us_per_byte'])} | 1.0× |")
            elif vm:
                w(f"| {PARSE_LABELS[key]} | {row['min_us_per_byte']:.3f} | {fmt_list(row['legs_us_per_byte'])} | {row['min_us_per_byte'] / vm:.2f}× the VM's µs/B |")
            else:
                w(f"| {PARSE_LABELS[key]} | {row['min_us_per_byte']:.3f} | {fmt_list(row['legs_us_per_byte'])} | — |")
        w("")
        if vm and s.get("tree-sitter"):
            v, text = verdict(vm, s["tree-sitter"]["min_us_per_byte"])
            w(f"**Verdict (VM vs tree-sitter): {v}** — parsanol's VM reads {vm:.3f} µs/B")
            w(f"against tree-sitter's {s['tree-sitter']['min_us_per_byte']:.3f} on the same host and passes: {text}.")
        if s.get("parsanol-interpreter") and s.get("tree-sitter"):
            v, text = verdict(s["parsanol-interpreter"]["min_us_per_byte"], s["tree-sitter"]["min_us_per_byte"])
            w("")
            w(f"**Verdict (interpreter vs tree-sitter): {v}** — {text}.")
        for key, label in (("lark", "Lark"), ("antlr", "ANTLR")):
            if vm and s.get(key):
                v, text = verdict(vm, s[key]["min_us_per_byte"])
                w("")
                w(f"**Verdict (VM vs {label}): {v}** — {text}.")
    w("")
    w("## Axis 2 — keystroke-scale incremental editing (200-edit traces)")
    w("")
    if "keystroke" not in lanes:
        w("not measured in this session.")
    else:
        s = summaries["keystroke"]
        w("Whole 200-edit trace per leg, the engine order alternating per leg,")
        w("tree identity asserted per step by both runners (the incremental tree")
        w("must equal a from-scratch parse). Wall p50 per step (µs); parsanol's")
        w("process-CPU p50 is shown alongside (the tree-sitter runner reports wall")
        w("only — its harness is unmodified).")
        w("")
        w("| doc | engine | step p50 wall (µs) per leg | median | p95 (median) | cpu p50 (median) | identity failures |")
        w("|---|---|---|---:|---:|---:|---:|")
        for doc in KEYSTROKE_DOCS:
            rows = s[doc]
            for engine, label in (("parsanol", "parsanol"), ("tree-sitter", "tree-sitter")):
                row = rows.get(engine)
                if not row:
                    w(f"| {doc} | {label} | FAILED | — | — | — | — |")
                    continue
                p50s = row["wall_p50_us"]
                p95s = row["wall_p95_us"]
                cpu = row["cpu_p50_us"]
                cpu_text = f"{median(cpu):.1f}" if cpu else "—"
                w(f"| {doc} ({'13,290' if doc == 'doc0' else '151,823'} B) | {label} | {fmt_list(p50s, 1)} | **{median(p50s):.1f}** | {median(p95s):.0f} | {cpu_text} | {row['identity_failures']} / {row['steps']} steps |")
        w("")
        for doc in KEYSTROKE_DOCS:
            rows = s[doc]
            if rows.get("parsanol") and rows.get("tree-sitter"):
                ours = median(rows["parsanol"]["wall_p50_us"])
                theirs = median(rows["tree-sitter"]["wall_p50_us"])
                v, text = verdict(ours, theirs)
                w(f"**Verdict ({doc}): {v}** — parsanol {ours:.1f} µs vs tree-sitter {theirs:.1f} µs wall p50: {text}.")
        w("")
    w("## Axis 3 — constrained decoding (mask µs/token, 28-step json trajectory)")
    w("")
    if "constrained" not in lanes:
        w("not measured in this session.")
    else:
        s = summaries["constrained"]
        w("`constrained_decode_bench.py` per leg (one subprocess per engine per")
        w("leg, the mask asserted to allow the trajectory's next byte at every")
        w("step); median µs/token over the legs, the leg list shown.")
        w("")
        w("| vocab | engine | mask µs/token per leg | median | compile | peak RSS MB |")
        w("|---|---|---|---:|---:|---:|")
        for vocab in VOCABS:
            for engine, label in CONSTRAINED_LABELS.items():
                row = s[vocab].get(engine)
                if not row:
                    w(f"| {vocab // 1024}k | {label} | FAILED | — | — | — |")
                    continue
                w(f"| {vocab // 1024}k | {label} | {fmt_list(row['mask_us_per_token'], 2)} | **{row['mask_us_per_token_median']:.2f}** | {median(row['compile_us']) / 1000:.1f} ms | {median(row['peak_rss_mb']):.0f} |")
        w("")
        for vocab in VOCABS:
            rows = s[vocab]
            if not rows.get("parsanol"):
                continue
            for engine in ("xgrammar", "llguidance"):
                if rows.get(engine):
                    v, text = verdict(rows["parsanol"]["mask_us_per_token_median"],
                                      rows[engine]["mask_us_per_token_median"])
                    w(f"**Verdict ({vocab // 1024}k, parsanol vs {engine}): {v}** — {text}.")
        w("")
    w("## Axis 4 — artifact load (process CPU, one process per engine)")
    w("")
    if "load" not in lanes:
        w("not measured in this session.")
    else:
        s = summaries["load"]
        w(f"`competitor_matrix.py load-packed` ({min(args.legs, 3)} rotated legs inside each")
        w("invocation, a fresh process per engine per leg; the timed region is")
        w("the engine's own import + artifact/grammar load; process CPU is the")
        w("comparator on a loaded host, peak RSS is `ru_maxrss`).")
        w("")
        w("| engine | load CPU ms (min) | per invocation | wall ms (min) | peak RSS MB |")
        w("|---|---:|---|---:|---:|")
        for key, label in LOAD_LABELS.items():
            row = s.get(key) or {}
            if row.get("failed"):
                w(f"| {label} | FAILED | — | — | — |")
                continue
            w(f"| {label} | **{row['cpu_ms_min']:.1f}** | {fmt_list(row['cpu_ms_per_invocation'], 1)} | {row['wall_ms_min']:.1f} | {row['peak_rss_mb']:.1f} |")
        w("")
        packed = s.get("parsanol-packed") or {}
        if not packed.get("failed"):
            for engine in ("tree-sitter", "antlr", "lark"):
                row = s.get(engine) or {}
                if row and not row.get("failed"):
                    v, text = verdict(packed["cpu_ms_min"], row["cpu_ms_min"])
                    w(f"**Verdict (parsanol packed vs {engine}): {v}** — {text}.")
        w("")
    w("## Axis 5 — error recovery quality (61-row corrupted-JSON corpus)")
    w("")
    if "recovery" not in lanes:
        w("not measured in this session.")
    else:
        s = summaries["recovery"]
        p = s.get("parsanol")
        t = s.get("tree-sitter")
        a = s.get("antlr") or {}
        w("The deterministic quality axis (no timing): `run_parsanol recovery`")
        w("and `run_ts recovery` over the committed corrupted corpus, scored by")
        w("`score_recovery.py` (suffix recovery excludes truncation; recall over")
        w("the node-samples; diagnostic distance over reported-error cases),")
        w("and ANTLR via `competitor_matrix.py recovery-antlr`.")
        w("")
        if p and t:
            w("| metric | parsanol | tree-sitter | ANTLR |")
            w("|---|---|---|---|")
            w(f"| suffix recovery (mean) | **{p['suffix_pct']:.1f}%** | {t['suffix_pct']:.1f}% | {a.get('suffix_pct', 0):.1f}% |")
            w(f"| structure recall (node-samples) | **{p['recall_pct']:.1f}%** | {t['recall_pct']:.1f}% | — |")
            w(f"| diagnostic distance (reported-error cases, lower is better) | **±{p['diag_bytes']:,.0f} B** ({p['diag_cases']}) | ±{t['diag_bytes']:,.0f} B ({t['diag_cases']}) | ±{a.get('diag_bytes', 0):,.0f} B ({a.get('diag_cases', 0)}) |")
            if a.get("paired_cases"):
                w(f"| diagnostic vs ANTLR (paired, {a['paired_cases']} cases both reported) | **±{a['paired_parsanol_bytes']:,.0f} B** | — | ±{a['paired_antlr_bytes']:,.0f} B |")
            w("")
            v, text = verdict(p["suffix_pct"], t["suffix_pct"], lower_is_better=False)
            w(f"**Verdict (suffix recovery vs tree-sitter): {v}** — {text}.")
            v, text = verdict(p["recall_pct"], t["recall_pct"], lower_is_better=False)
            w(f"**Verdict (structure recall vs tree-sitter): {v}** — {text}.")
            v, text = verdict(p["diag_bytes"], t["diag_bytes"])
            w(f"**Verdict (diagnostic distance vs tree-sitter): {v}** — {text}.")
            if a.get("diag_bytes"):
                v, text = verdict(p["diag_bytes"], a["diag_bytes"])
                w(f"**Verdict (diagnostic distance vs ANTLR): {v}** — {text}.")
        else:
            w("FAILED — the recovery runners or scorer did not produce the TOTAL line.")
    w("")
    w("## Not measured in this session")
    w("")
    w("- **The wasm tier in node** (the issue's optional lane): not run — the")
    w("  published `@parsanol/wasm` artifact has no same-tier competitor harness")
    w("  in this repository (the node tree-sitter binding is reference-only:")
    w("  `run_tree_sitter.js` throws `Invalid argument` on inputs ≥ ~150 KB, so")
    w("  the corpus's doc1/doc3 are outside its range).")
    w("")
    w("## Reproducing — the one command")
    w("")
    w("```sh")
    w("# 1. build the two rust runners (the parsanol runner builds the engine")
    w("#    from this worktree's parsanol/ crate; tree-sitter's rust binding is")
    w("#    resolved by runners/ts-rust/Cargo.toml and recorded in its Cargo.lock)")
    w("(cd benchmarks/published/runners/parsanol && cargo build --release)")
    w("(cd benchmarks/published/runners/ts-rust && cargo build --release)")
    w("# 2. one venv with every python competitor at the receipt's pins")
    w("python3 -m venv /tmp/headtohead-venv")
    w("/tmp/headtohead-venv/bin/pip install -r benchmarks/published/requirements-headtohead.txt")
    w("#    bench.py resolves ANTLR's interpreter at the README's documented path")
    w("python3 -m venv benchmarks/published/runners/antlr/.venv")
    w("benchmarks/published/runners/antlr/.venv/bin/pip install antlr4-python3-runtime==4.13.2")
    w("# 3. tree-sitter's node binding for the load lane (NODE_PATH; no repo install)")
    w("mkdir -p /tmp/headtohead-node && cd /tmp/headtohead-node && npm init -y \\")
    w("  && npm install tree-sitter@0.21.1 tree-sitter-json@0.24.8")
    w("# 4. the matrix")
    w("python3 benchmarks/published/same_host_headtohead.py \\")
    w("  --python /tmp/headtohead-venv/bin/python \\")
    w("  --node-path /tmp/headtohead-node/node_modules \\")
    w(f"  --legs {args.legs} \\")
    w(f"  --out benchmarks/published/results/{Path(args.out).name} \\")
    w("  --json-out /tmp/same-host-headtohead.json")
    w("```")
    w("")
    w("The `workflow_dispatch` recipe (`.github/workflows/same-host-headtohead.yml`)")
    w("runs exactly these steps on a self-hosted quiet host and uploads the")
    w("receipt as the `same-host-headtohead` artifact; it is never scheduled —")
    w("a quiet host is part of the method.")
    w("")
    w("## Failures")
    w("")
    any_failed = False
    for lane in lanes.values():
        for failure in lane.failed:
            any_failed = True
            w(f"- `{lane.name}`: {failure}")
    if not any_failed:
        w("none — every runner completed and every assertion held.")
    w("")
    return "\n".join(out)


def parsanol_engine_version() -> str:
    """The engine version the rust runners build from source: the root
    workspace's `[workspace.package] version` (the parsanol crate
    inherits it)."""
    for rel in ("Cargo.toml", "parsanol/Cargo.toml"):
        path = ROOT / rel
        if not path.is_file():
            continue
        text = path.read_text()
        match = re.search(r"^\[workspace\.package\][^\[]*?^version = \"([^\"]+)\"", text, re.M | re.S)
        if match:
            return match.group(1)
        match = re.search(r'^version = "([^"]+)"', text, re.M)
        if match:
            return match.group(1)
    return "—"


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--python", default=sys.executable,
                    help="the interpreter with every python competitor installed")
    ap.add_argument("--node-path", default=None,
                    help="a node_modules tree with tree-sitter + tree-sitter-json (NODE_PATH)")
    ap.add_argument("--lanes", default="parse,keystroke,constrained,load,recovery")
    ap.add_argument("--legs", type=int, default=3, help="legs per lane")
    ap.add_argument("--parse-rounds", type=int, default=15, help="min-of-N per document")
    ap.add_argument("--out", required=True, help="the dated receipt (markdown)")
    ap.add_argument("--json-out", default=None, help="the raw samples (json)")
    args = ap.parse_args()

    wanted = [s.strip() for s in args.lanes.split(",") if s.strip()]
    header = host_header(args, args.python)
    lanes: dict[str, Lane] = {}
    print(f"host: {header['cpu']}, load {loadavg_text(os.getloadavg())}", file=sys.stderr)
    if "parse" in wanted:
        lanes["parse"] = parse_lane(args, args.python)
    if "keystroke" in wanted:
        lanes["keystroke"] = keystroke_lane(args)
    if "constrained" in wanted:
        lanes["constrained"] = constrained_lane(args, args.python)
    if "load" in wanted:
        lanes["load"] = load_lane(args, args.python)
    if "recovery" in wanted:
        lanes["recovery"] = recovery_lane(args, args.python)

    summaries = {
        "parse": summarize_parse(lanes["parse"]) if "parse" in lanes else {},
        "keystroke": summarize_keystroke(lanes["keystroke"]) if "keystroke" in lanes else {},
        "constrained": summarize_constrained(lanes["constrained"]) if "constrained" in lanes else {},
        "load": summarize_load(lanes["load"]) if "load" in lanes else {},
        "recovery": summarize_recovery(lanes["recovery"]) if "recovery" in lanes else {},
    }
    receipt = render(header, lanes, summaries, args)
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(receipt)
    print(f"receipt -> {out_path}", file=sys.stderr)
    if args.json_out:
        payload = {
            "header": header,
            "lanes": {
                name: {"command": lane.command, "legs": lane.legs, "failed": lane.failed,
                       "load_samples": lane.load_samples, "load_after": lane.load_after}
                for name, lane in lanes.items()
            },
            "summaries": summaries,
        }
        Path(args.json_out).write_text(json.dumps(payload, indent=2))
        print(f"samples -> {args.json_out}", file=sys.stderr)
    failed = any(lane.failed for lane in lanes.values())
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
