#!/usr/bin/env python3
"""Label every case with the tree-sitter oracle (tree-sitter-language-pack
2.4.0, tree-sitter 0.27.0 python binding — PyPI has no 0.27.3 wheel).

Usage: oracle_dump.py --cases CASES.json --out ORACLE.json
Writes: id -> {valid, root, has_error, named}.
"""
import argparse, json, os, sys, time
import tree_sitter, tree_sitter_language_pack as pack

def named_sexp(node, depth=0, out=None):
    """Preorder list of named node types (ERROR/MISSING included)."""
    if out is None: out = []
    out.append("MISSING" if node.is_missing else ("ERROR" if node.type == "ERROR" else node.type))
    for c in node.named_children:
        named_sexp(c, depth+1, out)
    return out

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    cases = json.load(open(args.cases))
    parsers = {}
    out = {}
    t0 = time.time()
    for i, c in enumerate(cases):
        lang = c["lang"]
        if lang not in parsers:
            parsers[lang] = tree_sitter.Parser(pack.get_language(lang))
        p = parsers[lang]
        src = c["text"].encode("utf-8")
        t = p.parse(src)
        r = t.root_node
        out[c["id"]] = {
            "valid": not r.has_error,
            "root": r.type,
            "has_error": r.has_error,
            "named": named_sexp(r)[:200],
        }
        if (i+1) % 250 == 0:
            print(i+1, "elapsed %.1fs" % (time.time()-t0), flush=True)
    json.dump(out, open(args.out, "w"))
    agree = sum(1 for c in cases if c["expected_valid"] is not None and c["expected_valid"] == out[c["id"]]["valid"])
    total = sum(1 for c in cases if c["expected_valid"] is not None)
    print("oracle labelled", len(out), "corpus expected agreement %d/%d" % (agree, total))
    for lang in ["json","go","c","java","zig","clojure"]:
        ids = [c["id"] for c in cases if c["lang"] == lang]
        valid = sum(1 for i in ids if out[i]["valid"])
        print(f"  {lang}: {valid}/{len(ids)} valid")

if __name__ == "__main__":
    main()
