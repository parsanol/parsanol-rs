#!/usr/bin/env python3
"""The mask-ABI accepting-bit benchmark (parsanol-rs#1237).

Measures the per-step accepting-state cost the structured-output adapters
paid before the engine's accepting bit, against the cost of the query that
replaces it:

  * ``adapter_probe`` — the adapters' stop-token probe: after each token,
    ``ParsanolMaskSession.is_accepting()`` (a ``PargArtifact.parse`` of the
    decoded prefix — 16 µs min / 43–47 µs median per step in the py#198
    receipt);
  * ``parse_only`` — the same full-prefix ``PargArtifact.parse`` alone;
  * ``query_ctypes`` — the cdylib query ``parsanol_mask_accepting``
    (``parsanol._ffi.mask_accepting`` on a ctypes handle);
  * ``query_compiled`` — the compiled PyO3 binding
    (``parsanol._ffi.mask_accepting`` on a ``MaskSession``).

Every mode walks the same byte-level trajectory of the JSON document
prefix under the deterministic vocabulary (256 single-byte tokens +
``zzNNNNNN`` fillers; the ``benchmarks/published/constrained_decode_bench.py``
vocabulary and trajectory shape), one fresh session per mode per round,
modes interleaved so each sees the same host load. Per step the script records the calling thread's
CPU time (``time.thread_time_ns``) and wall time
(``time.perf_counter_ns``): the step (``mask_advance``), the probe/query,
and the combined per-step total.

Run against a parsanol-python checkout whose engine carries rs#1237:

    PYTHONPATH=<parsanol-python>/src python3 benchmarks/published/mask_accepting_bench.py \
        --artifact benchmarks/published/json-artifact.json --entry main \
        --vocab-size 32768 --steps 28 --sessions 12
"""

from __future__ import annotations

import argparse
import os
import statistics
import time

from parsanol import PargArtifact, ParseFailed, _ffi
from parsanol._ffi import mask_accepting, mask_advance, mask_free, mask_open


def build_vocab(size: int) -> list[tuple[int, str]]:
    chars = [chr(b) for b in range(256)]
    fillers: list[str] = []
    while len(chars) + len(fillers) < size:
        fillers.append(f"zz{len(fillers):06d}")
    return [(i, token) for i, token in enumerate(chars + fillers)]


DOC = ('{"key": 1, "value": [10, 20, 30], "alpha": {"id": 7, '
       '"deep": [true, null]}, "beta": "text"}')


def doc_walk(steps: int) -> list[tuple[int, str]]:
    """Byte-level ids into the 256-token head: the constrained_decode_bench
    trajectory prefix (one token per byte, up to the full document)."""
    data = DOC.encode("utf-8")
    assert 1 <= steps <= len(data), f"steps must fit the {len(data)}-byte document"
    return [(b, chr(b)) for b in data[:steps]]


def accepts(artifact: PargArtifact, entry: str, prefix: str) -> bool:
    try:
        artifact.parse(prefix, entry)
        return True
    except ParseFailed:
        return False


def run_old_parse_probe(artifact_text: str, entry: str, vocab, walk):
    """The adapters' pre-rs#1237 probe: a full-prefix parse per step."""
    from parsanol.contrib.structured_output import ParsanolMaskSession

    artifact = PargArtifact(artifact_text)
    session = ParsanolMaskSession(artifact_text, entry, vocab=vocab)
    cpu, wall = [], []
    try:
        prefix = ""
        for token_id, text in walk:
            session.accept_tokens([token_id])
            prefix += text
            start = time.thread_time_ns()
            start_w = time.perf_counter_ns()
            got = session.is_accepting()
            cpu.append((time.thread_time_ns() - start) / 1e3)
            wall.append((time.perf_counter_ns() - start_w) / 1e3)
            assert got == accepts(artifact, entry, prefix), (prefix, got)
    finally:
        session.close()
    return {"probe_cpu": cpu, "probe_wall": wall}


def run_parse_only(artifact_text: str, entry: str, vocab, walk):
    artifact = PargArtifact(artifact_text)
    cpu, wall = [], []
    prefix = ""
    for _token_id, text in walk:
        prefix += text
        start = time.thread_time_ns()
        start_w = time.perf_counter_ns()
        accepts(artifact, entry, prefix)
        cpu.append((time.thread_time_ns() - start) / 1e3)
        wall.append((time.perf_counter_ns() - start_w) / 1e3)
    return {"probe_cpu": cpu, "probe_wall": wall}


def run_query(artifact_text: str, entry: str, vocab, walk, compiled: bool):
    """mask_advance step + mask_accepting query, timed separately and
    combined; the ctypes arm opens a ctypes handle (compiled binding
    bypassed for that handle)."""
    saved_native = _ffi._native
    if not compiled:
        _ffi._native = None
    try:
        handle = mask_open(artifact_text, entry, vocab)
    finally:
        if not compiled:
            _ffi.__dict__["_native"] = saved_native
    if compiled:
        assert type(handle) is not int, "the compiled MaskSession is expected"
    else:
        assert type(handle) is int, "the ctypes handle is expected"
    artifact = PargArtifact(artifact_text)
    step_cpu, query_cpu, total_cpu = [], [], []
    query_wall, total_wall = [], []
    try:
        prefix = ""
        for token_id, text in walk:
            start = time.thread_time_ns()
            start_w = time.perf_counter_ns()
            mask_advance(handle, text)
            after_step = time.thread_time_ns()
            after_step_w = time.perf_counter_ns()
            got = mask_accepting(handle)
            end_w = time.perf_counter_ns()
            after_query = time.thread_time_ns()
            prefix += text
            assert got == accepts(artifact, entry, prefix), (prefix, got)
            step_cpu.append((after_step - start) / 1e3)
            query_cpu.append((after_query - after_step) / 1e3)
            total_cpu.append((after_query - start) / 1e3)
            query_wall.append((end_w - after_step_w) / 1e3)
            total_wall.append((end_w - start_w) / 1e3)
    finally:
        mask_free(handle)
    return {
        "step_cpu": step_cpu,
        "probe_cpu": query_cpu,
        "probe_wall": query_wall,
        "total_cpu": total_cpu,
        "total_wall": total_wall,
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--artifact", default="benchmarks/published/json-artifact.json")
    parser.add_argument("--entry", default="main")
    parser.add_argument("--vocab-size", type=int, default=32768)
    parser.add_argument("--steps", type=int, default=28)
    parser.add_argument("--sessions", type=int, default=12)
    args = parser.parse_args()

    artifact_text = open(args.artifact, encoding="utf-8").read()
    vocab = build_vocab(args.vocab_size)
    walk = doc_walk(args.steps)
    print(f"engine {_ffi.engine_version()} | artifact {args.artifact} | "
          f"vocab {args.vocab_size} | steps {args.steps} | sessions {args.sessions}",
          flush=True)
    print(f"walk text: {''.join(text for _, text in walk)!r}", flush=True)
    print(f"load start {os.getloadavg()}", flush=True)

    modes = {
        "adapter_probe": lambda: run_old_parse_probe(artifact_text, args.entry, vocab, walk),
        "parse_only": lambda: run_parse_only(artifact_text, args.entry, vocab, walk),
        "query_ctypes": lambda: run_query(artifact_text, args.entry, vocab, walk, compiled=False),
        "query_compiled": lambda: run_query(artifact_text, args.entry, vocab, walk, compiled=True),
    }
    pooled = {mode: {} for mode in modes}
    per_session = {mode: {} for mode in modes}
    for _round in range(args.sessions):
        for mode, runner in modes.items():
            sample = runner()
            for key, values in sample.items():
                pooled[mode].setdefault(key, []).extend(values)
                per_session[mode].setdefault(key, []).append(statistics.median(values))
    print(f"load end {os.getloadavg()}", flush=True)
    for mode in modes:
        print(f"\n## {mode}", flush=True)
        for key in sorted(pooled[mode]):
            values = pooled[mode][key]
            medall = statistics.median(values)
            sess = per_session[mode][key]
            print(f"  {key:11s} min {min(values):8.3f} us | median(all) "
                  f"{medall:8.3f} us | per-session median {statistics.median(sess):8.3f} us "
                  f"(min {min(sess):8.3f}, max {max(sess):8.3f})", flush=True)


if __name__ == "__main__":
    main()
