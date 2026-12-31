#!/usr/bin/env python3
"""Drive the in-crate concurrency probes (rs#1230, SOTA-2028/6-4).

Runs the ignored `perf_mask_concurrency` / `perf_mask_open_concurrency`
probes of `parsanol/src/constrain.rs` against a built release test
binary over the host-state matrix: vocab x threads x rounds (the probes'
own env knobs, one process per leg), interleaved by round so host-load
drift lands on every worker count. Prints a table and writes the leg
list as JSON with `--json-out`.

Probe knobs (env): PARG1230_VOCAB, PARG1230_THREADS, PARG1230_SESSIONS,
PARG1230_PASSES, PARG1230_STEPS; the open probe adds PARG1230_OPENS and
PARG1230_MODE (binding | shared).

Example:

  CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \\
    cargo test -p parsanol --lib --release --no-run
  python3 benchmarks/published/mask_engine_concurrency.py \\
      --binary target/release/deps/parsanol-<hash> \\
      --vocab-size 32768,131072 --threads 1,2,4,8 --sessions 8 \\
      --passes 200 --rounds 3 --json-out <scratch>/engine-concurrency.json
"""
from __future__ import annotations

import argparse
import json
import os
import resource
import subprocess
import sys
import time
from pathlib import Path


def int_list(text: str) -> list[int]:
    return [int(part) for part in text.split(",") if part]


def find_binary(path: str | None) -> str:
    """The newest parsanol test binary in target/release/deps."""
    if path:
        return path
    deps = Path(__file__).resolve().parents[2] / "target" / "release" / "deps"
    candidates = [
        p
        for p in deps.glob("parsanol-*")
        if p.is_file() and os.access(p, os.X_OK) and p.suffix == ""
    ]
    if not candidates:
        raise SystemExit(f"no parsanol test binary under {deps} (build it first)")
    return str(max(candidates, key=lambda p: p.stat().st_mtime))


def child_cpu() -> float:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def loadav() -> list[float]:
    return [round(value, 2) for value in os.getloadavg()]


def us(dist_ns: dict) -> dict[str, float]:
    return {key: value / 1e3 for key, value in dist_ns.items()}


def run_leg(binary: str, test: str, env_extra: dict[str, str]) -> dict:
    env = dict(os.environ)
    env.update(env_extra)
    load_before = loadav()
    cpu_before = child_cpu()
    t0 = time.perf_counter()
    proc = subprocess.run(
        [binary, test, "--ignored", "--nocapture"],
        env=env,
        capture_output=True,
        text=True,
        timeout=7200,
    )
    wall_s = time.perf_counter() - t0
    cpu_s = child_cpu() - cpu_before
    load_after = loadav()
    if proc.returncode != 0:
        raise SystemExit(
            f"{test} failed rc={proc.returncode}\n{proc.stdout[-2000:]}\n{proc.stderr[-2000:]}"
        )
    payload = None
    for line in proc.stdout.splitlines():
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            payload = json.loads(line)
    if payload is None:
        raise SystemExit(f"{test}: no JSON line in output\n{proc.stdout[-2000:]}")
    return {
        "payload": payload,
        "process_wall_s": wall_s,
        "process_cpu_s": cpu_s,
        "load_before": load_before,
        "load_after": load_after,
    }


def step_leg(
    binary: str,
    vocab: int,
    threads: int,
    sessions: int,
    passes: int,
    steps: int,
    rounds: int,
    round_index: int,
) -> dict:
    raw = run_leg(
        binary,
        "perf_mask_concurrency",
        {
            "PARG1230_VOCAB": str(vocab),
            "PARG1230_THREADS": str(threads),
            "PARG1230_SESSIONS": str(sessions),
            "PARG1230_PASSES": str(passes),
            "PARG1230_STEPS": str(steps),
        },
    )
    payload = raw["payload"]
    wall_s = payload["wall_ms"] / 1e3
    calls = payload["advance_calls"] + payload["rewind_calls"]
    out = {
        "engine": "parsanol-engine",
        "mode": "step",
        "vocab_size": vocab,
        "threads": threads,
        "sessions": sessions,
        "passes": passes,
        "steps": steps,
        "round": round_index + 1,
        "rounds": rounds,
        "advance_calls": payload["advance_calls"],
        "rewind_calls": payload["rewind_calls"],
        "mask_calls": calls,
        "wall_s": wall_s,
        "masks_per_s": payload["masks_per_s"],
        "advance_us": us(payload["advance_ns"]),
        "rewind_us": us(payload["rewind_ns"]),
        "load_before": raw["load_before"],
        "load_after": raw["load_after"],
    }
    return out


def open_leg(
    binary: str,
    vocab: int,
    threads: int,
    opens: int,
    mode: str,
    rounds: int,
    round_index: int,
) -> dict:
    raw = run_leg(
        binary,
        "perf_mask_open_concurrency",
        {
            "PARG1230_VOCAB": str(vocab),
            "PARG1230_THREADS": str(threads),
            "PARG1230_OPENS": str(opens),
            "PARG1230_MODE": mode,
        },
    )
    payload = raw["payload"]
    out = {
        "engine": "parsanol-engine",
        "mode": f"open-{mode}",
        "vocab_size": vocab,
        "threads": threads,
        "opens_per_worker": opens,
        "opens": payload["opens"],
        "round": round_index + 1,
        "rounds": rounds,
        "wall_s": payload["wall_ms"] / 1e3,
        "opens_per_s": payload["opens_per_s"],
        "per_open_ms": payload["per_open_ms"],
        "load_before": raw["load_before"],
        "load_after": raw["load_after"],
    }
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default=None)
    parser.add_argument("--vocab-size", default="32768,131072")
    parser.add_argument("--threads", default="1,2,4,8")
    parser.add_argument("--sessions", type=int, default=8)
    parser.add_argument("--passes", type=int, default=200)
    parser.add_argument("--steps", type=int, default=28)
    parser.add_argument("--opens", type=int, default=4)
    parser.add_argument("--open-modes", default="binding,shared")
    parser.add_argument("--mode", default="step,open")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--json-out", default=None)
    args = parser.parse_args()

    binary = find_binary(args.binary)
    vocabs = int_list(args.vocab_size)
    threads_list = int_list(args.threads)
    modes = [part for part in args.mode.split(",") if part]
    open_modes = [part for part in args.open_modes.split(",") if part]
    legs: list[dict] = []
    for round_index in range(args.rounds):
        for vocab in vocabs:
            if "step" in modes:
                for threads in threads_list:
                    leg = step_leg(
                        binary,
                        vocab,
                        threads,
                        args.sessions,
                        args.passes,
                        args.steps,
                        args.rounds,
                        round_index,
                    )
                    legs.append(leg)
                    lat = leg["advance_us"]
                    print(
                        f"parsanol-engine vocab={vocab} mode=step W={threads} "
                        f"N={args.sessions} masks/s={leg['masks_per_s']:.0f} "
                        f"calls={leg['mask_calls']} adv med={lat['median']:.3f}us "
                        f"p99={lat['p99']:.2f}us load={leg['load_before']}->{leg['load_after']}",
                        flush=True,
                    )
            if "open" in modes:
                for open_mode in open_modes:
                    for threads in threads_list:
                        leg = open_leg(
                            binary,
                            vocab,
                            threads,
                            args.opens,
                            open_mode,
                            args.rounds,
                            round_index,
                        )
                        legs.append(leg)
                        print(
                            f"parsanol-engine vocab={vocab} mode=open-{open_mode} "
                            f"W={threads} opens={leg['opens']} "
                            f"opens/s={leg['opens_per_s']:.1f} "
                            f"per-open={leg['per_open_ms']:.2f}ms "
                            f"load={leg['load_before']}->{leg['load_after']}",
                            flush=True,
                        )
    if args.json_out:
        with open(args.json_out, "w", encoding="utf-8") as handle:
            json.dump(legs, handle, indent=2)
            handle.write("\n")
        print(f"results -> {args.json_out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
