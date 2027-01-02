#!/usr/bin/env python3
"""Shape parity for the `--shape-captures` profile (the 1:1 mapping case).

Usage: shape_parity.py --grammar GRAMMAR.json --node-types NT.json \
                       --cases CASES.json --oracle ORACLE.json \
                       --lang json --out SHAPE.json

Lower one grammar with the shape-capture profile, compile and parse its valid
corpus cases (shape_batch.rb), and compare the normalized capture preorder to
the tree-sitter oracle's named-node preorder (`oracle[cid]["named"]`):

  exact                  identical named-node sequence
  ignoring_named_extras  identical after dropping tree-sitter named extras
                         (e.g. `comment`), which PARG lowering glues as
                         capture-free trivia

Writes SHAPE.json (summary + per-case comparison) and SHAPE.parg beside it.
"""
import argparse, json, os, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ts2parg as T  # noqa: E402


def first_diff(a, b):
    for i, (x, y) in enumerate(zip(a, b)):
        if x != y:
            return {"index": i, "ours": x, "oracle": y}
    if len(a) != len(b):
        return {"index": min(len(a), len(b)), "ours": a[len(b):][:6],
                "oracle": b[len(a):][:6]}
    return None


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--grammar", required=True)
    ap.add_argument("--node-types")
    ap.add_argument("--cases", required=True)
    ap.add_argument("--oracle", required=True)
    ap.add_argument("--lang", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args(argv)

    grammar = json.load(open(args.grammar, encoding="utf-8"))
    nt = None
    if args.node_types and os.path.exists(args.node_types):
        nt = json.load(open(args.node_types, encoding="utf-8"))
    src, rep = T.lower_report(args.grammar, args.node_types, shape_captures=True)
    summary = {"language": args.lang, "profile": "shape-captures",
               "lowered": src is not None}
    if src is None:
        summary["error"] = "unsupported construct %s: %s" % (
            rep.get("construct"), rep.get("unsupported", [{}])[0].get("detail"))
        json.dump({"summary": summary, "cases": {}}, open(args.out, "w"), indent=1, sort_keys=True)
        print(json.dumps(summary, indent=1))
        return 1

    oracle = json.load(open(args.oracle, encoding="utf-8"))
    cases = [c for c in json.load(open(args.cases, encoding="utf-8"))
             if c["lang"] == args.lang and c["origin"] == "corpus"
             and oracle[c["id"]]["valid"]]
    parg_path = os.path.splitext(args.out)[0] + ".parg"
    open(parg_path, "w", encoding="utf-8").write(src)

    with tempfile.TemporaryDirectory(prefix="ts2parg-shape-") as d:
        cpath = os.path.join(d, "cases.json")
        json.dump([{"id": c["id"], "text": c["text"]} for c in cases], open(cpath, "w"))
        opath = os.path.join(d, "out.json")
        env = dict(os.environ)
        env["RUBY_THREAD_VM_STACK_SIZE"] = str(16 * 1024 * 1024)
        env.setdefault("CASE_TIMEOUT", "3")
        r = subprocess.run(["ruby", os.path.join(HERE, "shape_batch.rb"), parg_path, cpath, opath],
                           env=env, capture_output=True, text=True)
        if r.returncode != 0:
            summary["error"] = "shape_batch.rb failed: " + r.stderr[-400:]
            json.dump({"summary": summary, "cases": {}}, open(args.out, "w"), indent=1, sort_keys=True)
            print(json.dumps(summary, indent=1))
            return 1
        got = json.load(open(opath, encoding="utf-8"))

    hidden = T.shape_hidden_types(grammar)
    extras = T.shape_named_extras(grammar, nt)
    per = {}
    exact = ignoring = 0
    for c in cases:
        rec = got.get(c["id"])
        o = oracle[c["id"]]["named"]
        entry = {}
        if not rec or not rec.get("ok"):
            entry["ok"] = False
            entry["error"] = (rec or {}).get("error", "missing")
        else:
            ours = T.shape_normalize(rec["types"], hidden)
            stripped = [t for t in o if t not in extras]
            entry["ok"] = True
            entry["exact"] = ours == o
            entry["ignoring_named_extras"] = ours == stripped
            entry["ours"] = len(ours)
            entry["oracle"] = len(o)
            entry["oracle_named_extras"] = len(o) - len(stripped)
            if not entry["ignoring_named_extras"]:
                entry["first_diff"] = first_diff(ours, stripped)
            exact += entry["exact"]
            ignoring += entry["ignoring_named_extras"]
        per[c["id"]] = entry

    summary.update({
        "cases": len(cases),
        "exact": exact,
        "ignoring_named_extras": ignoring,
        "hidden_types": sorted(hidden),
        "named_extras": sorted(extras),
        "errors": sum(1 for e in per.values() if not e.get("ok")),
    })
    json.dump({"summary": summary, "cases": per}, open(args.out, "w"), indent=1, sort_keys=True)
    print(json.dumps(summary, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
