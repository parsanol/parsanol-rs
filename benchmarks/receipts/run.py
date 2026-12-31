#!/usr/bin/env python3
"""Benchmark receipt harness for parsanol-rs#1011.

One command produces machine-readable receipts (JSON) and a dated
markdown summary covering:

  * artifact load  — small `benchmarks/published/json-artifact.json` and the
                     large synthetic EXPRESS-sized artifact, JSON + packed
                     `.pargc`, fresh subprocess per sample (process CPU,
                     peak RSS, cold-start allocations)
  * full parse     — JSON corpus + EXPRESS-sized grammar (VM)
  * state atoms    — counter (StateInc/Dec/Count) + stack (StatePush/Shift)
  * incremental    — doc0/doc3 keystroke traces, with tree-identity check
  * error recovery — the corrupted JSON corpus

It also runs a best-effort per-runtime matrix (Rust, Ruby, Python,
TypeScript, wasm) on the same artifacts, skipping missing runtimes, and
gates the run against `benchmarks/budgets.json` (documented regression
budgets derived from the committed receipts).

Usage:
  python3 benchmarks/receipts/run.py
  python3 benchmarks/receipts/run.py --date 2026-12-18 --no-budget-check
  CARGO=/path/to/limited-cargo python3 benchmarks/receipts/run.py --build
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RECEIPTS_DIR = ROOT / "benchmarks" / "receipts"
FIXTURES_DIR = RECEIPTS_DIR / "fixtures"
RUNNER_DIR = RECEIPTS_DIR / "runner"

JSON_TOKEN_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?'
    r"|true|false|null|[\[\]{}:,]"
)
WORD_TOKEN_RE = re.compile(
    r'"(?:\\.|[^"\\])*"|-?[0-9]+(?:\.[0-9]+)?|[A-Za-z_][A-Za-z0-9_]*|[\[\]{}():,;.]'
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fixture_record(path: Path, display: str | None = None) -> dict:
    return {
        "path": display or str(path),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def count_tokens(text: str, regex) -> int:
    return len(regex.findall(text))


def run_json_command(cmd: list[str], timeout: int = 300) -> dict:
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr[-2000:]}"
        )
    return json.loads(proc.stdout)


def ensure_runner(binaries: dict[str, Path], build: bool) -> None:
    missing = [name for name, path in binaries.items() if not path.is_file()]
    if not missing and not build:
        return
    cargo = os.environ.get("CARGO", "cargo")
    cmd = [cargo, "build", "--release", "--manifest-path", str(RUNNER_DIR / "Cargo.toml")]
    print(f"building receipt harness: {' '.join(cmd)}", file=sys.stderr)
    subprocess.run(cmd, check=True)
    for name, path in binaries.items():
        if not path.is_file():
            raise FileNotFoundError(f"harness binary {name} not found at {path}")


def find_binaries() -> dict[str, Path]:
    candidates = [
        RUNNER_DIR / "target" / "release",
        ROOT / "target" / "release",
    ]
    receipts = None
    load = None
    env_receipts = os.environ.get("PARSANOL_RECEIPTS_BIN")
    env_load = os.environ.get("PARSANOL_RECEIPTS_LOAD_BIN")
    if env_receipts:
        receipts = Path(env_receipts)
    if env_load:
        load = Path(env_load)
    for directory in candidates:
        if receipts is None and (directory / "parsanol-receipts").is_file():
            receipts = directory / "parsanol-receipts"
        if load is None and (directory / "parsanol-receipts-load").is_file():
            load = directory / "parsanol-receipts-load"
    receipts = receipts or (candidates[0] / "parsanol-receipts")
    load = load or (candidates[0] / "parsanol-receipts-load")
    return {"receipts": receipts, "load": load}


def verify_fixture_manifest(fixtures_dir: Path) -> dict:
    manifest_path = fixtures_dir / "manifest.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"missing fixture manifest: {manifest_path}")
    manifest = json.loads(manifest_path.read_text())

    def check(rel: str, bytes_key: str, hash_key: str) -> None:
        path = fixtures_dir / rel
        if not path.is_file():
            raise FileNotFoundError(f"missing fixture {path}")
        actual_bytes = path.stat().st_size
        actual_hash = sha256_file(path)
        entry = manifest["fixtures"]
        # Locate the record by rel name for a readable error.
        found = None
        for fixture in entry.values():
            if fixture.get("artifact") == rel or fixture.get("source") == rel:
                found = fixture
            for sub in fixture.get("entries", {}).values():
                if sub.get("input") == rel:
                    found = sub
            if fixture.get("input") == rel or fixture.get("half_input") == rel:
                found = fixture
        if found is None:
            raise ValueError(f"fixture manifest names no record for {rel}")
        if found.get(bytes_key) != actual_bytes or found.get(hash_key) != actual_hash:
            raise ValueError(
                f"fixture drift: {rel} is {actual_bytes} B {actual_hash}, "
                f"manifest expects {found.get(bytes_key)} B {found.get(hash_key)}"
            )

    express = manifest["fixtures"]["express_sized"]
    check(express["source"], "source_bytes", "source_sha256")
    check(express["artifact"], "artifact_bytes", "artifact_sha256")
    check(express["input"], "input_bytes", "input_sha256")
    check(express["half_input"], "half_input_bytes", "half_input_sha256")
    state = manifest["fixtures"]["state_atoms"]
    check(state["artifact"], "artifact_bytes", "artifact_sha256")
    for name, entry in state["entries"].items():
        check(entry["input"], "input_bytes", "input_sha256")
    return manifest


def load_samples(load_bin: Path, targets: list[dict], legs: int) -> dict:
    samples: dict[tuple[str, str], list[dict]] = {
        (t["name"], t["format"]): [] for t in targets
    }
    for leg in range(legs):
        order = targets[leg % len(targets):] + targets[: leg % len(targets)]
        for target in order:
            proc = subprocess.run(
                [str(load_bin), target["path"]],
                capture_output=True,
                text=True,
                timeout=120,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    f"load sample failed for {target['path']}: {proc.stderr[-1000:]}"
                )
            sample = json.loads(proc.stdout)
            if sample["packed"] != (target["format"] == "pargc"):
                raise RuntimeError(f"unexpected packed flag for {target['path']}")
            if sample["bytes"] != target["bytes"]:
                raise RuntimeError(
                    f"size mismatch for {target['path']}: {sample['bytes']} != {target['bytes']}"
                )
            if "main" not in sample["entries"]:
                raise RuntimeError(f"entry `main` missing after loading {target['path']}")
            samples[(target["name"], target["format"])].append(sample)

    summary = {}
    for target in targets:
        key = (target["name"], target["format"])
        rows = samples[key]
        cpus = sorted(r["cpu_ns"] for r in rows)
        walls = sorted(r["wall_ns"] for r in rows)
        rsss = sorted(r["maxrss_kb"] for r in rows)
        allocs = sorted(r["alloc_count"] for r in rows)
        alloc_bytes = sorted(r["alloc_bytes"] for r in rows)
        median_idx = len(rows) // 2
        ms = cpus[0] / 1e6
        summary[f"{target['name']}.{target['format']}"] = {
            "fixture": target["name"],
            "format": target["format"],
            "path": target["display"],
            "bytes": target["bytes"],
            "sha256": target["sha256"],
            "samples": len(rows),
            "cpu_ms_min": ms,
            "cpu_ms_median": cpus[median_idx] / 1e6,
            "cpu_ms_max": cpus[-1] / 1e6,
            "wall_ms_min": walls[0] / 1e6,
            "ms_per_kb": ms / (target["bytes"] / 1024.0),
            "peak_rss_mb_median": rsss[median_idx] / 1024.0,
            "peak_rss_mb_max": rsss[-1] / 1024.0,
            "alloc_count_median": allocs[median_idx],
            "alloc_count_min": allocs[0],
            "alloc_bytes_median": alloc_bytes[median_idx],
            "alloc_bytes_min": alloc_bytes[0],
        }
    return summary


def parse_summary(result: dict, token_count: int) -> dict:
    # Process CPU is the comparator (scheduling-load robust, like the load
    # lane); the wall-clock min is carried alongside.
    total_ns = result.get("total_cpu_ns", result.get("total_ns", 0))
    total_wall = result.get("total_wall_ns", total_ns)
    total_bytes = result["total_bytes"]
    return {
        **result,
        "total_ns": total_ns,
        "total_cpu_ns": total_ns,
        "total_wall_ns": total_wall,
        "tokens": token_count,
        "us_per_byte": (total_ns / total_bytes / 1000.0) if total_bytes else 0.0,
        "bytes_per_second": (total_bytes * 1e9 / total_ns) if total_ns else 0.0,
        "tokens_per_second": (token_count * 1e9 / total_ns) if total_ns else 0.0,
        "peak_rss_mb": result.get("maxrss_kb", 0) / 1024.0,
    }


def run_matrix(root: Path, engine_version: str, rust_receipt: dict,
               json_artifact: Path, express_artifact: Path,
               json_corpus: Path, express_input: Path) -> dict:
    """Best-effort per-runtime matrix. Missing runtimes are skipped with
    a reason; a present-but-failing runtime is reported as failed and
    never fails the harness."""
    matrix: dict = {}

    rr = rust_receipt["parse"]["json_corpus"]
    rl = rust_receipt["load"]["json_artifact.json"]
    ex = rust_receipt["parse"]["express_sized"]["full"]
    matrix["rust"] = {
        "status": "ok",
        "runtime": "rust",
        "version": engine_version,
        "note": "measured by this harness (VM parse lane; process-CPU load)",
        "load_json_ms": rl["cpu_ms_min"],
        "json_tokens_per_second": rr["tokens_per_second"],
        "express_tokens_per_second": ex["tokens_per_second"],
    }

    corpus_docs = sorted(json_corpus.glob("*.json"))
    json_token_count = sum(
        count_tokens(p.read_text(encoding="utf-8"), JSON_TOKEN_RE) for p in corpus_docs
    )
    express_tokens = count_tokens(
        express_input.read_text(encoding="utf-8"), WORD_TOKEN_RE
    )

    def run_snippet(
        runtime: str,
        probe_cmd: list[str],
        snippet_cmd: list[str],
        timeout: int = 90,
    ) -> None:
        if shutil.which(probe_cmd[0]) is None:
            matrix[runtime] = {
                "status": "skipped",
                "runtime": runtime,
                "reason": f"{probe_cmd[0]} not on PATH",
            }
            return
        try:
            proc = subprocess.run(
                snippet_cmd, capture_output=True, text=True, timeout=timeout
            )
        except subprocess.TimeoutExpired:
            matrix[runtime] = {
                "status": "failed",
                "runtime": runtime,
                "reason": f"timed out after {timeout}s",
            }
            return
        line = None
        for candidate in reversed(proc.stdout.splitlines()):
            if candidate.strip().startswith("{"):
                line = candidate.strip()
                break
        if line is None:
            matrix[runtime] = {
                "status": "skipped",
                "runtime": runtime,
                "reason": (proc.stderr.strip() or f"exit {proc.returncode}")[-300:],
            }
            return
        payload = json.loads(line)
        if payload.get("status") != "ok":
            matrix[runtime] = {
                "status": payload.get("status", "skipped"),
                "runtime": runtime,
                "reason": payload.get("reason", ""),
            }
            return
        load_ns = payload["load_ns"]
        corpus_ns = max(payload["corpus_ns"], 1)
        expr_ns = max(payload["express_ns"], 1)
        matrix[runtime] = {
            "status": "ok",
            "runtime": runtime,
            "version": payload.get("version"),
            "load_json_ms": load_ns / 1e6,
            "json_tokens_per_second": json_token_count * 1e9 / corpus_ns,
            "express_tokens_per_second": express_tokens * 1e9 / expr_ns,
            "json_parse_ns": payload["corpus_ns"],
            "express_parse_ns": payload["express_ns"],
        }

    python_script = r"""
import json, pathlib, sys, time
try:
    import parsanol
    version = getattr(parsanol, "__version__", None) or getattr(parsanol, "version", None)
    if callable(version):
        try:
            version = version()
        except Exception:
            version = None
except Exception as exc:
    print(json.dumps({"status": "skipped", "reason": "import parsanol: %s" % exc}))
    sys.exit(0)
art_path, corpus_dir, expr_art_path, expr_path, entry = sys.argv[1:6]
try:
    t0 = time.perf_counter_ns()
    a = parsanol.PargArtifact.from_path(art_path)
    names = list(a.entry_names())
    load_ns = time.perf_counter_ns() - t0
    docs = [p for p in sorted(pathlib.Path(corpus_dir).glob("*.json"))]
    texts = [p.read_text(encoding="utf-8") for p in docs]
    t0 = time.perf_counter_ns()
    for text in texts:
        a.parse(text, entry)
    corpus_ns = time.perf_counter_ns() - t0
    expr_rt = parsanol.PargArtifact.from_path(expr_art_path)
    expr_text = pathlib.Path(expr_path).read_text(encoding="utf-8")
    t0 = time.perf_counter_ns()
    expr_rt.parse(expr_text, entry)
    expr_ns = time.perf_counter_ns() - t0
    print(json.dumps({"status": "ok", "version": version, "entries": names,
                      "load_ns": load_ns, "corpus_ns": corpus_ns, "express_ns": expr_ns}))
except Exception as exc:
    print(json.dumps({"status": "failed", "reason": repr(exc)[:300]}))
"""
    run_snippet(
        "python",
        ["python3"],
        [
            sys.executable,
            "-c",
            python_script,
            str(json_artifact),
            str(json_corpus),
            str(express_artifact),
            str(express_input),
            "main",
        ],
    )

    ruby_script = r"""
require "json"
begin
  require "parsanol"
rescue LoadError => e
  puts JSON.generate({"status"=>"skipped","reason"=>e.message})
  exit 0
end
art_path, corpus_dir, expr_art_path, expr_path, entry = ARGV
begin
  t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  a = Parsanol::PARG::Artifact.load(art_path)
  names = a.envelope["entries"].keys
  load_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0
  texts = Dir.glob(File.join(corpus_dir, "*.json")).sort.map { |p| File.read(p) }
  t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  texts.each { |text| a.parse(entry, text) }
  corpus_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0
  expr_rt = Parsanol::PARG::Artifact.load(expr_art_path)
  expr_text = File.read(expr_path)
  t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  expr_rt.parse(entry, expr_text)
  expr_ns = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0
  version = defined?(Parsanol::VERSION) ? Parsanol::VERSION : nil
  puts JSON.generate({"status"=>"ok","version"=>version,"entries"=>names,
                      "load_ns"=>load_ns,"corpus_ns"=>corpus_ns,"express_ns"=>expr_ns})
rescue Exception => e
  puts JSON.generate({"status"=>"failed","reason"=>(e.message || e.class.to_s)[0,300]})
end
"""
    run_snippet(
        "ruby",
        ["ruby"],
        [
            "ruby",
            "-e",
            ruby_script,
            "--",
            str(json_artifact),
            str(json_corpus),
            str(express_artifact),
            str(express_input),
            "main",
        ],
    )

    ts_script = r"""
import fs from 'node:fs';
import path from 'node:path';
const modName = process.env.PARSANOL_TS_MODULE || 'parsanol';
let mod;
try {
  mod = await import(modName);
} catch (exc) {
  console.log(JSON.stringify({status: 'skipped', reason: `import ${modName}: ${exc.message}`}));
  process.exit(0);
}
const PargRuntime = mod.PargRuntime;
if (!PargRuntime) {
  console.log(JSON.stringify({status: 'skipped', reason: `${modName} has no PargRuntime export`}));
  process.exit(0);
}
try {
  const [artPath, corpusDir, exprArtPath, exprPath, entry] = process.argv.slice(1);
  const t0 = process.hrtime.bigint();
  const rt = PargRuntime.fromFile(artPath, entry);
  const loadNs = Number(process.hrtime.bigint() - t0);
  const docs = fs.readdirSync(corpusDir).filter(n => n.endsWith('.json')).sort();
  const texts = docs.map(n => fs.readFileSync(path.join(corpusDir, n), 'utf8'));
  const t1 = process.hrtime.bigint();
  for (const text of texts) rt.parseShape(text);
  const corpusNs = Number(process.hrtime.bigint() - t1);
  const exprRt = PargRuntime.fromFile(exprArtPath, entry);
  const exprText = fs.readFileSync(exprPath, 'utf8');
  const t2 = process.hrtime.bigint();
  exprRt.parseShape(exprText);
  const exprNs = Number(process.hrtime.bigint() - t2);
  console.log(JSON.stringify({status: 'ok', version: mod.version || null,
    load_ns: loadNs, corpus_ns: corpusNs, express_ns: exprNs}));
} catch (exc) {
  console.log(JSON.stringify({status: 'failed', reason: String(exc).slice(0, 300)}));
}
"""
    run_snippet(
        "typescript",
        ["node"],
        [
            "node",
            "--input-type=module",
            "-e",
            ts_script,
            str(json_artifact),
            str(json_corpus),
            str(express_artifact),
            str(express_input),
            "main",
        ],
    )

    wasm_probe = r"""
let ok = false;
let reason = 'module @parsanol/wasm not installed (set PARSANOL_WASM_MODULE and build the web tier)';
try {
  const name = process.env.PARSANOL_WASM_MODULE || '@parsanol/wasm';
  const mod = await import(name);
  ok = Boolean(mod);
  reason = 'wasm module found; wasm lane not auto-invoked (use the typescript/node lane)';
} catch (exc) {
  reason = `module @parsanol/wasm not installed: ${exc.message}`;
}
console.log(JSON.stringify({status: ok ? 'skipped' : 'skipped', reason}));
"""
    if shutil.which("node") is None:
        matrix["wasm"] = {
            "status": "skipped",
            "runtime": "wasm",
            "reason": "node not on PATH",
        }
    else:
        proc = subprocess.run(
            ["node", "--input-type=module", "-e", wasm_probe],
            capture_output=True,
            text=True,
            timeout=30,
        )
        line = next(
            (l for l in reversed(proc.stdout.splitlines()) if l.strip().startswith("{")),
            None,
        )
        payload = json.loads(line) if line else {"reason": proc.stderr[-200:]}
        matrix["wasm"] = {
            "status": "skipped",
            "runtime": "wasm",
            "reason": payload.get("reason", "not configured"),
        }
    return matrix


def evaluate_budgets(budgets: dict, metrics: dict) -> dict:
    results = []
    okay = True
    for rule in budgets.get("rules", []):
        metric = rule["metric"]
        direction = rule["direction"]
        limit = rule["limit"]
        measured = metrics.get(metric)
        if measured is None:
            ok = False
            headroom = None
        elif direction == "max":
            ok = measured <= limit
            headroom = (limit / measured - 1.0) if measured > 0 else None
        else:
            ok = measured >= limit
            headroom = (measured / limit - 1.0) if limit > 0 else None
        if not ok:
            okay = False
        results.append(
            {
                "metric": metric,
                "direction": direction,
                "limit": limit,
                "measured": measured,
                "ok": ok,
                "headroom": headroom,
                "basis": rule.get("basis", ""),
            }
        )
    return {
        "schema": budgets.get("schema"),
        "file": "benchmarks/budgets.json",
        "updated": budgets.get("updated"),
        "ok": okay,
        "results": results,
    }


def render_markdown(receipt: dict) -> str:
    lines: list[str] = []
    add = lines.append
    add(f"# Receipt: load / parse / incremental / recovery — {receipt['date']} (parsanol {receipt['engine_version']})")
    add("")
    add(f"- commit: `{receipt['commit']}`" + ("" if receipt["worktree_clean"] else " (worktree had uncommitted harness changes)"))
    add(f"- rustc: `{receipt['host']['rustc']}`")
    add(f"- machine: {receipt['host']['platform']} ({receipt['host']['machine']})")
    add(f"- issue: parsanol/parsanol-rs#1011")
    add(f"- method: process CPU (getrusage) comparator, min-of-N; load is "
        f"fresh-subprocess; parse rounds={receipt['methodology']['parse_rounds']}; "
        f"load legs={receipt['methodology']['load_legs']}; "
        f"recovery={receipt['fixtures']['corrupted_json_corpus'].get('recovery_subset_note', '')}; "
        f"tokens: JSON lexical tokenizer / fixture lexical tokens (see README)")
    add("")
    add("## Fixtures (sizes + sha256)")
    add("")
    add("| fixture | bytes | sha256 |")
    add("|---|---:|---|")
    for name, rec in receipt["fixtures"].items():
        if "bytes" in rec and "sha256" in rec and not rec.get("directory"):
            add(f"| {name} | {rec['bytes']:,} | `{rec['sha256'][:16]}…` |")
        elif "artifact_bytes" in rec:
            add(f"| {name} artifact | {rec['artifact_bytes']:,} | `{rec['artifact_sha256'][:16]}…` |")
            if "input_bytes" in rec:
                add(f"| {name} input | {rec['input_bytes']:,} | `{rec['input_sha256'][:16]}…` |")
            if "half_input_bytes" in rec:
                add(f"| {name} half input | {rec['half_input_bytes']:,} | `{rec['half_input_sha256'][:16]}…` |")
        elif "entries" in rec:
            pass
    add("")
    add("Full hashes and the JSON corpus/corrupted corpus aggregates are in the JSON receipt.")
    add("")
    add("## Artifact load (fresh subprocess per sample)")
    add("")
    add("| artifact | format | bytes | CPU min ms | ms/KB | peak RSS MB (median) | cold allocs | alloc bytes |")
    add("|---|---|---:|---:|---:|---:|---:|---:|")
    for key, row in receipt["load"].items():
        add(
            f"| {row['fixture']} | {row['format']} | {row['bytes']:,} | "
            f"{row['cpu_ms_min']:.2f} | {row['ms_per_kb']:.3f} | "
            f"{row['peak_rss_mb_median']:.1f} | {row['alloc_count_median']:,} | "
            f"{row['alloc_bytes_median']:,} |"
        )
    add("")
    add("## Full parse (min-of-N process-CPU total per document)")
    add("")
    add("| lane | engine | bytes | tokens | CPU ms (total min) | µs/byte | tokens/s |")
    add("|---|---|---:|---:|---:|---:|---:|")
    for key, row in receipt["parse"].items():
        if key == "express_sized":
            for part in ("full", "half"):
                p = row[part]
                add(
                    f"| express_sized ({part}) | {p['engine']} | {p['total_bytes']:,} | "
                    f"{p['tokens']:,} | {p['total_ns'] / 1e6:.2f} | "
                    f"{p['us_per_byte']:.4f} | {p['tokens_per_second']:,.0f} |"
                )
        else:
            add(
                f"| {key} | {row['engine']} | {row['total_bytes']:,} | "
                f"{row['tokens']:,} | {row['total_ns'] / 1e6:.2f} | "
                f"{row['us_per_byte']:.4f} | {row['tokens_per_second']:,.0f} |"
            )
    add("")
    add("## State-atom grammar (walker)")
    add("")
    add("| entry | atoms | input bytes | tokens | CPU ms (min) | tokens/s |")
    add("|---|---:|---:|---:|---:|---:|")
    for name, row in receipt["state_atoms"]["entries"].items():
        add(
            f"| {name} | {row['atoms']} | {row['total_bytes']:,} | {row['tokens']:,} | "
            f"{row['total_ns'] / 1e6:.2f} | {row['tokens_per_second']:,.0f} |"
        )
    add("")
    lin = receipt["linearity"]
    add("## Large-grammar linearity")
    add("")
    add(f"- EXPRESS-sized artifact: {receipt['fixtures']['express_sized']['artifact_bytes']:,} B, "
        f"{receipt['fixtures']['express_sized']['rules']} rules, "
        f"{receipt['fixtures']['express_sized']['atoms']} atoms")
    add(f"- full/half parse time ratio: {lin['express_parse_full_over_half_ratio']:.2f} "
        f"(bytes ratio {lin['express_bytes_ratio']:.2f})")
    add(f"- per-byte ratio full/half: {lin['express_parse_us_per_byte_ratio']:.2f}")
    add(f"- load ms/KB: json_artifact json {receipt['load']['json_artifact.json']['ms_per_kb']:.3f}, "
        f"packed {receipt['load']['json_artifact.pargc']['ms_per_kb']:.3f}; "
        f"express json {receipt['load']['express_sized.json']['ms_per_kb']:.3f}, "
        f"packed {receipt['load']['express_sized.pargc']['ms_per_kb']:.3f}")
    add("")
    add("## Incremental edits (retained tree, identity-checked)")
    add("")
    add("| trace | steps | fast-path | CPU p50 µs | CPU p95 µs | wall p50 µs | wall p95 µs | wall max µs | fresh p50 µs | identity failures |")
    add("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for name, row in receipt["incremental"].items():
        add(
            f"| {name} | {row['steps']} | {row['fastpath_steps']}/{row['steps']} | "
            f"{row['cpu_p50_ns'] / 1000:.1f} | {row['cpu_p95_ns'] / 1000:.1f} | "
            f"{row['p50_ns'] / 1000:.1f} | {row['p95_ns'] / 1000:.1f} | "
            f"{row['max_ns'] / 1000:.1f} | {row['fresh_p50_ns'] / 1000:.1f} | "
            f"{row['identity_failures']} |"
        )
    add("")
    add("## Error recovery (corrupted JSON corpus)")
    add("")
    rec = receipt["recovery"]["corrupted_json"]
    add(f"- cases: {rec['case_count']}; clean parses: {rec['ok_cases']}; "
        f"mean suffix coverage: {rec['suffix_coverage_mean'] * 100:.1f}%; "
        f"mean diagnostic distance: {rec['diag_distance_mean_bytes']:.0f} B "
        f"over {rec['reported_error_cases']} reported-error cases")
    add(f"- recovery throughput (process CPU): {rec['bytes_per_second'] / 1e6:.2f} MB/s, "
        f"{rec['tokens_per_second']:,.0f} tokens/s")
    add("")
    mask = receipt.get("constrained", {}).get("mask_32k")
    if mask:
        add("## Constrained-decoding mask (stateful session mask step)")
        add("")
        add(f"- vocab {mask['vocab_size']:,}, {mask['steps']}-step JSON trajectory, "
            f"{mask['rounds']} rounds; session open {mask['compile_ns'] / 1e6:.0f} ms")
        add(f"- mask step: process CPU min-of-rounds "
            f"{mask['cpu_ns_per_token_min'] / 1000:.2f} µs/token; "
            f"wall median {mask['wall_ns_per_token_median'] / 1000:.2f} µs/token")
        add("")
    add("## Per-engine matrix (best effort; missing runtimes skipped)")
    add("")
    add("| runtime | status | version | load JSON ms | JSON tokens/s | EXPRESS tokens/s | note |")
    add("|---|---|---|---:|---:|---:|---|")
    for name, row in receipt["matrix"].items():
        if row["status"] == "ok":
            add(
                f"| {name} | ok | {row.get('version') or '—'} | "
                f"{row.get('load_json_ms', 0):.2f} | "
                f"{row.get('json_tokens_per_second', 0):,.0f} | "
                f"{row.get('express_tokens_per_second', 0):,.0f} | "
                f"{row.get('note', 'one round; JSON artifact for corpus, EXPRESS artifact for input')} |"
            )
        else:
            add(
                f"| {name} | {row['status']} | — | — | — | — | {row.get('reason', '')} |"
            )
    add("")
    if receipt.get("budgets"):
        budgets = receipt["budgets"]
        add("## Regression budgets (`benchmarks/budgets.json`)")
        add("")
        add(f"gate: {'PASS' if budgets['ok'] else 'FAIL'} — {budgets['updated']}")
        add("")
        add("| metric | direction | limit | measured | headroom | result |")
        add("|---|---|---:|---:|---:|---|")
        for row in budgets["results"]:
            measured = row["measured"]
            measured_text = "missing" if measured is None else f"{measured:.4g}"
            limit = row["limit"]
            headroom = row["headroom"]
            headroom_text = "—" if headroom is None else f"{headroom * 100:.0f}%"
            add(
                f"| `{row['metric']}` | {row['direction']} | {limit:.4g} | "
                f"{measured_text} | {headroom_text} | {'PASS' if row['ok'] else 'FAIL'} |"
            )
        add("")
    add("## Reproduce")
    add("")
    add("```")
    add("python3 benchmarks/receipts/run.py --build")
    add("```")
    add("")
    add("Receipt JSON: `benchmarks/receipts/" + receipt["date"] + ".json`.")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--date", default=dt.date.today().isoformat())
    parser.add_argument("--fixtures-dir", default=str(FIXTURES_DIR))
    parser.add_argument("--budgets", default=str(ROOT / "benchmarks" / "budgets.json"))
    parser.add_argument("--out-json", default=None)
    parser.add_argument("--out-md", default=None)
    parser.add_argument("--parse-rounds", type=int, default=5)
    parser.add_argument("--load-legs", type=int, default=3)
    parser.add_argument("--recovery-rounds", type=int, default=2)
    parser.add_argument("--mask-rounds", type=int, default=5)
    parser.add_argument("--no-identity", action="store_true")
    parser.add_argument("--no-matrix", action="store_true")
    parser.add_argument("--full-recovery", action="store_true")
    parser.add_argument("--no-budget-check", action="store_true")
    parser.add_argument("--build", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()

    out_json = Path(args.out_json) if args.out_json else RECEIPTS_DIR / f"{args.date}.json"
    out_md = (
        Path(args.out_md)
        if args.out_md
        else ROOT / "benchmarks" / "published" / "results" / f"{args.date}-benchmark-receipts.md"
    )
    fixtures_dir = Path(args.fixtures_dir)
    manifest = verify_fixture_manifest(fixtures_dir)

    binaries = find_binaries()
    ensure_runner(binaries, build=args.build and not args.skip_build)
    runner = binaries["receipts"]
    load_bin = binaries["load"]

    json_artifact = ROOT / "benchmarks" / "published" / "json-artifact.json"
    json_corpus = ROOT / "benchmarks" / "published" / "corpora" / "json"
    traces_dir = ROOT / "benchmarks" / "published" / "corpora" / "traces"
    corrupted_dir = ROOT / "benchmarks" / "published" / "corpora" / "json-corrupted"
    express_artifact = fixtures_dir / "express_sized.artifact.json"
    express_input = fixtures_dir / "express_sized.input"
    express_half = fixtures_dir / "express_sized.half.input"
    state_artifact = fixtures_dir / "state_atoms.json"
    state_counter_input = fixtures_dir / "state_atoms.counter.input"
    state_stack_input = fixtures_dir / "state_atoms.stack.input"

    # Read engine version and host metadata.
    engine_version = "unknown"
    root_manifest = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', root_manifest, re.M)
    if match:
        engine_version = match.group(1)
    rustc_version = subprocess.run(
        ["rustc", "--version"], capture_output=True, text=True
    ).stdout.strip()
    try:
        commit = subprocess.run(
            ["git", "rev-parse", "HEAD"], capture_output=True, text=True, check=True, cwd=ROOT
        ).stdout.strip()
        status = subprocess.run(
            ["git", "status", "--porcelain"], capture_output=True, text=True, check=True, cwd=ROOT
        ).stdout.strip()
        worktree_clean = not status
    except Exception:
        commit = "unknown"
        worktree_clean = False

    # Fixture records (existing published fixtures + generated manifest).
    corpus_docs = sorted(json_corpus.glob("*.json"))
    corpus_token_map = {
        p.name: count_tokens(p.read_text(encoding="utf-8"), JSON_TOKEN_RE)
        for p in corpus_docs
    }
    corrupted_manifest = corrupted_dir / "manifest.json"
    corrupted_files = sorted(
        p for p in corrupted_dir.glob("*.json") if p.name != "manifest.json"
    )
    corrupted_aggregate = hashlib.sha256()
    for path in corrupted_files:
        corrupted_aggregate.update(
            f"{path.name}:{path.stat().st_size}:{sha256_file(path)}\n".encode()
        )
    corrupted_manifest_cases = json.loads(corrupted_manifest.read_text())["cases"]
    recovery_subset_sources = ["doc0.json", "doc2.json"]
    if args.full_recovery:
        recovery_cases = corrupted_manifest_cases
        recovery_subset_note = "full corrupted corpus"
    else:
        recovery_cases = [
            case
            for case in corrupted_manifest_cases
            if case["source"] in recovery_subset_sources
        ]
        recovery_subset_note = (
            "doc0 (13 KB) + doc2 (1.5 KB) cases — all classes and depths "
            "over two document sizes; use --full-recovery for all 60 cases"
        )
    corrupted_inputs_token_count = sum(
        count_tokens(
            (corrupted_dir / case["file"]).read_text(encoding="utf-8"), JSON_TOKEN_RE
        )
        for case in recovery_cases
    )
    fixtures_receipt = {
        "json_artifact": fixture_record(json_artifact),
        "express_sized": {
            "artifact": manifest["fixtures"]["express_sized"]["artifact"],
            "artifact_bytes": manifest["fixtures"]["express_sized"]["artifact_bytes"],
            "artifact_sha256": manifest["fixtures"]["express_sized"]["artifact_sha256"],
            "source": manifest["fixtures"]["express_sized"]["source"],
            "source_bytes": manifest["fixtures"]["express_sized"]["source_bytes"],
            "source_sha256": manifest["fixtures"]["express_sized"]["source_sha256"],
            "rules": manifest["fixtures"]["express_sized"]["rules"],
            "atoms": manifest["fixtures"]["express_sized"]["atoms"],
            "input": manifest["fixtures"]["express_sized"]["input"],
            "input_bytes": manifest["fixtures"]["express_sized"]["input_bytes"],
            "input_sha256": manifest["fixtures"]["express_sized"]["input_sha256"],
            "half_input_bytes": manifest["fixtures"]["express_sized"]["half_input_bytes"],
            "half_input_sha256": manifest["fixtures"]["express_sized"]["half_input_sha256"],
        },
        "state_atoms": {
            "artifact": manifest["fixtures"]["state_atoms"]["artifact"],
            "artifact_bytes": manifest["fixtures"]["state_atoms"]["artifact_bytes"],
            "artifact_sha256": manifest["fixtures"]["state_atoms"]["artifact_sha256"],
            "entries": manifest["fixtures"]["state_atoms"]["entries"],
        },
        "json_corpus": {
            "documents": {
                p.name: {"bytes": p.stat().st_size, "sha256": sha256_file(p)}
                for p in corpus_docs
            },
            "bytes": sum(p.stat().st_size for p in corpus_docs),
            "tokens": sum(corpus_token_map.values()),
        },
        "corrupted_json_corpus": {
            "manifest_bytes": corrupted_manifest.stat().st_size,
            "manifest_sha256": sha256_file(corrupted_manifest),
            "cases": len(corrupted_files),
            "recovery_subset_cases": len(recovery_cases),
            "recovery_subset_sources": (
                sorted({case["source"] for case in recovery_cases})
                if not args.full_recovery
                else None
            ),
            "recovery_subset_note": recovery_subset_note,
            "aggregate_sha256": corrupted_aggregate.hexdigest(),
            "bytes": sum(p.stat().st_size for p in corrupted_files),
        },
        "targets": {
            "doc0": fixture_record(json_corpus / "doc0.json"),
            "doc0_trace": fixture_record(traces_dir / "doc0-trace.json"),
            "doc3": fixture_record(json_corpus / "doc3.json"),
            "doc3_trace": fixture_record(traces_dir / "doc3-trace.json"),
        },
    }

    with tempfile.TemporaryDirectory(prefix="parsanol-receipts-") as tmp:
        tmpdir = Path(tmp)
        # Pack the JSON artifacts into the .pargc carrier (deterministic).
        packed_json = tmpdir / "json-artifact.pargc"
        packed_express = tmpdir / "express_sized.pargc"
        pack_json_info = run_json_command(
            [str(runner), "pack", str(json_artifact), str(packed_json)]
        )
        pack_express_info = run_json_command(
            [str(runner), "pack", str(express_artifact), str(packed_express)]
        )

        # ---- Load lane ----------------------------------------------------
        load_targets = [
            {
                "name": "json_artifact",
                "format": "json",
                "path": str(json_artifact),
                "display": "benchmarks/published/json-artifact.json",
                "bytes": json_artifact.stat().st_size,
                "sha256": sha256_file(json_artifact),
            },
            {
                "name": "json_artifact",
                "format": "pargc",
                "path": str(packed_json),
                "display": "generated .pargc of benchmarks/published/json-artifact.json",
                "bytes": packed_json.stat().st_size,
                "sha256": sha256_file(packed_json),
            },
            {
                "name": "express_sized",
                "format": "json",
                "path": str(express_artifact),
                "display": "benchmarks/receipts/fixtures/express_sized.artifact.json",
                "bytes": express_artifact.stat().st_size,
                "sha256": sha256_file(express_artifact),
            },
            {
                "name": "express_sized",
                "format": "pargc",
                "path": str(packed_express),
                "display": "generated .pargc of express_sized.artifact.json",
                "bytes": packed_express.stat().st_size,
                "sha256": sha256_file(packed_express),
            },
        ]
        load_receipt = load_samples(load_bin, load_targets, args.load_legs)

        # ---- Parse lanes --------------------------------------------------
        corpus_result = run_json_command(
            [
                str(runner),
                "parse-corpus",
                str(json_artifact),
                "main",
                str(json_corpus),
                str(args.parse_rounds),
                "vm",
            ]
        )
        for doc in corpus_result["documents"]:
            doc["tokens"] = corpus_token_map.get(doc["name"], 0)
        json_corpus_receipt = parse_summary(
            corpus_result, sum(d["tokens"] for d in corpus_result["documents"])
        )

        # The interpreter lane: static grammars compile to the VM program
        # at the 8 KiB threshold (rs#1081's compiled front door), so the
        # lane runs at the VM's speed on the corpus and walks only the
        # sub-threshold document.
        corpus_walker_result = run_json_command(
            [
                str(runner),
                "parse-corpus",
                str(json_artifact),
                "main",
                str(json_corpus),
                str(args.parse_rounds),
                "walker",
            ]
        )
        for doc in corpus_walker_result["documents"]:
            doc["tokens"] = corpus_token_map.get(doc["name"], 0)
        json_corpus_walker_receipt = parse_summary(
            corpus_walker_result,
            sum(d["tokens"] for d in corpus_walker_result["documents"]),
        )

        express_full_raw = run_json_command(
            [
                str(runner),
                "parse-file",
                str(express_artifact),
                "main",
                str(express_input),
                str(args.parse_rounds),
                "vm",
            ]
        )
        express_full = parse_summary(
            express_full_raw,
            count_tokens(express_input.read_text(encoding="utf-8"), WORD_TOKEN_RE),
        )
        express_half_raw = run_json_command(
            [
                str(runner),
                "parse-file",
                str(express_artifact),
                "main",
                str(express_half),
                str(args.parse_rounds),
                "vm",
            ]
        )
        express_half = parse_summary(
            express_half_raw,
            count_tokens(express_half.read_text(encoding="utf-8"), WORD_TOKEN_RE),
        )
        linearity = {
            "express_parse_full_over_half_ratio": (
                express_full["total_ns"] / express_half["total_ns"]
                if express_half["total_ns"]
                else 0.0
            ),
            "express_bytes_ratio": (
                express_full["total_bytes"] / express_half["total_bytes"]
                if express_half["total_bytes"]
                else 0.0
            ),
            "express_parse_us_per_byte_ratio": (
                (express_full["us_per_byte"] / express_half["us_per_byte"])
                if express_half["us_per_byte"]
                else 0.0
            ),
        }

        state_meta = manifest["fixtures"]["state_atoms"]["entries"]
        state_entries = {}
        for entry_name, input_path in (
            ("counter", state_counter_input),
            ("stack", state_stack_input),
        ):
            raw = run_json_command(
                [
                    str(runner),
                    "parse-file",
                    str(state_artifact),
                    entry_name,
                    str(input_path),
                    str(args.parse_rounds),
                    "walker",
                ]
            )
            parsed = parse_summary(
                raw,
                count_tokens(input_path.read_text(encoding="utf-8"), WORD_TOKEN_RE),
            )
            parsed["atoms"] = state_meta[entry_name]["atoms"]
            state_entries[entry_name] = parsed
        state_receipt = {
            "artifact": "benchmarks/receipts/fixtures/state_atoms.json",
            "artifact_bytes": state_artifact.stat().st_size,
            "artifact_sha256": sha256_file(state_artifact),
            "entries": state_entries,
        }

        # ---- Incremental lane ---------------------------------------------
        incremental_receipt = {}
        for trace_name, source_name in (("doc0", "doc0"), ("doc3", "doc3")):
            inc = run_json_command(
                [
                    str(runner),
                    "incremental",
                    str(json_artifact),
                    str(traces_dir / f"{trace_name}-trace.json"),
                    str(json_corpus / f"{source_name}.json"),
                    "0" if args.no_identity else "1",
                ],
                timeout=600,
            )
            inc["p50_us"] = inc["p50_ns"] / 1000.0
            inc["p95_us"] = inc["p95_ns"] / 1000.0
            inc["max_us"] = inc["max_ns"] / 1000.0
            inc["cpu_p50_us"] = inc["cpu_p50_ns"] / 1000.0
            inc["cpu_p95_us"] = inc["cpu_p95_ns"] / 1000.0
            inc["fresh_p50_us"] = inc["fresh_p50_ns"] / 1000.0
            inc["fastpath_pct"] = (
                inc["fastpath_steps"] * 100.0 / inc["steps"] if inc["steps"] else 0.0
            )
            incremental_receipt[trace_name] = inc

        # ---- Recovery lane ------------------------------------------------
        recovery_manifest_path = tmpdir / "recovery-manifest.json"
        recovery_manifest_path.write_text(json.dumps({"cases": recovery_cases}))
        recovery_raw = run_json_command(
            [
                str(runner),
                "recovery",
                str(json_artifact),
                str(corrupted_dir),
                str(recovery_manifest_path),
                str(args.recovery_rounds),
            ],
            timeout=600,
        )
        suffix_coverages = []
        diag_distances = []
        ok_cases = 0
        reported_error_cases = 0
        for row in recovery_raw["cases"]:
            site = row.get("corruption_site")
            if row["ok"]:
                ok_cases += 1
                covered = row["bytes"]
            else:
                covered = row["covered"]
            row["coverage"] = None
            row["diag_distance"] = None
            if row["class"] != "truncate" and site is not None:
                suffix = row["bytes"] - site
                if suffix > 0:
                    coverage = min(max(covered - site, 0) / suffix, 1.0)
                    row["coverage"] = coverage
                    suffix_coverages.append(coverage)
            if (
                not row["ok"]
                and row["first_error"] is not None
                and site is not None
            ):
                reported_error_cases += 1
                distance = abs(row["first_error"] - site)
                row["diag_distance"] = distance
                diag_distances.append(distance)
        total_ns = recovery_raw.get("total_cpu_ns", recovery_raw.get("total_ns", 0))
        total_wall_ns = recovery_raw.get("total_wall_ns", total_ns)
        total_bytes = recovery_raw["total_bytes"]
        recovery_receipt = {
            **recovery_raw,
            "total_ns": total_ns,
            "total_cpu_ns": total_ns,
            "total_wall_ns": total_wall_ns,
            "ok_cases": ok_cases,
            "suffix_coverage_mean": (
                sum(suffix_coverages) / len(suffix_coverages)
                if suffix_coverages
                else 0.0
            ),
            "diag_distance_mean_bytes": (
                sum(diag_distances) / len(diag_distances)
                if diag_distances
                else 0.0
            ),
            "reported_error_cases": reported_error_cases,
            "bytes_per_second": total_bytes * 1e9 / total_ns if total_ns else 0.0,
            "tokens_per_second": (
                corrupted_inputs_token_count * 1e9 / total_ns if total_ns else 0.0
            ),
            "wall_bytes_per_second": (
                total_bytes * 1e9 / total_wall_ns if total_wall_ns else 0.0
            ),
            "peak_rss_mb": recovery_raw.get("maxrss_kb", 0) / 1024.0,
        }

        # ---- Constrained-decoding mask lane (rs#1079) ---------------------
        mask_raw = run_json_command(
            [
                str(runner),
                "mask",
                str(json_artifact),
                "main",
                "32768",
                "28",
                str(args.mask_rounds),
            ],
            timeout=600,
        )
        mask_receipt = {
            **mask_raw,
            "cpu_us_per_token": mask_raw["cpu_ns_per_token_min"] / 1000.0,
            "wall_us_per_token_median": mask_raw["wall_ns_per_token_median"] / 1000.0,
        }

        # ---- Per-engine matrix --------------------------------------------
        matrix_receipt = {"rust": {}}
        if not args.no_matrix:
            # build a minimal placeholder; run_matrix expects the dict keys below
            partial = {
                "parse": {
                    "json_corpus": json_corpus_receipt,
                    "express_sized": {"full": express_full, "half": express_half},
                },
                "load": {"json_artifact.json": load_receipt["json_artifact.json"]},
            }
            matrix_receipt = run_matrix(
                ROOT,
                engine_version,
                partial,
                json_artifact,
                express_artifact,
                json_corpus,
                express_input,
            )
        else:
            matrix_receipt = {
                "rust": {
                    "status": "ok",
                    "runtime": "rust",
                    "version": engine_version,
                    "load_json_ms": load_receipt["json_artifact.json"]["cpu_ms_min"],
                    "json_tokens_per_second": json_corpus_receipt["tokens_per_second"],
                    "express_tokens_per_second": express_full["tokens_per_second"],
                }
            }

    receipt = {
        "schema": "parsanol-bench-receipt/v1",
        "issue": "parsanol/parsanol-rs#1011",
        "date": args.date,
        "generated_at": dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat(),
        "engine_version": engine_version,
        "commit": commit,
        "worktree_clean": worktree_clean,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpus": os.cpu_count(),
            "rustc": rustc_version,
            "python": platform.python_version(),
        },
        "methodology": {
            "parse_rounds": args.parse_rounds,
            "load_legs": args.load_legs,
            "recovery_rounds": args.recovery_rounds,
            "identity_check": not args.no_identity,
            "load_metric": "process CPU (getrusage), min over rotated fresh-subprocess legs; wall + peak RSS + cold-start allocation count/bytes recorded",
            "parse_metric": "process CPU (getrusage) min-of-rounds per document; total is the sum of per-document minima; wall min also recorded",
            "token_definition": "JSON lexical tokens (strings/numbers/literals/punctuation) for JSON lanes; lexical words/literals/punctuation for the EXPRESS and state fixtures",
        },
        "fixtures": fixtures_receipt,
        "packed": {"json_artifact": pack_json_info, "express_sized": pack_express_info},
        "load": load_receipt,
        "parse": {
            "json_corpus": json_corpus_receipt,
            "json_corpus_walker": json_corpus_walker_receipt,
            "express_sized": {"full": express_full, "half": express_half},
        },
        "state_atoms": state_receipt,
        "linearity": linearity,
        "incremental": incremental_receipt,
        "recovery": {"corrupted_json": recovery_receipt},
        "constrained": {"mask_32k": mask_receipt},
        "matrix": matrix_receipt,
    }

    metrics = {
        "load.json_artifact.json.ms_per_kb": load_receipt["json_artifact.json"]["ms_per_kb"],
        "load.json_artifact.pargc.ms_per_kb": load_receipt["json_artifact.pargc"]["ms_per_kb"],
        "load.express_sized.json.ms_per_kb": load_receipt["express_sized.json"]["ms_per_kb"],
        "load.express_sized.pargc.ms_per_kb": load_receipt["express_sized.pargc"]["ms_per_kb"],
        "load.json_artifact.json.peak_rss_mb": load_receipt["json_artifact.json"]["peak_rss_mb_median"],
        "load.express_sized.pargc.peak_rss_mb": load_receipt["express_sized.pargc"]["peak_rss_mb_median"],
        "parse.json_corpus.vm.tokens_per_second": json_corpus_receipt["tokens_per_second"],
        "parse.json_corpus.vm.peak_rss_mb": json_corpus_receipt["peak_rss_mb"],
        "parse.json_corpus.walker.tokens_per_second": json_corpus_walker_receipt["tokens_per_second"],
        "parse.json_corpus.walker.peak_rss_mb": json_corpus_walker_receipt["peak_rss_mb"],
        "parse.express_sized.vm.tokens_per_second": express_full["tokens_per_second"],
        "parse.express_sized.vm.peak_rss_mb": express_full["peak_rss_mb"],
        "parse.state_atoms.counter.walker.tokens_per_second": state_entries["counter"]["tokens_per_second"],
        "parse.state_atoms.stack.walker.tokens_per_second": state_entries["stack"]["tokens_per_second"],
        "linearity.express_parse_full_over_half_ratio": linearity["express_parse_full_over_half_ratio"],
        "linearity.express_parse_us_per_byte_ratio": linearity["express_parse_us_per_byte_ratio"],
        "incremental.doc0.p50_us": incremental_receipt["doc0"]["p50_us"],
        "incremental.doc0.p95_us": incremental_receipt["doc0"]["p95_us"],
        "incremental.doc0.cpu_p50_us": incremental_receipt["doc0"]["cpu_p50_us"],
        "incremental.doc0.cpu_p95_us": incremental_receipt["doc0"]["cpu_p95_us"],
        "incremental.doc0.identity_failures": incremental_receipt["doc0"]["identity_failures"],
        "incremental.doc3.p50_us": incremental_receipt["doc3"]["p50_us"],
        "incremental.doc3.p95_us": incremental_receipt["doc3"]["p95_us"],
        "incremental.doc3.cpu_p50_us": incremental_receipt["doc3"]["cpu_p50_us"],
        "incremental.doc3.cpu_p95_us": incremental_receipt["doc3"]["cpu_p95_us"],
        "incremental.doc3.identity_failures": incremental_receipt["doc3"]["identity_failures"],
        "recovery.corrupted_json.suffix_coverage_mean": recovery_receipt["suffix_coverage_mean"],
        "recovery.corrupted_json.diag_distance_mean_bytes": recovery_receipt["diag_distance_mean_bytes"],
        "recovery.corrupted_json.bytes_per_second": recovery_receipt["bytes_per_second"],
        "recovery.corrupted_json.tokens_per_second": recovery_receipt["tokens_per_second"],
        "constrained.mask_32k.cpu_us_per_token": mask_receipt["cpu_us_per_token"],
        "constrained.mask_32k.wall_us_per_token_median": mask_receipt["wall_us_per_token_median"],
    }
    receipt["metrics"] = metrics

    budgets_path = Path(args.budgets)
    budget_result = None
    if not args.no_budget_check and budgets_path.is_file():
        budgets = json.loads(budgets_path.read_text())
        budget_result = evaluate_budgets(budgets, metrics)
        receipt["budgets"] = budget_result
    elif not args.no_budget_check:
        print(f"warning: no budgets file at {budgets_path}", file=sys.stderr)

    out_json.parent.mkdir(parents=True, exist_ok=True)
    out_json.write_text(json.dumps(receipt, indent=2) + "\n")
    out_md.parent.mkdir(parents=True, exist_ok=True)
    out_md.write_text(render_markdown(receipt))
    print(f"wrote {out_json}")
    print(f"wrote {out_md}")

    if budget_result is not None:
        print("\nBudget gate:")
        failed = 0
        for row in budget_result["results"]:
            measured = row["measured"]
            print(
                f"  {'PASS' if row['ok'] else 'FAIL'} {row['metric']}: "
                f"measured={measured} {row['direction']}={row['limit']}"
            )
            if not row["ok"]:
                failed += 1
        if failed:
            print(f"\n{failed} budget regression(s) — FAIL", file=sys.stderr)
            return 1
        print("all budgets pass")
    return 0


if __name__ == "__main__":
    sys.exit(main())
