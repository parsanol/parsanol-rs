#!/usr/bin/env python3
"""Build the tranche corpus cases from the upstream tree-sitter test/corpus
files (each grammar repo checked out at the pin in coverage/pins.json).

Usage: build_cases.py --sources DIR --out CASES.json [--langs json,go,...]
  DIR holds <language>/test/corpus/*.txt (the grammar repos' test directories).
"""
import argparse, json, os, re, sys, random

DEFAULT_LANGS = ["json", "go", "c", "java", "zig", "clojure"]

def parse_corpus(path):
    text = open(path, encoding="utf-8").read()
    # sections start with a line of 80 '='; header is 4 lines:
    # ==== \n name \n ==== \n \n ; then input up to the ---- divider; then tree.
    pat = re.compile(r"^={80}\n(.*?)\n={80}\n\n(.*?)\n-{80}\n\n(.*?)(?=\n={80}\n|\Z)", re.S | re.M)
    out = []
    for m in pat.finditer(text):
        name, inp, tree = m.group(1).strip(), m.group(2), m.group(3)
        # tree-sitter corpus input section ends with a trailing newline
        out.append((name, inp + "\n" if not inp.endswith("\n") else inp, tree.rstrip("\n")))
    return out

def mutations(text, rng, n=3):
    out = []
    data = list(text)
    if len(data) < 2:
        return out
    for i in range(n):
        d = list(data)
        kind = rng.randrange(3)
        pos = rng.randrange(len(d))
        if kind == 0:
            del d[pos]
        elif kind == 1:
            d.insert(pos, rng.choice("{}[]();,=+-*/\"' \n\t0aZ"))
        else:
            d[pos] = rng.choice("{}[]();,=+-*/\"' \n\t0aZ")
        out.append("".join(d))
    return out

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sources", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--langs", default=",".join(DEFAULT_LANGS))
    args = ap.parse_args()
    LANGS = args.langs.split(",")
    cases = []
    for lang in LANGS:
        base = os.path.join(args.sources, lang, "test/corpus")
        if not os.path.isdir(base):
            print("missing corpus", lang); continue
        rng = random.Random(1234)
        idx = 0
        for fn in sorted(os.listdir(base)):
            if not fn.endswith(".txt"): continue
            for name, inp, tree in parse_corpus(os.path.join(base, fn)):
                idx += 1
                cid = f"{lang}-{fn[:-4]}-{idx:03d}"
                valid = not re.search(r"\(ERROR|\(MISSING|\(UNEXPECTED", tree)
                cases.append({"id": cid, "lang": lang, "file": fn, "name": name,
                              "text": inp, "expected_valid": valid, "origin": "corpus"})
                if valid and len(inp) <= 20000:
                    for j, mut in enumerate(mutations(inp, rng)):
                        cases.append({"id": f"{cid}-m{j}", "lang": lang, "file": fn,
                                      "name": name + " (mutation)", "text": mut,
                                      "expected_valid": None, "origin": "mutation"})
    print("cases", len(cases), {l: sum(1 for c in cases if c['lang'] == l) for l in LANGS})
    json.dump(cases, open(args.out, "w"))

if __name__ == "__main__":
    main()
