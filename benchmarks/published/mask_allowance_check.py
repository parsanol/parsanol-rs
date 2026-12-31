#!/usr/bin/env python3
"""Trajectory-allowance check for the constrained-decoding JSON artifact (rs#1228).

`constrained_decode_bench.py`'s parsanol branch only asserts that the
mask is non-empty at every step; it never checks that the mask allows the
trajectory's next byte (the xgrammar and llguidance branches do).
`maskbench_bench.py` (rs#1228) does check the allowed bit, and the
grammar lane's `string_span` conformance artifact exposed that parsanol
masks reject valid continuations inside a whole-string `Named` string
span (rs#574 option A).  The benchmark's own `json-artifact.json`
declares `string = ( %x22 … %x22 ) as string`, so it hits the same
kernel: on the published 1.8.41.1 wheel the mask at prefix `{` masks out
the opening `"` of an object key, and on the official 28-step DOC
trajectory 10 of 28 steps disallow the trajectory's next byte.

This script is the check: it opens the artifact with the official bench
vocabulary (`constrained_decode_bench.build_vocab`), walks the DOC
trajectory (all of it, and the `--steps` prefix), and prints every step
whose next byte is disallowed.  It exits 0 when every step allows its
next byte and 1 otherwise — so it is a regression pin for the engine
fix.

Usage:
    python3 benchmarks/published/mask_allowance_check.py
    python3 benchmarks/published/mask_allowance_check.py --steps 28 --vocab-size 32768
    # check an older / newer wheel by pointing PYTHONPATH at it
"""
from __future__ import annotations

import argparse
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ARTIFACT = os.path.join(HERE, "json-artifact.json")
sys.path.insert(0, HERE)

from constrained_decode_bench import DOC, build_vocab  # noqa: E402


def check(artifact_path: str, vocab_size: int, doc: str, steps: int) -> list[dict]:
    from parsanol._ffi import mask_free, mask_open, mask_step

    head, fillers = build_vocab(vocab_size)
    vocab = head + fillers  # token id i -> token text; ids 0..255 are the single bytes
    with open(artifact_path) as fh:
        artifact_text = fh.read()
    handle = mask_open(artifact_text, "main", [(i, t) for i, t in enumerate(vocab)])
    bad = []
    prefix = ""
    for i, ch in enumerate(doc[:steps]):
        wire = mask_step(handle, prefix)
        o = ord(ch)
        allowed = o < 256 and bool((wire[o >> 3] >> (o & 7)) & 1)
        if not allowed:
            bad.append({"step": i, "char": ch, "prefix_tail": prefix[-24:]})
        prefix += ch
    mask_free(handle)
    return bad


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--artifact", default=ARTIFACT)
    ap.add_argument("--vocab-size", type=int, default=32768)
    ap.add_argument("--steps", type=int, default=28,
                    help="trajectory prefix length (the official bench runs 28)")
    ap.add_argument("--all-steps", action="store_true",
                    help="walk the whole DOC instead of the --steps prefix")
    args = ap.parse_args()
    steps = len(DOC) if args.all_steps else args.steps
    bad = check(args.artifact, args.vocab_size, DOC, steps)
    print(f"trajectory: {steps} steps, vocab {args.vocab_size}, artifact {args.artifact}")
    print(f"disallowed next-byte steps: {len(bad)} / {steps}")
    for b in bad[:40]:
        print(f"  step {b['step']}: {b['char']!r} after ...{b['prefix_tail']!r}")
    if len(bad) > 40:
        print(f"  ... and {len(bad) - 40} more")
    return 0 if not bad else 1


if __name__ == "__main__":
    sys.exit(main())
