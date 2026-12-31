#!/usr/bin/env python3
"""Select and fetch the deterministic MaskBench sample (rs#1228).

The industry ruler is MaskBench, the isolated mask-computation benchmark
inside guidance-ai/jsonschemabench (released 2025-01-21 with
JSONSchemaBench, arXiv:2501.10868).  Its data folder holds 11,306 task
files (144 MB); a full single-threaded xgrammar pass over them is tens
of hours (the upstream README quotes ~80 minutes at 40-way parallelism),
so the receipt runs a deterministic, proportional, stratified sample and
records exactly how it was drawn.

Selection rule (seeded, content addressed, no wall-clock or RNG state):

  * the source is the git tree of guidance-ai/jsonschemabench at the
    pinned commit (COMMIT below); every task file is
    ``maskbench/data/<name>``;
  * splits are the ``<split>---<file>`` prefix (``BFCL_*`` -> BFCL,
    ``JME_*`` -> JME, otherwise the part before the first ``---``; 15
    splits, identical to the upstream README's table);
  * the sample size N is allocated proportionally to split size
    (largest remainder, at least one schema per split);
  * inside a split, files are ordered by
    sha256("<seed>:<filename>") ascending and the first k are taken.

The committed manifest records, per selected file, its git blob sha1,
byte size and sha256, plus the pinned commit and the full dataset
inventory (file count, total bytes).  ``fetch`` materialises the files
from raw.githubusercontent.com (or a local clone) and verifies every
sha256.

Usage:

    # rebuild the manifest from the GitHub tree (needs network, or a
    # saved `git/trees/<commit>?recursive=1` JSON via --tree)
    python3 maskbench_sample.py select --n 200 \\
        --out benchmarks/published/maskbench/manifest-200.json

    # download the sample and verify the hashes
    python3 maskbench_sample.py fetch \\
        --manifest benchmarks/published/maskbench/manifest-200.json \\
        --out-dir ~/src/parsanol/scratch/maskbench-data

    # ... or copy it out of an existing clone of jsonschemabench
    python3 maskbench_sample.py fetch \\
        --manifest benchmarks/published/maskbench/manifest-200.json \\
        --from-clone ~/src/parsanol/scratch/js-6-1-data/jsonschemabench \\
        --out-dir ~/src/parsanol/scratch/rs-6-2-maskbench/sample/data
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import math
import os
import sys
import urllib.request

REPO = "guidance-ai/jsonschemabench"
COMMIT = "9a94995b9279ae3af3aed4b2629172790b968d14"
DATA_PREFIX = "maskbench/data/"
SEED = "parsanol/maskbench-6-2/2026-12-31"
TREE_URL = "https://api.github.com/repos/{repo}/git/trees/{commit}?recursive=1"
RAW_URL = "https://raw.githubusercontent.com/{repo}/{commit}/{path}"


def split_of(name: str) -> str:
    """The upstream README's split label for a task filename."""
    if "---" in name:
        return name.split("---", 1)[0]
    if name.startswith("BFCL"):
        return "BFCL"
    if name.startswith("JME"):
        return "JME"
    return name.split("_", 1)[0]


def fetch_tree(commit: str = COMMIT) -> dict:
    url = TREE_URL.format(repo=REPO, commit=commit)
    with urllib.request.urlopen(url, timeout=60) as resp:
        return json.load(resp)


def task_entries(tree: dict) -> dict[str, dict]:
    """name -> git tree entry for every MaskBench task file."""
    out = {}
    for entry in tree["tree"]:
        path = entry["path"]
        if path.startswith(DATA_PREFIX) and path.endswith(".json"):
            out[path[len(DATA_PREFIX):]] = entry
    return out


def allocate(counts: dict[str, int], n: int) -> dict[str, int]:
    """Proportional allocation, largest remainder, at least one per split."""
    total = sum(counts.values())
    exact = {s: c * n / total for s, c in counts.items()}
    alloc = {s: max(1, int(math.floor(v))) for s, v in exact.items()}
    while sum(alloc.values()) > n:
        # take back from the split most over its exact share, never below 1
        s = max(
            (s for s in alloc if alloc[s] > 1),
            key=lambda s: alloc[s] - exact[s],
        )
        alloc[s] -= 1
    remainder = {s: exact[s] - alloc[s] for s in alloc}
    while sum(alloc.values()) < n:
        s = max(remainder, key=lambda s: remainder[s])
        alloc[s] += 1
        remainder[s] -= 1
    return alloc


def select(names: list[str], n: int, seed: str = SEED) -> dict[str, int]:
    """The per-split quota and the deterministic pick (returns name -> split)."""
    by_split: dict[str, list[str]] = collections.defaultdict(list)
    for name in names:
        by_split[split_of(name)].append(name)
    alloc = allocate({s: len(v) for s, v in by_split.items()}, n)
    picked: dict[str, str] = {}
    for split, members in sorted(by_split.items()):
        ranked = sorted(
            members,
            key=lambda m: hashlib.sha256(f"{seed}:{m}".encode("utf-8")).hexdigest(),
        )
        for name in ranked[: alloc[split]]:
            picked[name] = split
    return picked


def git_blob_sha1(data: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def read_local_file(path: str, name: str) -> bytes:
    with open(os.path.join(path, DATA_PREFIX, name), "rb") as fh:
        return fh.read()


def fetch_remote_file(name: str, commit: str = COMMIT) -> bytes:
    url = RAW_URL.format(repo=REPO, commit=commit, path=DATA_PREFIX + name)
    with urllib.request.urlopen(url, timeout=120) as resp:
        return resp.read()


def cmd_select(args: argparse.Namespace) -> int:
    if args.tree:
        with open(args.tree) as fh:
            tree = json.load(fh)
    else:
        tree = fetch_tree(args.commit)
    if tree.get("truncated"):
        print("error: the git tree listing is truncated", file=sys.stderr)
        return 1
    entries = task_entries(tree)
    names = sorted(entries)
    picked = select(names, args.n, args.seed)
    files = []
    for name in sorted(picked):
        if args.clone:
            data = read_local_file(args.clone, name)
        else:
            data = fetch_remote_file(name, args.commit)
        blob = git_blob_sha1(data)
        if name in entries and blob != entries[name]["sha"]:
            print(
                f"error: {name}: blob sha1 {blob} does not match the tree "
                f"({entries[name]['sha']}) at commit {args.commit}",
                file=sys.stderr,
            )
            return 1
        files.append(
            {
                "name": name,
                "split": picked[name],
                "size": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
                "blob_sha1": blob,
            }
        )
    manifest = {
        "source": {
            "repo": f"https://github.com/{REPO}",
            "commit": args.commit,
            "path": DATA_PREFIX,
            "total_files": len(names),
            "total_bytes": sum(e.get("size", 0) for e in entries.values()),
        },
        "selection": {
            "rule": (
                "proportional stratified sample by split (largest remainder, "
                "min 1 per split); within a split, ascending "
                "sha256('<seed>:<filename>')"
            ),
            "seed": args.seed,
            "seed_formula": "sha256(seed + ':' + filename)",
            "n": len(files),
        },
        "files": files,
    }
    with open(args.out, "w") as fh:
        json.dump(manifest, fh, indent=1)
        fh.write("\n")
    splits = collections.Counter(f["split"] for f in files)
    print(
        f"wrote {args.out}: {len(files)} of {len(names)} tasks, "
        f"{sum(f['size'] for f in files)} bytes; splits: "
        + ", ".join(f"{s}={n}" for s, n in sorted(splits.items()))
    )
    return 0


def cmd_fetch(args: argparse.Namespace) -> int:
    with open(args.manifest) as fh:
        manifest = json.load(fh)
    commit = manifest["source"]["commit"]
    os.makedirs(args.out_dir, exist_ok=True)
    for f in manifest["files"]:
        target = os.path.join(args.out_dir, f["name"])
        if os.path.exists(target):
            with open(target, "rb") as fh:
                existing = fh.read()
            if hashlib.sha256(existing).hexdigest() == f["sha256"]:
                continue
        if args.from_clone:
            data = read_local_file(args.from_clone, f["name"])
        else:
            data = fetch_remote_file(f["name"], commit)
        got = hashlib.sha256(data).hexdigest()
        if got != f["sha256"]:
            print(
                f"error: {f['name']}: sha256 {got} != manifest {f['sha256']}",
                file=sys.stderr,
            )
            return 1
        with open(target, "wb") as fh:
            fh.write(data)
    print(f"fetched {len(manifest['files'])} tasks into {args.out_dir}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)

    sel = sub.add_parser("select", help="write the deterministic sample manifest")
    sel.add_argument("--n", type=int, default=200)
    sel.add_argument("--seed", default=SEED)
    sel.add_argument("--commit", default=COMMIT)
    sel.add_argument("--tree", default=None, help="saved git tree JSON")
    sel.add_argument("--clone", default=None, help="local jsonschemabench clone")
    sel.add_argument("--out", required=True)
    sel.set_defaults(func=cmd_select)

    fet = sub.add_parser("fetch", help="download and verify the sample files")
    fet.add_argument("--manifest", required=True)
    fet.add_argument("--out-dir", required=True)
    fet.add_argument("--from-clone", default=None)
    fet.set_defaults(func=cmd_fetch)

    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
