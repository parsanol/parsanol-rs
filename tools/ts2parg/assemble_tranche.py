#!/usr/bin/env python3
"""Assemble the committed first-tranche layout from a run_parity.py round.

Usage: assemble_tranche.py --round-dir DIR --grammars DIR --cases CASES.json \
                           --oracle ORACLE.json --pins coverage/pins.json \
                           --tranche DIR [--langs json,go,...] [--parg-dir DIR] \
                           [--date YYYY-MM-DD]

DIR (the round) holds results.json (parg_batch.rb), artifacts/<lang>.json and
<lang>.parg (or --parg-dir). Writes tranche/<language>/ with:

  <language>.parg   the generated PARG source (reviewable source of truth)
  artifact.json     the sealed compiled artifact (parsanol parg compile)
  corpus.json       corpus + mutation cases with their tree-sitter oracle labels
  parity.json       accept/reject agreement, per-case statuses, mismatches

plus tranche/manifest.json (pins, hashes, headline parity).
"""
import argparse, hashlib, json, os, shutil, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ts2parg as T  # noqa: E402

DEFAULT_LANGS = ["json", "go", "c", "java", "zig", "clojure"]


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--round-dir", required=True)
    ap.add_argument("--grammars", required=True)
    ap.add_argument("--parg-dir")
    ap.add_argument("--cases", required=True)
    ap.add_argument("--oracle", required=True)
    ap.add_argument("--pins", required=True)
    ap.add_argument("--tranche", required=True)
    ap.add_argument("--langs", default=",".join(DEFAULT_LANGS))
    ap.add_argument("--date", default="")
    args = ap.parse_args(argv)

    langs = args.langs.split(",")
    parg_dir = args.parg_dir or args.round_dir
    cases = json.load(open(args.cases, encoding="utf-8"))
    oracle = json.load(open(args.oracle, encoding="utf-8"))
    pins = json.load(open(args.pins, encoding="utf-8"))
    pin_langs = pins["languages"]
    results = json.load(open(os.path.join(args.round_dir, "results.json"), encoding="utf-8"))

    os.makedirs(args.tranche, exist_ok=True)
    manifest = {
        "schema": "parsanol-ts2parg-tranche/1",
        "tool": "tools/ts2parg",
        "date": args.date,
        "pack": {
            "name": pins.get("pack"),
            "version": pins.get("version"),
            "upstream": pins.get("upstream"),
            "tree_sitter_pin": pins.get("tree_sitter_pin"),
        },
        "oracle": "tree-sitter-language-pack %s via the tree-sitter Python binding 0.27.0"
                  " (has_error; PyPI has no 0.27.3 wheel)" % pins.get("version"),
        "corpus_source": "upstream test/corpus at each pinned rev (grammar.json sha256 "
                         "verified equal to the packed grammar)",
        "languages": {},
    }

    for lang in langs:
        if lang not in results:
            raise SystemExit("round results missing language %r" % lang)
        rec = results[lang]
        if not rec["compile"]["ok"]:
            raise SystemExit("round compile failed for %s: %s" % (lang, rec["compile"]["error"]))
        out = os.path.join(args.tranche, lang)
        os.makedirs(out, exist_ok=True)

        parg_src = os.path.join(parg_dir, lang + ".parg")
        art_src = os.path.join(args.round_dir, "artifacts", lang + ".json")
        shutil.copyfile(parg_src, os.path.join(out, lang + ".parg"))
        shutil.copyfile(art_src, os.path.join(out, "artifact.json"))

        lcases = []
        for c in cases:
            if c["lang"] != lang:
                continue
            o = oracle[c["id"]]
            lcases.append({
                "id": c["id"], "file": c.get("file"), "name": c.get("name"),
                "origin": c["origin"], "expected_valid": c.get("expected_valid"),
                "text": c["text"],
                "oracle": {"valid": o["valid"], "root": o["root"],
                           "has_error": o["has_error"], "named": o.get("named", [])},
            })
        json.dump({"language": lang, "cases": lcases},
                  open(os.path.join(out, "corpus.json"), "w", encoding="utf-8"),
                  indent=1, sort_keys=True)

        res = rec["results"]
        agree = false_accept = false_reject = timeouts = errors_n = stacks = 0
        corpus_agree = corpus_n = 0
        by_origin = {}
        statuses = {}
        mismatches = []
        for c in cases:
            if c["lang"] != lang:
                continue
            o = oracle[c["id"]]["valid"]
            st = res.get(c["id"], {}).get("status", "missing")
            statuses[c["id"]] = st
            parg_accept = st == "accept"
            if st == "timeout":
                timeouts += 1
            if st == "error":
                errors_n += 1
            if st == "stack":
                stacks += 1
            if parg_accept == o:
                agree += 1
                kind = "agree"
            elif parg_accept and not o:
                false_accept += 1
                kind = "false_accept"
            else:
                false_reject += 1
                kind = "false_reject"
            if kind != "agree":
                mismatches.append({"id": c["id"], "origin": c["origin"],
                                   "oracle_valid": o, "parg_status": st, "kind": kind})
            a = by_origin.setdefault(c["origin"], [0, 0])
            a[1] += 1
            if kind == "agree":
                a[0] += 1
            if c["origin"] == "corpus":
                corpus_n += 1
                if kind == "agree":
                    corpus_agree += 1
        total = agree + false_accept + false_reject
        parity = {
            "language": lang,
            "lowered": True,
            "compiled": True,
            "artifact_checksum": rec["compile"].get("checksum"),
            "cases": total,
            "agree": agree,
            "false_accept": false_accept,
            "false_reject": false_reject,
            "timeout": timeouts,
            "stack": stacks,
            "error": errors_n,
            "agreement": round(agree / total, 4) if total else None,
            "corpus_cases": corpus_n,
            "corpus_agree": corpus_agree,
            "corpus_agreement": round(corpus_agree / corpus_n, 4) if corpus_n else None,
            "by_origin": by_origin,
            "statuses": statuses,
            "mismatches": mismatches,
        }
        json.dump(parity, open(os.path.join(out, "parity.json"), "w", encoding="utf-8"),
                  indent=1, sort_keys=True)

        pin = pin_langs.get(lang, {})
        gpath = os.path.join(args.grammars, lang, "grammar.json")
        ntpath = os.path.join(args.grammars, lang, "node-types.json")
        entry = {
            "repo": pin.get("repo"), "rev": pin.get("rev"), "license": pin.get("license"),
            "grammar_sha256": sha256_file(gpath),
            "node_types_sha256": sha256_file(ntpath) if os.path.exists(ntpath) else None,
            "parg_sha256": sha256_file(os.path.join(out, lang + ".parg")),
            "artifact_sha256": sha256_file(os.path.join(out, "artifact.json")),
            "artifact_checksum": rec["compile"].get("checksum"),
            "cases": total, "agree": agree, "agreement": parity["agreement"],
            "corpus_cases": corpus_n, "corpus_agree": corpus_agree,
            "corpus_agreement": parity["corpus_agreement"],
        }
        if pin.get("directory"):
            entry["directory"] = pin["directory"]
        manifest["languages"][lang] = entry
        print("%s: cases %d/%d corpus %d/%d" % (lang, agree, total, corpus_agree, corpus_n))

    json.dump(manifest, open(os.path.join(args.tranche, "manifest.json"), "w", encoding="utf-8"),
              indent=1, sort_keys=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
