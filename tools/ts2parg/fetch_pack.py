#!/usr/bin/env python3
"""Fetch src/grammar.json (+ src/node-types.json) for every language pinned in
coverage/pins.json into <out>/<language>/ so `ts2parg census` can run offline.

Provenance: coverage/pins.json is generated from the tree-sitter-language-pack
2.4.0 metadata (sources/language_definitions.json + sources/grammars.lock.json,
fetched 2026-12-31); each language pins the upstream repository and commit.
Files that upstream does not commit (generated at build time) are recorded by
the census as `unavailable`.
"""
import argparse
import concurrent.futures as cf
import json
import os
import sys
import time
import urllib.error
import urllib.request


def raw_url(repo, rev, directory, name):
    path = f"{directory}/src/{name}" if directory else f"src/{name}"
    if "github.com" in repo:
        r = repo.split("github.com/")[1].rstrip("/").split("/")
        return f"https://raw.githubusercontent.com/{r[0]}/{r[1]}/{rev}/{path}"
    if "gitlab.com" in repo:
        r = repo.split("gitlab.com/")[1].rstrip("/")
        return f"https://gitlab.com/{r}/-/raw/{rev}/{path}"
    if "git.sr.ht" in repo:
        r = repo.split("git.sr.ht/")[1].rstrip("/")
        return f"https://git.sr.ht/{r}/blob/{rev}/{path}"
    return None


def fetch(lang, entry, out, name):
    repo, rev, directory = entry["repo"], entry["rev"], entry.get("directory")
    dest = os.path.join(out, lang, name)
    if os.path.exists(dest) and os.path.getsize(dest) > 0:
        return lang, name, "cached", os.path.getsize(dest)
    url = raw_url(repo, rev, directory, name)
    if url is None:
        return lang, name, "no-url", 0
    last = None
    for attempt in range(3):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "parsanol-ts2parg-fetch/1"})
            with urllib.request.urlopen(req, timeout=60) as r:
                data = r.read()
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            tmp = dest + ".tmp"
            open(tmp, "wb").write(data)
            os.replace(tmp, dest)
            return lang, name, "ok", len(data)
        except urllib.error.HTTPError as ex:
            last = f"HTTP {ex.code}"
            if ex.code in (403, 404):
                break
            time.sleep(1 + attempt * 2)
        except Exception as ex:
            last = f"{type(ex).__name__}: {ex}"
            time.sleep(1 + attempt * 2)
    return lang, name, f"ERR {last}", 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pins", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--workers", type=int, default=12)
    ap.add_argument("--node-types", action="store_true", help="also fetch node-types.json")
    args = ap.parse_args()
    pins = json.load(open(args.pins, encoding="utf-8"))
    langs = pins["languages"] if "languages" in pins else pins
    jobs = [(lang, entry, args.out, "grammar.json") for lang, entry in langs.items()]
    if args.node_types:
        jobs += [(lang, entry, args.out, "node-types.json") for lang, entry in langs.items()]
    results = []
    with cf.ThreadPoolExecutor(max_workers=args.workers) as pool:
        for res in pool.map(lambda a: fetch(*a), jobs):
            results.append(res)
    from collections import Counter
    counts = Counter(r[2].split(" ")[0] for r in results)
    print(dict(counts))
    return 0


if __name__ == "__main__":
    sys.exit(main())
