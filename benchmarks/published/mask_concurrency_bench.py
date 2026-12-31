#!/usr/bin/env python3
"""The constrained-decoding multi-session concurrency benchmark (rs#1230, SOTA-2028/6-4).

The constrained-decoding receipts before this one measure ONE session,
one token at a time. Serving constrained decoding is a batch: many
concurrent requests, one mask session per request, stepped on a worker
pool. This harness measures that axis: throughput (masks/s) and
per-token latency at 1, 2, 4, 8 worker threads (or processes) over N
concurrent sessions, on the standard JSON artifact at 32k / 128k
vocabulary, plus the concurrent session-open (compile) rate.

Engines (one driver per engine, all on the SAME trajectory):

  parsanol          the published wheel's compiled binding (`_ffi.mask_open`,
                    `mask_step` rewind, `mask_advance` per token)
  parsanol-ctypes   the published wheel's bundled cdylib through the C ABI
                    (`NativeContext(<wheel>/lib/libparsanol.dylib)`, the
                    `_ffi._mask_*_python` path that releases the GIL
                    around every engine call)
  xgrammar          GrammarCompiler.compile_builtin_json_grammar +
                    GrammarMatcher.fill_next_token_bitmask / accept_token
  llguidance        LLTokenizer + LLMatcher over the JSON lark
                    (compute_bitmask / consume_token)

Protocol:

  - A leg is one engine x vocab x mode x session count x worker count,
    run for a FIXED wall duration (`--duration`, default 2 s), so every
    thread count is measured over the same time-averaged host load and
    the throughput is calls / wall seconds.
  - `--sessions N` sessions are opened before the timer (the open rate
    is its own mode, `--mode open`).
  - Each of the `--threads W` workers owns a disjoint round-robin slice
    of the N sessions and drives each session through a pass over the
    standard `--steps 28` JSON trajectory: a rewind to the root (a mask
    at the empty prefix: `mask_step("")` / `matcher.reset()` + root
    mask), then one advance per trajectory token (consume the token,
    mask at the extended prefix: `mask_advance` / `accept_token` +
    `fill_next_token_bitmask` / `consume_token` + `compute_bitmask`).
    Workers repeat passes until the deadline. Every advance's wall time
    is a latency sample; throughput (masks/s) counts every mask call
    (rewinds + advances).
  - Positive content assertions (outside the timed sample): for the
    standard token-semantics engines (xgrammar, llguidance) the root
    mask must allow the first trajectory token and the mask at an
    extended prefix must allow the next one; for parsanol (the
    token-boundary mask oracle, where a single-character content token
    mid-string is not masked valid by design) every step's mask must
    allow at least one token — the official bench's non-empty-mask
    assertion.
  - Wall time AND process CPU time (`getrusage` user+sys): on a shared
    host CPU/wall is the effective parallelism the OS gave the leg,
    and CPU seconds per mask is the engine's own cost. The host load
    average is recorded before and after every leg.
  - `--mode open`: W workers each open-and-close sessions until the
    deadline; opens/s and per-worker per-open wall latency.
  - `--mode process`: W child processes (`multiprocessing` spawn), each
    driving a disjoint slice of the sessions until the deadline; the
    same metrics, summed child CPU, wall from the children's own
    release/end timestamps.
  - `--rounds R`: the whole grid repeats R times, every leg of a round
    back to back, so host-load drift lands on every worker count.

One command is one block: engine x vocab(s) x mode(s) x `--threads` x
`--rounds`; it prints one line per leg and writes the leg list as JSON
with `--json-out`.
"""
from __future__ import annotations

import argparse
import importlib.metadata
import json
import multiprocessing
import os
import resource
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ARTIFACT_PATH = HERE / "json-artifact.json"
ENTRY = "main"
DOC = (
    '{"key": 1, "value": [10, 20, 30], "alpha": {"id": 7, "deep": '
    '[true, null]}, "beta": "text"}'
)
ENGINES = ("parsanol", "parsanol-ctypes", "xgrammar", "llguidance")

# The JSON lark from constrained_decode_bench.py (the schema-compiler path
# yields an immediately-complete matcher on this llguidance version; the
# STRING regex avoids escape classes, and the trajectory carries none).
LLGUIDANCE_LARK = r"""start: value
?value: object | array | STRING | NUMBER | "true" | "false" | "null"
object: "{" [member ("," member)*] "}"
member: STRING ":" value
array: "[" [value ("," value)*] "]"
STRING: /"[^"]*"/
NUMBER: /-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?/
WS: /[ \t\n]*/
%ignore WS
"""


def build_vocab(size: int) -> list[str]:
    """The official bench's deterministic vocabulary: the 256 one-byte
    tokens (ids 0..255, so an ASCII byte's token id is the byte value)
    plus json-inert fillers `zzNNNNNN` up to `size`."""
    head = [chr(b) for b in range(256)]
    fillers = [f"zz{i:06d}" for i in range(size - 256)]
    return head + fillers


def trajectory(steps: int) -> list[int]:
    """Token ids of the fixed valid-JSON byte trajectory (first `steps`
    bytes of DOC; each byte is exactly one head token, id = byte)."""
    return list(DOC.encode("utf-8")[:steps])


def process_cpu() -> float:
    """Process CPU seconds (user + system) across all threads."""
    usage = resource.getrusage(resource.RUSAGE_SELF)
    return usage.ru_utime + usage.ru_stime


def loadav() -> list[float]:
    return [round(value, 2) for value in os.getloadavg()]


def dist(samples: list[int]) -> dict[str, float]:
    """Latency (ns samples) -> microsecond percentiles."""
    ordered = sorted(samples)
    n = len(ordered)

    def at(q: int, d: int) -> float:
        return ordered[min(n * q // d, n - 1)] / 1e3

    return {
        "min": ordered[0] / 1e3,
        "median": at(1, 2),
        "p90": at(9, 10),
        "p99": at(99, 100),
        "max": ordered[-1] / 1e3,
    }


# ---------------------------------------------------------------------------
# Engine drivers
# ---------------------------------------------------------------------------


class Driver:
    """One engine over one vocabulary: session factory + step protocol."""

    name = "?"
    package_version = "?"
    engine_version = "?"
    # Whether `allows` is a cheap O(1) byte probe (checked every step);
    # a tensor-backed mask engine (xgrammar) checks at the pass boundary.
    cheap_allows = True
    # Whether the engine's mask at a trajectory prefix allows the
    # trajectory's next token (the standard llguidance/xgrammar token
    # semantics). parsanol's mask is the conservative token-boundary
    # oracle: a token is valid iff consuming it completes a terminal past
    # the boundary, so single-character content tokens mid-string are not
    # masked valid (pinned by the differential tests); its positive check
    # is the official bench's: every step's mask allows something.
    trajectory_is_mask_valid = True

    def __init__(self, vocab_size: int, steps: int):
        self.vocab_size = vocab_size
        self.steps = steps
        self.vocab = build_vocab(vocab_size)

    def open(self):  # -> session
        raise NotImplementedError

    def close(self, session) -> None:
        pass

    def open_rate(self):
        """The open/compile-mode object: the engine's per-session compile
        (parsanol: `mask_open`; xgrammar: the grammar compile;
        llguidance: the matcher's grammar compile)."""
        return self.open()

    def close_rate(self, session) -> None:
        self.close(session)

    def reset(self, session):  # -> next-token mask at the root
        raise NotImplementedError

    def advance(self, session, token_id: int):  # -> next-token mask
        raise NotImplementedError

    def accepted(self, session) -> bool:
        return True

    def allows(self, session, mask, token_id: int) -> bool:
        raise NotImplementedError

    def allows_any(self, session, mask) -> bool:
        """Whether the mask allows at least one token."""
        raise NotImplementedError


class ParsanolDriver(Driver):
    trajectory_is_mask_valid = False

    def __init__(self, vocab_size: int, steps: int, ctypes_library: str | None = None):
        super().__init__(vocab_size, steps)
        from parsanol import _ffi

        self._ffi = _ffi
        self.artifact = ARTIFACT_PATH.read_text(encoding="utf-8")
        self.pairs = [(i, text) for i, text in enumerate(self.vocab)]
        self.context = _ffi.NativeContext(ctypes_library) if ctypes_library else None
        self.name = "parsanol-ctypes" if ctypes_library else "parsanol"
        self.package_version = importlib.metadata.version("parsanol")
        if self.context is None:
            self.engine_version = _ffi.engine_version()
            self._open = _ffi.mask_open
            self._close = _ffi.mask_free
            self._step = _ffi.mask_step
            self._advance = _ffi.mask_advance
            self._kwargs = {}
        else:
            self.engine_version = self.context.engine_version()
            # The published wheel without its compiled binding: the
            # documented `_mask_*_python` ctypes fallback path.
            self._open = _ffi.mask_open
            self._close = _ffi.mask_free
            self._step = _ffi._mask_step_python
            self._advance = _ffi._mask_advance_python
            self._kwargs = {"context": self.context}

    def open(self):
        return self._open(self.artifact, ENTRY, self.pairs, **self._kwargs)

    def close(self, session) -> None:
        self._close(session, **self._kwargs)

    def reset(self, session):
        return self._step(session, "", **self._kwargs)

    def advance(self, session, token_id: int):
        return self._advance(session, self.vocab[token_id], **self._kwargs)

    def allows(self, session, mask, token_id: int) -> bool:
        return (mask[token_id // 8] >> (token_id % 8)) & 1

    def allows_any(self, session, mask) -> bool:
        return any(mask)


class _Holder:
    __slots__ = ("matcher", "bitmask", "view", "accepted")

    def __init__(self, matcher, bitmask=None, view=None):
        self.matcher = matcher
        self.bitmask = bitmask
        self.view = view
        self.accepted = True


class XGrammarDriver(Driver):
    cheap_allows = False

    def __init__(self, vocab_size: int, steps: int):
        super().__init__(vocab_size, steps)
        import xgrammar as xg

        self.xg = xg
        self.name = "xgrammar"
        self.package_version = importlib.metadata.version("xgrammar")
        self.engine_version = getattr(xg, "__version__", self.package_version)
        self.vocab_bytes = [text.encode("utf-8") for text in self.vocab]
        self.tokenizer_info = xg.TokenizerInfo(
            self.vocab_bytes, vocab_size=len(self.vocab_bytes), stop_token_ids=[0]
        )
        self.compiled = xg.GrammarCompiler(
            self.tokenizer_info
        ).compile_builtin_json_grammar()

    def _compile(self):
        return self.xg.GrammarCompiler(
            self.tokenizer_info
        ).compile_builtin_json_grammar()

    def open_rate(self):
        return self._compile()

    def close_rate(self, session) -> None:
        pass

    def open(self):
        matcher = self.xg.GrammarMatcher(self.compiled)
        bitmask = self.xg.allocate_token_bitmask(1, len(self.vocab_bytes))
        # A numpy view of the same CPU storage, so the per-pass content
        # check is a plain array read (the official allocation stays the
        # torch tensor the engine fills).
        return _Holder(matcher, bitmask, bitmask.numpy())

    def reset(self, session):
        session.matcher.reset()
        session.matcher.fill_next_token_bitmask(session.bitmask, 0)
        return session.bitmask

    def advance(self, session, token_id: int):
        session.accepted = session.matcher.accept_token(token_id)
        session.matcher.fill_next_token_bitmask(session.bitmask, 0)
        return session.bitmask

    def accepted(self, session) -> bool:
        return bool(session.accepted)

    def allows(self, session, mask, token_id: int) -> bool:
        return (int(session.view[0, token_id // 32]) >> (token_id % 32)) & 1

    def allows_any(self, session, mask) -> bool:
        return bool(session.view.any())


class LLGuidanceDriver(Driver):
    def __init__(self, vocab_size: int, steps: int):
        super().__init__(vocab_size, steps)
        import llguidance

        self.llg = llguidance
        self.name = "llguidance"
        self.package_version = importlib.metadata.version("llguidance")
        self.engine_version = self.package_version
        vocab_bytes = [text.encode("utf-8") for text in self.vocab]

        class Vocab:
            eos_token_id = 0
            bos_token_id = None
            tokens = vocab_bytes
            special_token_ids = [0]

        self.tok = llguidance.LLTokenizer(llguidance.TokenizerWrapper(Vocab()))
        probe = llguidance.LLMatcher(self.tok, LLGUIDANCE_LARK)
        if probe.is_error():
            raise RuntimeError(f"llguidance: grammar error {probe.get_error()[:200]}")

    def _new_matcher(self):
        return self.llg.LLMatcher(self.tok, LLGUIDANCE_LARK)

    def open(self):
        return _Holder(self._new_matcher())

    def open_rate(self):
        return self._new_matcher()

    def close_rate(self, session) -> None:
        pass

    def reset(self, session):
        session.matcher.reset()
        return session.matcher.compute_bitmask()

    def advance(self, session, token_id: int):
        session.accepted = session.matcher.consume_token(token_id)
        return session.matcher.compute_bitmask()

    def accepted(self, session) -> bool:
        return bool(session.accepted)

    def allows(self, session, mask, token_id: int) -> bool:
        return (mask[token_id // 8] >> (token_id % 8)) & 1

    def allows_any(self, session, mask) -> bool:
        return any(mask)


def packaged_ctypes_library() -> str:
    """The published wheel's bundled cdylib (the C ABI the ctypes path loads)."""
    import parsanol._ffi as _ffi

    packaged = Path(os.path.realpath(_ffi.__file__)).parent / "lib"
    for name in ("libparsanol.dylib", "libparsanol.so", "parsanol.dll", "libparsanol.dll"):
        candidate = packaged / name
        if candidate.exists():
            return str(candidate)
    raise SystemExit(f"no packaged libparsanol under {packaged}")


def make_driver(engine: str, vocab_size: int, steps: int) -> Driver:
    if engine == "parsanol":
        return ParsanolDriver(vocab_size, steps)
    if engine == "parsanol-ctypes":
        return ParsanolDriver(vocab_size, steps, packaged_ctypes_library())
    if engine == "xgrammar":
        return XGrammarDriver(vocab_size, steps)
    if engine == "llguidance":
        return LLGuidanceDriver(vocab_size, steps)
    raise SystemExit(f"unknown engine {engine!r}")


# ---------------------------------------------------------------------------
# The step protocol
# ---------------------------------------------------------------------------


def drive_pass(driver: Driver, session, traj: list[int], adv, rew, clock) -> int:
    """One pass over the trajectory on one session: the root rewind,
    then one advance per token. Returns the number of mask calls."""
    last = len(traj) - 1
    standard = driver.trajectory_is_mask_valid
    t0 = clock()
    mask = driver.reset(session)
    rew(clock() - t0)
    if standard:
        if not driver.allows(session, mask, traj[0]):
            raise RuntimeError(
                f"{driver.name}: root mask disallows the first token {traj[0]}"
            )
    elif not driver.allows_any(session, mask):
        raise RuntimeError(f"{driver.name}: root mask allows nothing")
    for index, token in enumerate(traj):
        t0 = clock()
        mask = driver.advance(session, token)
        adv(clock() - t0)
        if not driver.accepted(session):
            raise RuntimeError(
                f"{driver.name}: trajectory token {token} rejected at step {index}"
            )
        if standard:
            if index < last and (driver.cheap_allows or index == last - 1):
                nxt = traj[index + 1]
                if not driver.allows(session, mask, nxt):
                    raise RuntimeError(
                        f"{driver.name}: mask after step {index} disallows "
                        f"the next token {nxt}"
                    )
        elif not driver.allows_any(session, mask):
            raise RuntimeError(
                f"{driver.name}: mask after step {index} allows nothing"
            )
    return 1 + len(traj)


def drive_for(driver: Driver, sessions, traj: list[int], deadline: float):
    """Run passes over every session until `deadline` (monotonic).
    Returns (advance_ns, rewind_ns, calls, passes)."""
    advance_ns: list[int] = []
    rewind_ns: list[int] = []
    adv = advance_ns.append
    rew = rewind_ns.append
    clock = time.perf_counter_ns
    calls = 0
    passes = 0
    while True:
        for session in sessions:
            calls += drive_pass(driver, session, traj, adv, rew, clock)
        passes += 1
        if time.perf_counter() >= deadline:
            break
    return advance_ns, rewind_ns, calls, passes


def warm(driver: Driver, sessions, traj: list[int]) -> None:
    """One untimed pass per session (cold caches, thread-local state)."""
    clock = time.perf_counter_ns

    def sink(_value: int) -> None:
        pass

    for session in sessions:
        drive_pass(driver, session, traj, sink, sink, clock)


def open_pool(driver: Driver, count: int, parallel: int = 1) -> list:
    """Open `count` sessions, `parallel` threads at a time (`mask_open`
    runs its engine work detached from the interpreter, so the opens
    overlap; a 128k session is a ~25 ms compile on a quiet host)."""
    if count <= 1 or parallel <= 1:
        return [driver.open() for _ in range(count)]
    results: list = [None] * count
    errors: list[BaseException] = []
    indices = list(range(count))

    def worker(mine: list[int]) -> None:
        try:
            for index in mine:
                results[index] = driver.open()
        except BaseException as exc:  # noqa: BLE001 - re-raised below
            errors.append(exc)

    workers = [
        threading.Thread(target=worker, args=(indices[i::parallel],))
        for i in range(parallel)
        if indices[i::parallel]
    ]
    for thread in workers:
        thread.start()
    for thread in workers:
        thread.join()
    if errors:
        raise errors[0]
    return results


def close_pool(driver: Driver, sessions) -> None:
    for session in sessions:
        driver.close(session)


def summarize_step_leg(
    base: dict,
    advance_ns: list[int],
    rewind_ns: list[int],
    calls: int,
    wall_s: float,
    cpu_s: float,
    load_before: list[float],
    load_after: list[float],
    rounds: int,
    round_index: int,
) -> dict:
    out = dict(base)
    out.update(
        {
            "round": round_index + 1,
            "rounds": rounds,
            "advance_calls": len(advance_ns),
            "rewind_calls": len(rewind_ns),
            "mask_calls": calls,
            "wall_s": wall_s,
            "cpu_s": cpu_s,
            "masks_per_s": calls / wall_s if wall_s > 0 else float("nan"),
            "advance_us": dist(advance_ns) if advance_ns else {},
            "rewind_us": dist(rewind_ns) if rewind_ns else {},
            "cpu_us_per_mask": cpu_s * 1e6 / calls if calls else float("nan"),
            "effective_parallelism": cpu_s / wall_s if wall_s > 0 else float("nan"),
            "load_before": load_before,
            "load_after": load_after,
        }
    )
    return out


def common_base(driver: Driver, mode: str, threads: int, vocab_size: int) -> dict:
    return {
        "engine": driver.name,
        "package_version": driver.package_version,
        "engine_version": driver.engine_version,
        "mode": mode,
        "threads": threads,
        "vocab_size": vocab_size,
        "interpreter": sys.version.split()[0],
        "gil_enabled": (
            sys._is_gil_enabled() if hasattr(sys, "_is_gil_enabled") else True
        ),
    }


# ---------------------------------------------------------------------------
# Thread mode
# ---------------------------------------------------------------------------


def run_thread_step(
    driver: Driver,
    sessions: list,
    traj: list[int],
    threads: int,
    duration: float,
    rounds: int,
    round_index: int,
) -> dict:
    sessions_n = len(sessions)
    buckets = [sessions[i::threads] for i in range(threads)]
    barrier = threading.Barrier(threads + 1)
    results: list = [None] * threads
    spans: list = [None] * threads
    errors: list[BaseException] = []

    def worker(index: int) -> None:
        try:
            mine = buckets[index]
            warm(driver, mine, traj)
            barrier.wait()
            start = time.perf_counter()
            deadline = start + duration
            results[index] = drive_for(driver, mine, traj, deadline)
            spans[index] = (start, time.perf_counter())
        except BaseException as exc:  # noqa: BLE001 - re-raised below
            errors.append(exc)
            try:
                barrier.abort()
            except Exception:  # noqa: BLE001
                pass

    workers = [
        threading.Thread(target=worker, args=(index,)) for index in range(threads)
    ]
    load_before = loadav()
    for thread in workers:
        thread.start()
    try:
        barrier.wait()
    except threading.BrokenBarrierError:
        pass
    release = time.perf_counter()
    cpu0 = process_cpu()
    for thread in workers:
        thread.join()
    cpu_s = process_cpu() - cpu0
    if errors:
        raise errors[0]
    # The wall is the span from the earliest post-release timestamp (the
    # main thread's or a worker's — a main thread descheduled right after
    # the barrier would otherwise start the clock late) to the latest
    # worker finish.
    start = min([release] + [span[0] for span in spans])
    finish = max(span[1] for span in spans)
    wall_s = finish - start
    load_after = loadav()
    advance_ns: list[int] = []
    rewind_ns: list[int] = []
    calls = 0
    for result in results:
        advance_ns.extend(result[0])
        rewind_ns.extend(result[1])
        calls += result[2]
    base = common_base(driver, "step", threads, driver.vocab_size)
    base.update(
        {
            "sessions": sessions_n,
            "steps": len(traj),
            "duration_s": duration,
        }
    )
    return summarize_step_leg(
        base,
        advance_ns,
        rewind_ns,
        calls,
        wall_s,
        cpu_s,
        load_before,
        load_after,
        rounds,
        round_index,
    )


def run_thread_open(
    driver: Driver,
    threads: int,
    duration: float,
    rounds: int,
    round_index: int,
) -> dict:
    barrier = threading.Barrier(threads + 1)
    counts: list = [0] * threads
    spans: list = [None] * threads
    errors: list[BaseException] = []

    def worker(index: int) -> None:
        try:
            # Warm one open per thread: the first open pays the dylib /
            # regex / tokenizer cold costs the timed opens must not.
            session = driver.open_rate()
            driver.close_rate(session)
            barrier.wait()
            start = time.perf_counter()
            deadline = start + duration
            done = 0
            while time.perf_counter() < deadline:
                held = driver.open_rate()
                driver.close_rate(held)
                done += 1
            counts[index] = done
            spans[index] = (start, time.perf_counter())
        except BaseException as exc:  # noqa: BLE001
            errors.append(exc)
            try:
                barrier.abort()
            except Exception:  # noqa: BLE001
                pass

    workers = [threading.Thread(target=worker, args=(index,)) for index in range(threads)]
    load_before = loadav()
    for thread in workers:
        thread.start()
    try:
        barrier.wait()
    except threading.BrokenBarrierError:
        pass
    release = time.perf_counter()
    cpu0 = process_cpu()
    for thread in workers:
        thread.join()
    cpu_s = process_cpu() - cpu0
    if errors:
        raise errors[0]
    start = min([release] + [span[0] for span in spans])
    finish = max(span[1] for span in spans)
    wall_s = finish - start
    load_after = loadav()
    total = sum(counts)
    out = common_base(driver, "open", threads, driver.vocab_size)
    out.update(
        {
            "duration_s": duration,
            "opens": total,
            "opens_per_worker_min": min(counts),
            "opens_per_worker_max": max(counts),
            "wall_s": wall_s,
            "cpu_s": cpu_s,
            "opens_per_s": total / wall_s if wall_s > 0 else float("nan"),
            "per_open_ms": wall_s * 1e3 / max(1, max(counts)),
            "effective_parallelism": cpu_s / wall_s if wall_s > 0 else float("nan"),
            "round": round_index + 1,
            "rounds": rounds,
            "load_before": load_before,
            "load_after": load_after,
        }
    )
    return out


# ---------------------------------------------------------------------------
# Process mode (multiprocessing spawn)
# ---------------------------------------------------------------------------


def _process_step_worker(
    engine: str,
    vocab_size: int,
    steps: int,
    sessions_n: int,
    duration: float,
    traj: list[int],
    barrier,
    queue,
) -> None:
    driver = make_driver(engine, vocab_size, steps)
    sessions = open_pool(driver, sessions_n, 4)
    try:
        warm(driver, sessions, traj)
        barrier.wait()
        start = time.time()
        cpu0 = process_cpu()
        deadline = time.perf_counter() + duration
        advance_ns, rewind_ns, calls, _passes = drive_for(driver, sessions, traj, deadline)
        cpu_s = process_cpu() - cpu0
        end = time.time()
        queue.put(
            {
                "advance_ns": advance_ns,
                "rewind_ns": rewind_ns,
                "calls": calls,
                "cpu_s": cpu_s,
                "start": start,
                "end": end,
                "pid": os.getpid(),
            }
        )
    except BaseException as exc:  # noqa: BLE001
        queue.put({"error": f"{type(exc).__name__}: {exc}"})
        try:
            barrier.abort()
        except Exception:  # noqa: BLE001
            pass
    finally:
        for session in sessions:
            driver.close(session)


def run_process_step(
    driver: Driver,
    traj: list[int],
    sessions_n: int,
    workers: int,
    duration: float,
    rounds: int,
    round_index: int,
    start_method: str = "spawn",
) -> dict:
    """W child processes, each driving a disjoint slice of the sessions
    for `duration` seconds. One spawn per leg (each child imports and
    opens its sessions before the barrier, so the timer covers only the
    step workload). `start_method` is `spawn` (fresh interpreter per
    child) or `fork` (the child inherits the parent's imports: used for
    the heavy-import engines so a child does not re-pay the torch /
    xgrammar import)."""
    ctx = multiprocessing.get_context(start_method)
    barrier = ctx.Barrier(workers + 1)
    queue = ctx.Queue()
    sizes = [
        sessions_n // workers + (1 if i < sessions_n % workers else 0)
        for i in range(workers)
    ]
    if any(size == 0 for size in sizes):
        raise SystemExit("process mode needs at least one session per worker")
    procs = [
        ctx.Process(
            target=_process_step_worker,
            args=(
                driver.name,
                driver.vocab_size,
                driver.steps,
                sizes[index],
                duration,
                traj,
                barrier,
                queue,
            ),
        )
        for index in range(workers)
    ]
    load_before = loadav()
    for proc in procs:
        proc.start()
    barrier.wait()
    release = time.time()
    results = [queue.get(timeout=3600) for _ in range(workers)]
    for proc in procs:
        proc.join()
    load_after = loadav()
    errors = [item["error"] for item in results if "error" in item]
    if errors:
        raise RuntimeError(errors[0])
    advance_ns: list[int] = []
    rewind_ns: list[int] = []
    calls = 0
    cpu_s = 0.0
    starts: list[float] = [release]
    ends: list[float] = []
    for item in results:
        advance_ns.extend(item["advance_ns"])
        rewind_ns.extend(item["rewind_ns"])
        calls += item["calls"]
        cpu_s += item["cpu_s"]
        starts.append(item["start"])
        ends.append(item["end"])
    wall_s = max(ends) - min(starts)
    base = common_base(driver, "process", workers, driver.vocab_size)
    base.update(
        {
            "sessions": sessions_n,
            "steps": len(traj),
            "duration_s": duration,
        }
    )
    return summarize_step_leg(
        base,
        advance_ns,
        rewind_ns,
        calls,
        wall_s,
        cpu_s,
        load_before,
        load_after,
        rounds,
        round_index,
    )


# ---------------------------------------------------------------------------
# Driver
# ---------------------------------------------------------------------------


def int_list(text: str) -> list[int]:
    return [int(part) for part in text.split(",") if part]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--engine", choices=ENGINES, required=True)
    parser.add_argument("--vocab-size", default="32768")
    parser.add_argument("--steps", type=int, default=28)
    parser.add_argument("--mode", default="step")
    parser.add_argument("--threads", default="1,2,4,8")
    parser.add_argument("--sessions", default="64")
    parser.add_argument("--duration", type=float, default=2.0)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--json-out", default=None)
    args = parser.parse_args()

    vocabs = int_list(args.vocab_size)
    modes = [part for part in args.mode.split(",") if part]
    for mode in modes:
        if mode not in ("step", "open", "process"):
            raise SystemExit(f"unknown mode {mode!r}")
    threads_list = int_list(args.threads)
    sessions_list = int_list(args.sessions)
    traj = trajectory(args.steps)
    drivers = {vocab: make_driver(args.engine, vocab, args.steps) for vocab in vocabs}

    # The step mode's session pool: opened once per vocabulary (in
    # parallel: a 128k session is a ~25 ms compile on a quiet host) and
    # reused across every thread count and round — every pass rewinds to
    # the root, so a reused session steps the identical trajectory.
    pools: dict[int, list] = {}
    if "step" in modes:
        for vocab in vocabs:
            count = max(sessions_list)
            print(
                f"opening {count} sessions at vocab {vocab} ...",
                flush=True,
            )
            pools[vocab] = open_pool(drivers[vocab], count, max(threads_list))
            print(f"opened {count} sessions at vocab {vocab}", flush=True)

    legs: list[dict] = []
    try:
        for round_index in range(args.rounds):
            for vocab in vocabs:
                driver = drivers[vocab]
                for mode in modes:
                    for sessions in sessions_list if mode != "open" else [0]:
                        for threads in threads_list:
                            if mode == "step":
                                leg = run_thread_step(
                                    driver,
                                    pools[vocab][:sessions],
                                    traj,
                                    threads,
                                    args.duration,
                                    args.rounds,
                                    round_index,
                                )
                            elif mode == "open":
                                leg = run_thread_open(
                                    driver,
                                    threads,
                                    args.duration,
                                    args.rounds,
                                    round_index,
                                )
                            else:
                                leg = run_process_step(
                                    driver,
                                    traj,
                                    sessions,
                                    threads,
                                    args.duration,
                                    args.rounds,
                                    round_index,
                                )
                            legs.append(leg)
                            if mode == "open":
                                print(
                                    f"{leg['engine']} vocab={vocab} mode=open "
                                    f"W={threads} opens={leg['opens']} "
                                    f"opens/s={leg['opens_per_s']:.1f} "
                                    f"per-open={leg['per_open_ms']:.2f}ms "
                                    f"par={leg['effective_parallelism']:.2f} "
                                    f"load={leg['load_before']}->{leg['load_after']}"
                                )
                            else:
                                lat = leg["advance_us"]
                                print(
                                    f"{leg['engine']} vocab={vocab} mode={leg['mode']} "
                                    f"W={threads} N={sessions} "
                                    f"masks/s={leg['masks_per_s']:.0f} "
                                    f"calls={leg['mask_calls']} "
                                    f"adv med={lat['median']:.2f}us p99={lat['p99']:.2f}us "
                                    f"cpu/mask={leg['cpu_us_per_mask']:.2f}us "
                                    f"par={leg['effective_parallelism']:.2f} "
                                    f"load={leg['load_before']}->{leg['load_after']}"
                                )
                            sys.stdout.flush()
    finally:
        for vocab, pool in pools.items():
            close_pool(drivers[vocab], pool)
    if args.json_out:
        with open(args.json_out, "w", encoding="utf-8") as handle:
            json.dump(legs, handle, indent=2)
            handle.write("\n")
        print(f"results -> {args.json_out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
