#!/usr/bin/env python3
"""Runtime grammar evolution benchmark (rs#1231): first-seen update latency.

Scenario: an agentic JSON tool call is under way (`{"tool": ..., "args":
{...}}`) and the tool schema changes mid-generation — a new tool arrives and
an args field is added. Schema versions `v00` .. `v15` are the committed
artifacts under `schema-update/` (built by
`parsanol/examples/schema_update_artifacts.rs`). A live mask session on
version k is re-targeted to version k+1 over its committed prefix
(`parsanol._ffi.mask_update`), and the next mask at that prefix must be
available at once — byte-identical to a fresh `mask_open(version k+1)` plus a
replay of the committed prefix.

Two committed-prefix scenarios:

  trajectory — the committed prefix grows along a tool call every schema
               version accepts (`{"tool": "search", "args": {"query":
               "weather report", "limit": 5}}`), split into K update points.
  tool       — the committed prefix is the tool-value opener `{"tool": "`;
               the update's mask must gain the added tool's literal-completion
               token (`alpha"` .. `papa"`) on every version (a positive
               content assertion).

Metrics: the update call's wall and calling-thread CPU time per update, p50
and p95 over K updates (per leg and pooled). The reopen path the published
binding without an update API takes (`mask_free` + `mask_open(new)` +
`mask_step(prefix)`) is measured in the same session as the comparison.

Comparison columns (published, GramDelta, arXiv:2611.32807): first-seen
grammar-update p50 42–53 ms for llguidance, 360–560 ms for xgrammar, and
GramDelta's own 3.1–3.9 ms.

    python3 schema_update_bench.py --vocab-size 32768 --legs 5
    python3 schema_update_bench.py --vocab-size 131072 --legs 5
"""
import argparse
import json
import os
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SCHEMA_DIR = os.path.join(HERE, "schema-update")
UPDATES = 15  # v00 -> v01 -> ... -> v15
ADDED_TOOLS = [
    "alpha", "beta", "delta", "echo", "foxtrot", "gamma", "hotel", "india",
    "juliet", "kilo", "lima", "mike", "november", "oscar", "papa",
]
BASE_TOOLS = ["search", "weather", "calc"]
# The literal-completion tokens the mask admits at an open quoted literal
# (the opening quote is consumed: the grammar matches the literal plus its
# closing quote as one terminal, so the completion token is what crosses
# the committed boundary).
TOOL_TOKENS = ["tool\"", "args\"", "query\"", "limit\""] + [
    f"{name}\"" for name in BASE_TOOLS + ADDED_TOOLS
]
TRAJECTORY = '{"tool": "search", "args": {"query": "weather report", "limit": 5}}'
# The 15 committed prefixes of the `trajectory` scenario, growing along
# TRAJECTORY at positions the vocabulary's mask admits a token at (never
# mid-literal, where the grammar matches the literal atomically).
TRAJECTORY_PREFIXES = [
    "{",
    '{"tool": ',
    '{"tool": "',
    '{"tool": "search',
    '{"tool": "search"',
    '{"tool": "search", ',
    '{"tool": "search", "',
    '{"tool": "search", "args"',
    '{"tool": "search", "args": ',
    '{"tool": "search", "args": {',
    '{"tool": "search", "args": {"',
    '{"tool": "search", "args": {"query": "',
    '{"tool": "search", "args": {"query": "weather ',
    '{"tool": "search", "args": {"query": "weather report"',
    '{"tool": "search", "args": {"query": "weather report", ',
]
TOOL_PREFIX = '{"tool": "'
ENTRY = "main"

# GramDelta (arXiv:2611.32807) published first-seen update p50 baselines, ms.
GRAMDELTA = {"llguidance": (42.0, 53.0), "xgrammar": (360.0, 560.0), "gramdelta": (3.1, 3.9)}


def build_vocab(size: int):
    """The official constrained_decode_bench vocabulary shape: all 256
    single-byte tokens plus distinct `zzNNNNNN` fillers to `size`, with the
    tool-schema literal-completion tokens in place of some fillers."""
    chars = [chr(b) for b in range(256)]
    fillers = [f"zz{i:06d}" for i in range(size - len(chars) - len(TOOL_TOKENS))]
    return chars + TOOL_TOKENS + fillers


def artifact_path(version: int) -> str:
    return os.path.join(SCHEMA_DIR, f"tool_v{version:02d}.json")


def load_artifacts():
    return [open(artifact_path(v)).read() for v in range(UPDATES + 1)]


def parse_bits(wire: bytes, token_id: int) -> bool:
    return (wire[token_id // 8] >> (token_id % 8)) & 1 == 1


def percentile(samples, pct):
    """Nearest-rank percentile."""
    ordered = sorted(samples)
    rank = max(1, int(-(-pct * len(ordered) // 100)))
    return ordered[min(rank, len(ordered)) - 1]


def check_fresh(ffi, ctx, artifacts, version, prefix, vocab, got, what):
    """The positive content assertion: the update's mask equals a fresh
    mask_open(version) replayed to the committed prefix, byte for byte."""
    fresh = ffi.mask_open(artifacts[version], ENTRY, vocab, context=ctx)
    try:
        want = ffi.mask_step(fresh, prefix, context=ctx)
    finally:
        ffi.mask_free(fresh, context=ctx)
    if got != want:
        raise SystemExit(
            f"{what}: update mask differs from fresh open+replay at version {version} "
            f"prefix {prefix!r} ({sum(1 for a, b in zip(got, want) if a != b)} bytes differ)"
        )
    if not any(got):
        raise SystemExit(f"{what}: update mask allows nothing at {prefix!r}")


def run_trajectory(ffi, ctx, artifacts, vocab, leg, check):
    """Committed prefix grows along TRAJECTORY_PREFIXES; update to
    v01..v15 at each of the 15 committed prefixes."""
    assert len(TRAJECTORY_PREFIXES) == UPDATES
    for prefix in TRAJECTORY_PREFIXES:
        if prefix != TRAJECTORY[: len(prefix)]:
            raise SystemExit(f"prefix {prefix!r} is not a prefix of TRAJECTORY")
    updates = []
    handle = ffi.mask_open(artifacts[0], ENTRY, vocab, context=ctx)
    try:
        prefix = ""
        for version, target in enumerate(TRAJECTORY_PREFIXES, start=1):
            while len(prefix) < len(target):
                ch = target[len(prefix)]
                ffi.mask_advance(handle, ch, context=ctx)
                prefix += ch
            t0_wall = time.perf_counter_ns()
            t0_cpu = time.thread_time_ns()
            got = ffi.mask_update(handle, artifacts[version], ENTRY, context=ctx)
            cpu_ns = time.thread_time_ns() - t0_cpu
            wall_ns = time.perf_counter_ns() - t0_wall
            if not any(got):
                raise SystemExit(
                    f"leg {leg} v{version:02d}: update mask allows nothing at {prefix!r}"
                )
            if check:
                check_fresh(ffi, ctx, artifacts, version, prefix, vocab, got,
                            f"leg {leg} v{version:02d}")
            updates.append({"version": version, "prefix_len": len(prefix),
                            "cpu_ns": cpu_ns, "wall_ns": wall_ns})
    finally:
        ffi.mask_free(handle, context=ctx)
    return updates


def run_tool(ffi, ctx, artifacts, vocab, leg, check):
    """The committed prefix is the tool-value opener; each update's mask
    must gain the added tool's literal-completion token."""
    token_ids = {text: i for i, text in vocab}
    updates = []
    handle = ffi.mask_open(artifacts[0], ENTRY, vocab, context=ctx)
    try:
        prev_mask = ffi.mask_step(handle, TOOL_PREFIX, context=ctx)
        for version in range(1, UPDATES + 1):
            t0_wall = time.perf_counter_ns()
            t0_cpu = time.thread_time_ns()
            got = ffi.mask_update(handle, artifacts[version], ENTRY, context=ctx)
            cpu_ns = time.thread_time_ns() - t0_cpu
            wall_ns = time.perf_counter_ns() - t0_wall
            token_id = token_ids[f"{ADDED_TOOLS[version - 1]}\""]
            if parse_bits(prev_mask, token_id):
                raise SystemExit(f"leg {leg}: v{version:02d} already allowed the new tool")
            if not parse_bits(got, token_id):
                raise SystemExit(
                    f"leg {leg}: update to v{version:02d} did not allow {ADDED_TOOLS[version - 1]!r}"
                )
            if not any(got):
                raise SystemExit(f"leg {leg}: update to v{version:02d} allows nothing")
            if check:
                check_fresh(ffi, ctx, artifacts, version, TOOL_PREFIX, vocab, got,
                            f"leg {leg} v{version:02d}")
            prev_mask = got
            updates.append({"version": version, "prefix_len": len(TOOL_PREFIX),
                            "cpu_ns": cpu_ns, "wall_ns": wall_ns})
    finally:
        ffi.mask_free(handle, context=ctx)
    return updates


def run_reopen(ffi, ctx, artifacts, vocab, leg):
    """The published binding's path without an update API: free the session,
    open version k+1, step the committed prefix — timed as one update."""
    samples = []
    handle = ffi.mask_open(artifacts[0], ENTRY, vocab, context=ctx)
    prefix = TRAJECTORY[: max(1, 2 * (len(TRAJECTORY) - 1) // UPDATES)]
    try:
        ffi.mask_step(handle, prefix, context=ctx)
        for version in range(1, UPDATES + 1):
            t0_wall = time.perf_counter_ns()
            t0_cpu = time.thread_time_ns()
            ffi.mask_free(handle, context=ctx)
            handle = ffi.mask_open(artifacts[version], ENTRY, vocab, context=ctx)
            out = ffi.mask_step(handle, prefix, context=ctx)
            cpu_ns = time.thread_time_ns() - t0_cpu
            wall_ns = time.perf_counter_ns() - t0_wall
            if not any(out):
                raise SystemExit(f"reopen leg {leg} v{version:02d}: empty mask")
            samples.append({"version": version, "prefix_len": len(prefix),
                            "cpu_ns": cpu_ns, "wall_ns": wall_ns})
    finally:
        ffi.mask_free(handle, context=ctx)
    return samples


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--vocab-size", type=int, default=32768)
    ap.add_argument("--legs", type=int, default=5)
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--reopen", action="store_true",
                    help="also measure the reopen baseline on the ctypes path")
    args = ap.parse_args()

    from parsanol import _ffi

    ctx = None
    try:
        import parsanol

        ctx = parsanol.NativeContext()
    except Exception:  # pragma: no cover - pure ctypes path
        pass
    has_update = getattr(_ffi, "mask_update", None) is not None
    # The reopen baseline opens with the vocabulary list: honest only on the
    # compiled binding (the ctypes path re-encodes the list as a JSON wire).
    native = getattr(_ffi, "_native", None) is not None

    vocab = build_vocab(args.vocab_size)
    vocab_pairs = [(i, tok) for i, tok in enumerate(vocab)]
    artifacts = load_artifacts()
    load_avg = os.getloadavg()

    report = {
        "vocab_size": args.vocab_size,
        "updates": UPDATES,
        "legs": args.legs,
        "load_avg": list(load_avg),
        "has_mask_update": has_update,
        "binding": "native" if native else "ctypes",
        "python": __import__("sys").version.split()[0],
        "scenarios": {},
    }

    for scenario in ("trajectory", "tool"):
        if not has_update:
            break
        run = run_trajectory if scenario == "trajectory" else run_tool
        per_leg = []
        pooled_cpu, pooled_wall = [], []
        for leg in range(args.legs):
            # The fresh open + replay differential runs on the first leg;
            # every leg still asserts the mask is non-empty and (tool)
            # gains the new tool.
            samples = run(_ffi, ctx, artifacts, vocab_pairs, leg, leg == 0)
            per_leg.append({
                "cpu_p50_ms": percentile([s["cpu_ns"] for s in samples], 50) / 1e6,
                "cpu_p95_ms": percentile([s["cpu_ns"] for s in samples], 95) / 1e6,
                "wall_p50_ms": percentile([s["wall_ns"] for s in samples], 50) / 1e6,
                "wall_p95_ms": percentile([s["wall_ns"] for s in samples], 95) / 1e6,
            })
            pooled_cpu += [s["cpu_ns"] for s in samples]
            pooled_wall += [s["wall_ns"] for s in samples]
        report["scenarios"][scenario] = {
            "legs": per_leg,
            "pooled_cpu_p50_ms": percentile(pooled_cpu, 50) / 1e6,
            "pooled_cpu_p95_ms": percentile(pooled_cpu, 95) / 1e6,
            "pooled_wall_p50_ms": percentile(pooled_wall, 50) / 1e6,
            "pooled_wall_p95_ms": percentile(pooled_wall, 95) / 1e6,
        }

    # The reopen path is the pre-update-API baseline: measurable on the
    # compiled binding (the ctypes path's vocabulary-wire encode dominates it).
    if native or args.reopen:
        reopen_cpu, reopen_wall = [], []
        for leg in range(args.legs):
            samples = run_reopen(_ffi, ctx, artifacts, vocab_pairs, leg)
            reopen_cpu += [s["cpu_ns"] for s in samples]
            reopen_wall += [s["wall_ns"] for s in samples]
        report["reopen_cpu_p50_ms"] = percentile(reopen_cpu, 50) / 1e6
        report["reopen_cpu_p95_ms"] = percentile(reopen_cpu, 95) / 1e6
        report["reopen_wall_p50_ms"] = percentile(reopen_wall, 50) / 1e6
        report["reopen_wall_p95_ms"] = percentile(reopen_wall, 95) / 1e6
    report["load_avg_end"] = list(os.getloadavg())

    print(f"== runtime grammar update benchmark (vocab {args.vocab_size}, "
          f"K={UPDATES} updates, {args.legs} legs, {report['binding']} binding, "
          f"load {load_avg[0]:.0f}) ==")
    print("| scenario | cpu p50 ms | cpu p95 ms | wall p50 ms | wall p95 ms |")
    print("|---|---:|---:|---:|---:|")
    for scenario, data in report["scenarios"].items():
        print(f"| update: {scenario} (pooled) | {data['pooled_cpu_p50_ms']:.2f} "
              f"| {data['pooled_cpu_p95_ms']:.2f} | {data['pooled_wall_p50_ms']:.2f} "
              f"| {data['pooled_wall_p95_ms']:.2f} |")
    if "reopen_cpu_p50_ms" in report:
        print(f"| reopen path (mask_free+mask_open+mask_step) | {report['reopen_cpu_p50_ms']:.2f} "
              f"| {report['reopen_cpu_p95_ms']:.2f} | {report['reopen_wall_p50_ms']:.2f} "
              f"| {report['reopen_wall_p95_ms']:.2f} |")
    print("GramDelta (published p50): llguidance 42-53 ms, xgrammar 360-560 ms, "
          "GramDelta 3.1-3.9 ms")
    if args.json_out:
        with open(args.json_out, "w") as f:
            json.dump(report, f, indent=2)
        print(f"results -> {args.json_out}")


if __name__ == "__main__":
    main()
