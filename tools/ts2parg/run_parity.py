#!/usr/bin/env python3
"""Lower, compile and run the tranche parity round.

Usage: run_parity.py --grammars DIR --cases CASES.json --oracle ORACLE.json
                     --out-dir DIR [--langs json,go,...]

  DIR has <language>/grammar.json (from fetch_pack.py); --out-dir receives
  <language>.parg, artifacts/<language>.json and parity.json.
"""
import argparse, json, os, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
DEFAULT_LANGS = ["json", "go", "clojure", "zig", "java", "c"]
ROOT = HERE

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--grammars", required=True)
    ap.add_argument("--cases", required=True)
    ap.add_argument("--oracle", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--langs", default=",".join(DEFAULT_LANGS))
    ap.add_argument("--entry", default="main")
    args = ap.parse_args()
    LANGS = args.langs.split(",")
    OUT = args.out_dir
    os.makedirs(os.path.join(OUT, "artifacts"), exist_ok=True)
    import ts2parg as L
    cases = json.load(open(args.cases))
    oracle = json.load(open(args.oracle))
    parity = {}
    jobs = []
    errors = {}
    for lang in LANGS:
        try:
            src, rep = L.lower_report(os.path.join(args.grammars, lang, "grammar.json"),
                                      os.path.join(args.grammars, lang, "node-types.json"))
            if src is None:
                errors[lang] = "unsupported construct %s: %s" % (rep.get("construct"), rep.get("unsupported", [{}])[0].get("detail"))
                continue
            open(os.path.join(OUT, f"{lang}.parg"), "w").write(src)
        except Exception as ex:
            errors[lang] = f"{type(ex).__name__}: {str(ex)[:300]}"
            continue
        lcases = [{"id": c["id"], "text": c["text"]} for c in cases if c["lang"] == lang]
        jobs.append({"lang": lang, "parg": os.path.join(OUT, f"{lang}.parg"),
                     "artifact_out": os.path.join(OUT, "artifacts", f"{lang}.json"),
                     "entry": args.entry, "cases": lcases})
    for lang, err in errors.items():
        print(f"{lang}: LOWER ERROR {err}")
    jobs_path = os.path.join(OUT, "jobs.json")
    out_path = os.path.join(OUT, "results.json")
    json.dump({"jobs": jobs}, open(jobs_path, "w"))
    t0 = time.time()
    env = dict(os.environ)
    env["RUBY_THREAD_VM_STACK_SIZE"] = str(16 * 1024 * 1024)
    env["CASE_TIMEOUT"] = os.environ.get("CASE_TIMEOUT", "3")
    env["VERBOSE"] = "1"
    r = subprocess.run(["ruby", os.path.join(HERE, "parg_batch.rb"), jobs_path, out_path],
                       env=env, capture_output=True, text=True)
    print(r.stdout[-2000:])
    if r.returncode != 0:
        print("RUBY STDERR", r.stderr[-2000:])
    print("round wall %.1fs" % (time.time() - t0))
    if not os.path.exists(out_path):
        return
    results = json.load(open(out_path))
    for lang in LANGS:
        if lang not in results:
            parity[lang] = {"lowered": False, "error": errors.get(lang, "not run")}
            continue
        rec = results[lang]
        if not rec["compile"]["ok"]:
            print(f"{lang}: COMPILE ERROR {rec['compile']['error'][:400]}")
            parity[lang] = {"lowered": True, "compiled": False, "error": rec["compile"]["error"][:600]}
            continue
        res = rec["results"]
        agree = false_accept = false_reject = timeouts = errors_n = 0
        corpus_agree = corpus_n = 0
        by_origin = {}
        for c in cases:
            if c["lang"] != lang:
                continue
            o = oracle[c["id"]]["valid"]
            st = res.get(c["id"], {}).get("status")
            parg_accept = st == "accept"
            if st == "timeout": timeouts += 1
            if st == "error": errors_n += 1
            if parg_accept == o:
                agree += 1
            elif parg_accept and not o:
                false_accept += 1
            else:
                false_reject += 1
            if c["origin"] == "corpus":
                corpus_n += 1
                if parg_accept == o:
                    corpus_agree += 1
            k = c["origin"]
            a = by_origin.setdefault(k, [0, 0])
            a[1] += 1
            if parg_accept == o:
                a[0] += 1
        total = agree + false_accept + false_reject
        print(f"{lang}: agreement {agree}/{total} "
              f"(false_accept {false_accept}, false_reject {false_reject}, timeout {timeouts}, error {errors_n}) "
              f"corpus {corpus_agree}/{corpus_n} by_origin {by_origin}")
        parity[lang] = {
            "lowered": True, "compiled": True, "checksum": rec["compile"].get("checksum"),
            "cases": total, "agree": agree,
            "false_accept": false_accept, "false_reject": false_reject,
            "timeout": timeouts, "error": errors_n,
            "agreement": round(agree / total, 4) if total else None,
            "corpus_cases": corpus_n, "corpus_agree": corpus_agree,
            "corpus_agreement": round(corpus_agree / corpus_n, 4) if corpus_n else None,
            "by_origin": by_origin,
        }
    json.dump(parity, open(os.path.join(OUT, "parity.json"), "w"), indent=1, sort_keys=True)

if __name__ == "__main__":
    main()
