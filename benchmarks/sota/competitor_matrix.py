#!/usr/bin/env python3
"""The competitor-matrix completion (rs#735, SOTA-2028/4).

Fills the matrix cells the throughput receipt left open:

  recovery    — ANTLR's DefaultErrorStrategy (its automatic recovery) over the
                corrupted json corpus, scored with the tree-sitter accounting:
                bytes under NON-ErrorNode leaves past the corruption site.
                Lark: documented NA below.
  incremental — ANTLR and Lark have no old-tree reuse; the honest row is the
                full-reparse-per-edit floor: every keystroke of the doc0 trace
                re-parses the whole document.
  memory/load — peak RSS and grammar/artifact load time per engine, one
                subprocess per engine for isolation.

Lark recovery cell (documented NA, per the matrix law): Lark 1.3.1 raises
UnexpectedInput/UnexpectedCharacters and offers no automatic error
recovery — no partial tree, no resync, no skip spans. The only "recovery"
path is the interactive parser's manual resume loops, which would be OUR
algorithm running on Lark's puppet, not Lark's recovery. The cell stays NA
rather than measure a harness we wrote ourselves.

Usage:
  python3 competitor_matrix.py recovery-antlr <corrupted-dir> <manifest> [<parsanol-recovery-rows>]
  python3 competitor_matrix.py incremental <trace.json> <doc.json>
  python3 competitor_matrix.py load
"""
import json
import resource
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


# --- the ANTLR recovery leg ------------------------------------------------


def recovery_antlr(corrupted_dir: str, manifest_path: str):
    sys.path.insert(0, str(HERE / "runners/antlr"))
    from antlr4 import CommonTokenStream, InputStream

    from JSONLexer import JSONLexer
    from JSONParser import JSONParser

    class FirstError:
        """Records the first syntax error's offset; counts ErrorNodes."""

        def __init__(self):
            self.first_offset = None

        def syntaxError(self, recognizer, offendingSymbol, line, column, msg, e):
            if self.first_offset is None and offendingSymbol is not None:
                self.first_offset = offendingSymbol.start

    def walk_bytes(node, is_error_leaf, out):
        """Bytes under non-ErrorNode leaves (the tree-sitter accounting)."""
        from antlr4.tree.Tree import ErrorNodeImpl, TerminalNode

        if isinstance(node, ErrorNodeImpl):
            return
        if isinstance(node, TerminalNode):
            out.append(node.symbol.start, )
            out.append(node.symbol.stop)
            return
        for i in range(node.getChildCount()):
            walk_bytes(node.getChild(i), is_error_leaf, out)

    manifest = json.loads(Path(manifest_path).read_text())
    rows = []
    for case in manifest["cases"]:
        path = Path(corrupted_dir) / case["file"]
        text = path.read_text()
        site = case["corruption_sites"][0]
        lexer = JSONLexer(InputStream(text))
        err = FirstError()
        lexer.removeErrorListeners()
        lexer.addErrorListener(err)
        parser = JSONParser(CommonTokenStream(lexer))
        parser.removeErrorListeners()
        parser.addErrorListener(err)
        try:
            tree = parser.json()
            spans = []
            walk_bytes(tree, True, spans)
            covered = 0
            i = 0
            while i + 1 < len(spans):
                start, stop = spans[i], spans[i + 1]
                if start >= site:
                    covered += max(0, stop - start + 1)
                i += 2
            suffix = len(text) - site
            coverage = min(covered / suffix, 1.0) if suffix > 0 else 1.0
            diag = err.first_offset - site if err.first_offset is not None else None
            rows.append(
                {
                    "file": case["file"],
                    "class": case["class"],
                    "coverage": coverage,
                    "first_error": err.first_offset,
                    "diag_distance": abs(diag) if diag is not None else None,
                }
            )
        except Exception as exc:  # recovery aborted the parse
            rows.append(
                {"file": case["file"], "class": case["class"], "coverage": None,
                 "error": repr(exc)[:80]}
            )
    defined = [r for r in rows if r.get("coverage") is not None]
    diags = [r["diag_distance"] for r in defined if r["diag_distance"] is not None]
    covs = [r["coverage"] for r in defined]
    print(f"ANTLR recovery (DefaultErrorStrategy, ErrorNode accounting):")
    print(f"  cases: {len(rows)}; defined: {len(defined)}; aborted: {len(rows) - len(defined)}")
    if covs:
        print(f"  mean suffix coverage: {sum(covs) / len(covs) * 100:.1f}%")
    if diags:
        print(f"  mean diagnostic distance: {sum(diags) / len(diags):.0f} bytes "
              f"over {len(diags)} reported-error cases ({len(rows) - len(diags)} without an error position)")
    if len(sys.argv) > 4:
        # Paired with the parsanol recovery runner's rows (the same
        # reported-error rule on both sides; clean parses pair with
        # nothing). The parsanol fail rows are `name len covered false
        # first_err spans`.
        par = {}
        for line in Path(sys.argv[4]).read_text().splitlines():
            parts = line.split()
            if len(parts) >= 5 and parts[3] == "false":
                par[parts[0]] = int(parts[4])
        sites = {c["file"]: min(c["corruption_sites"]) for c in manifest["cases"]}
        pairs = [
            (r["diag_distance"], abs(par[r["file"]] - sites[r["file"]]))
            for r in defined
            if r["diag_distance"] is not None and r["file"] in par
        ]
        if pairs:
            print(f"  paired, parsanol reported too ({len(pairs)} cases): "
                  f"ANTLR {sum(a for a, _ in pairs) / len(pairs):.0f} / "
                  f"parsanol {sum(p for _, p in pairs) / len(pairs):.0f} bytes")


# --- the incremental leg (full-reparse floor) -------------------------------


def _lark_parser():
    from lark import Lark

    GRAMMAR = r"""
?start: value
?value: object | array | string | SIGNED_NUMBER -> number
      | "true" -> true | "false" -> false | "null" -> null
?array:  "[" [value ("," value)*] "]"
?object: "{" [pair ("," pair)*] "}"
pair:    string ":" value
string:  ESCAPED_STRING
%import common.ESCAPED_STRING
%import common.SIGNED_NUMBER
%ignore /[\t \f\r\n]+/
"""
    return Lark(GRAMMAR, parser="lalr", start="start")


def incremental(engine: str, trace_path: str, doc_path: str):
    trace = json.loads(Path(trace_path).read_text())
    base = Path(doc_path).read_text()
    edits = trace.get("edits", trace if isinstance(trace, list) else [])
    if engine == "lark":
        parser = _lark_parser()
        def parse(text):
            parser.parse(text)
    else:
        sys.path.insert(0, str(HERE / "runners/antlr"))
        from antlr4 import CommonTokenStream, InputStream

        from JSONLexer import JSONLexer
        from JSONParser import JSONParser

        def parse(text):
            p = JSONParser(CommonTokenStream(JSONLexer(InputStream(text))))
            p.json()

    # Validity: the clean doc parses.
    parse(base)
    # The full-reparse floor: every keystroke re-parses the whole doc.
    times = []
    for edit in edits:
        off = edit["pos"]
        old_len = edit.get("del", 0)
        new_text = edit.get("text", "")
        text = base[:off] + new_text + base[off + old_len:]
        base = text
        t0 = time.perf_counter_ns()
        try:
            parse(text)
        except Exception:
            pass  # mid-trace invalid states are the workload's shape
        times.append(time.perf_counter_ns() - t0)
    times.sort()
    n = len(times)
    print(
        f"{engine} incremental (full-reparse floor): steps {n} "
        f"p50 {times[n // 2] / 1000:.0f} us p95 {times[int(n * 0.95)] / 1000:.0f} us"
    )


# --- the memory/load leg ----------------------------------------------------


LOAD_SNIPPET = {
    "parsanol": (
        "import time, resource, sys;"
        "t0=time.perf_counter_ns();"
        "import parsanol;"
        "a=parsanol.PargArtifact(open(sys.argv[1]).read());"
        "list(a.entry_names());"
        "print(time.perf_counter_ns()-t0, resource.getrusage(resource.RUSAGE_SELF).ru_maxrss//1024)"
    ),
    "lark": (
        "import time, resource, sys;"
        "sys.path.insert(0, 'benchmarks/sota');"
        "from competitor_matrix import _lark_parser;"
        "t0=time.perf_counter_ns();"
        "_lark_parser();"
        "print(time.perf_counter_ns()-t0, resource.getrusage(resource.RUSAGE_SELF).ru_maxrss//1024)"
    ),
    "antlr": (
        "import time, resource, sys;"
        "sys.path.insert(0, 'benchmarks/sota/runners/antlr');"
        "t0=time.perf_counter_ns();"
        "import antlr4;"
        "from JSONLexer import JSONLexer;"
        "from JSONParser import JSONParser;"
        "print(time.perf_counter_ns()-t0, resource.getrusage(resource.RUSAGE_SELF).ru_maxrss//1024)"
    ),
}


def load():
    artifact = str(HERE / "json-artifact.json")
    results = {}
    for engine, snippet in LOAD_SNIPPET.items():
        out = subprocess.run(
            [sys.executable, "-c", snippet, artifact],
            capture_output=True, text=True,
        )
        if out.returncode != 0:
            results[engine] = None
            print(f"{engine}: FAILED {out.stderr[-120:]}", file=sys.stderr)
            continue
        ns, rss = out.stdout.split()
        results[engine] = (int(ns), int(rss))

    # tree-sitter: the node runner reports parse ns only (no load-time
    # metric) — its cell is measured by wrapping the runner's require
    # phase in a node -e timing probe.
    ts_snippet = (
        "const t0=process.hrtime.bigint();"
        "require('tree-sitter');require('tree-sitter-json');"
        "const t1=process.hrtime.bigint();"
        "console.log(Number(t1-t0), process.memoryUsage().rss);"
    )
    ts = subprocess.run(
        ["node", "-e", ts_snippet],
        capture_output=True, text=True, cwd=str(HERE),
    )
    if ts.returncode == 0 and ts.stdout.strip():
        ns, rss = ts.stdout.split()
        results["tree-sitter"] = (int(ns), int(rss) // 1024)
    else:
        results["tree-sitter"] = None

    print("| engine | grammar/artifact load | peak RSS MB |")
    print("|---|---|---|")
    for engine, v in results.items():
        if v is None:
            print(f"| {engine} | FAILED | — |")
            continue
        ns, rss = v
        print(f"| {engine} | {ns / 1000:.0f} us | {rss / 1024:.1f} |")


def main():
    cmd = sys.argv[1]
    if cmd == "recovery-antlr":
        recovery_antlr(sys.argv[2], sys.argv[3])
    elif cmd == "incremental":
        incremental(sys.argv[2], sys.argv[3], sys.argv[4])
    elif cmd == "load":
        load()
    else:
        print(__doc__)
        sys.exit(2)


if __name__ == "__main__":
    main()
