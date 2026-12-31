#!/usr/bin/env python3
"""The MaskBench ruler harness (rs#1228, SOTA-2028 sixth edition / 2).

MaskBench is the isolated mask-computation benchmark inside
guidance-ai/jsonschemabench (released 2025-01-21 with JSONSchemaBench,
arXiv:2501.10868): 11,306 JSON Schema task files, a 128,256-token Llama
3.1 vocabulary, reporting Time To First Mask (TTFM) and Time Between
Masks (TBM).  This harness consumes MaskBench task files

    {"description": ..., "meta": {...}, "schema": {...},
     "tests": [{"valid": bool, "data": <JSON value>}, ...]}

and replicates maskbench/maskbench/runner.py's semantics:

  TTFM  grammar compilation for the schema (`compile_grammar`); a
        compile that raises is a compile error and contributes no TTFM
        sample.
  TBM   one per-token step: compute the mask for the current prefix,
        then commit the instance's next token (upstream times
        `compute_mask()` + `commit_token()` together).

Validity is counted next to the latency, exactly as upstream:
  - a valid instance must be accepted token-by-token (else a validation
    error);
  - an invalid instance must be rejected at some token (else an
    invalidation error);
  - a schema "passes" when it compiles and has no validation error.

Engines (one subprocess per engine per leg for RSS isolation):
  parsanol   — the published wheel: `mask_open(artifact, entry, vocab)`
               over a PARG artifact lowered from the task's JSON Schema
               by the pluggable lowering hook (rs#1227,
               `--parsanol-lowering`); or the grammar lane's own PARG
               artifact directly.
  xgrammar   — 0.2.9: `GrammarCompiler.compile_json_schema(schema,
               any_whitespace=False, strict_mode=True)` (the upstream
               XgrEngine default) + `GrammarMatcher`.
  llguidance — 1.11.0: `LLMatcher(tok, {"grammars": [{"json_schema":
               schema}]})` + `fill_next_token_bitmask` / `consume_token`
               (the upstream LlgEngine).

Tokenization: MaskBench's default tokenizer is
unsloth/Meta-Llama-3.1-8B-Instruct (128,256 ids).  We load its
tokenizer.json + config.json directly through `tokenizers` (no
transformers import), and construct each engine's tokenizer info from
the same vocabulary: xgrammar gets the `TokenizerInfo` that
`from_huggingface` would build (BYTE_LEVEL, add_prefix_space=False,
stop [128009], verified equal by `--self-check`), llguidance gets
`LLTokenizer(tokenizer.json, eos_token=128009)`.

Two lanes:
  maskbench  the MaskBench task files (JSON Schema tasks).
  grammar    PARG conformance artifacts with embedded accept/reject
             tests, lowered to the competitors through `export_grammar`
             (xgrammar EBNF / llguidance Lark) — the export + mask wire
             lane that runs before the JSON Schema lowering lands.  The
             exported text is adapted mechanically where the targets
             demand it (xgrammar EBNF root_rule_name; llguidance Lark:
             `/.../`-wrapped classes, escaped U+10FFFF and `/`) — see
             adapt_lark_for_llguidance / xgrammar_root_rule and the
             receipt's findings.

Usage (from the repository root):

    # one leg of xgrammar over the committed deterministic sample
    python3 benchmarks/published/maskbench_bench.py --lane maskbench \\
        --data-dir ~/src/parsanol/scratch/rs-6-2-maskbench/sample/data \\
        --manifest benchmarks/published/maskbench/manifest-200.json \\
        --tokenizer-dir ~/src/parsanol/scratch/rs-6-2-maskbench/tokenizer \\
        --engines xgrammar,llguidance --legs 2 --out-json results.json

Output: a JSON document with every leg's per-task record (TTFM in wall
and thread-CPU nanoseconds, every per-token TBM sample, per-test
acceptance, compile errors), the host metadata and the load averages
around every leg.  Aggregate tables are produced by maskbench_report.py.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import subprocess
import sys
import time
from importlib.metadata import PackageNotFoundError
from importlib.metadata import version as pkg_version

HERE = os.path.dirname(os.path.abspath(__file__))
TOKENIZER_REPO = "unsloth/Meta-Llama-3.1-8B-Instruct"

# --- the export dialect adaptations (grammar lane) --------------------------

_LARK_CLASS = re.compile(r"\[[^\[\]]*\]")


def adapt_lark_for_llguidance(lark: str) -> str:
    """Make parsanol's exported llguidance Lark consumable by llguidance
    1.11.0.  The export writes character classes bare (``[\\x61-\\x7a]``);
    llguidance's Lark lexes regexes only inside ``/.../``, rejects the
    literal U+10FFFF character the export emits as a range endpoint, and
    a bare ``/`` inside ``/.../`` would close the regex.  The
    transformation is mechanical: wrap every class in ``/.../``, spell
    U+10FFFF as ``\\x{10FFFF}`` and ``/`` as ``\\x2f``.  The receipt
    records that the exported text is not directly consumable and names
    the remaining gaps (dotted rule names, single-char lexeme loops)."""
    return _LARK_CLASS.sub(
        lambda m: "/"
        + m.group(0)
        .replace("\U0010ffff", r"\x{10FFFF}")
        .replace("/", r"\x2f")
        + "/",
        lark,
    )


def xgrammar_root_rule(ebnf: str) -> str:
    """The rules name the root ``<entry>_entry`` (the first rule);
    xgrammar's ``compile_grammar(ebnf)`` defaults ``root_rule_name`` to
    "root", so pass it explicitly."""
    return ebnf.split(" ::=", 1)[0].strip()


# --- clocks -----------------------------------------------------------------

def _now_ns() -> tuple[int, int]:
    """(wall ns, calling-thread CPU ns).  The wall clock is MaskBench's
    `time.monotonic()`; the thread-CPU clock is the load-robust
    comparator the loaded-host receipts publish alongside it."""
    return time.perf_counter_ns(), time.thread_time_ns()


# --- tasks ------------------------------------------------------------------

def load_maskbench_task(path: str) -> dict:
    """One MaskBench task file: schema, tests, meta, sha256, name."""
    with open(path, "rb") as fh:
        raw = fh.read()
    task = json.loads(raw)
    return {
        "name": os.path.basename(path),
        "sha256": hashlib.sha256(raw).hexdigest(),
        "description": task.get("description", ""),
        "meta": task.get("meta") or {},
        "schema": task["schema"],
        "tests": task.get("tests") or [],
    }


def instance_text(data) -> str:
    """MaskBench's instance serialization (runner.py): compact, no
    ASCII escaping."""
    return json.dumps(data, indent=None, ensure_ascii=False)


# --- tokenizer --------------------------------------------------------------

class TokenizerBundle:
    """The MaskBench tokenizer, loaded without importing transformers.

    Reads tokenizer.json (the fast-tokenizer vocabulary and BPE),
    config.json (vocab_size = 128256, eos_token_id = 128009) and
    keeps the raw vocabulary mapping `get_vocab()` would return (model
    vocab plus the 256 added tokens)."""

    def __init__(self, tokenizer_dir: str):
        from tokenizers import Tokenizer

        self.dir = os.path.abspath(tokenizer_dir)
        with open(os.path.join(self.dir, "tokenizer.json"), "rb") as fh:
            raw = fh.read()
        self.tokenizer_json_sha256 = hashlib.sha256(raw).hexdigest()
        self.tok = Tokenizer.from_file(os.path.join(self.dir, "tokenizer.json"))
        with open(os.path.join(self.dir, "config.json")) as fh:
            self.config = json.load(fh)
        self.vocab_size = int(self.config["vocab_size"])
        self.eos_token_id = int(self.config["eos_token_id"])
        data = json.loads(raw)
        vocab = dict(data["model"]["vocab"])
        for added in data.get("added_tokens", []):
            vocab[added["content"]] = int(added["id"])
        self.vocab_by_id: dict[int, str] = {i: "" for i in range(self.vocab_size)}
        for token, idx in vocab.items():
            if 0 <= idx < self.vocab_size:
                self.vocab_by_id[idx] = token
        self.added_token_ids = sorted(
            int(a["id"]) for a in data.get("added_tokens", [])
        )
        self._decoded_cache: list[str] | None = None

    def encode(self, text: str) -> list[int]:
        return self.tok.encode(text, add_special_tokens=False).ids

    def decoded_vocab(self) -> list[tuple[int, str]]:
        """The (token id, decoded text) vocabulary a parsanol mask session
        takes: `tokenizers.Tokenizer.decode([id])` per id — the decoded
        text contract of the published `parsanol.contrib.vllm` adapter.

        Llama 3.1 is byte-level BPE: 1,352 of the 128,256 ids decode to
        byte sequences that are not valid UTF-8 alone (the byte-fallback
        tokens); decode() renders them with U+FFFD.  The receipt names
        the count and checks whether any instance trajectory contains
        one."""
        if self._decoded_cache is None:
            decode = self.tok.decode
            self._decoded_cache = [
                decode([i], skip_special_tokens=False) for i in range(self.vocab_size)
            ]
        return [(i, self._decoded_cache[i]) for i in range(self.vocab_size)]

    def vocab_wire_sha256(self) -> str:
        h = hashlib.sha256()
        for token_id, text in self.decoded_vocab():
            h.update(f"{token_id}\0{text}\0".encode("utf-8"))
        return h.hexdigest()


class CompileError(Exception):
    """The grammar for a schema could not be compiled (MaskBench's
    compile-error cell)."""


def _mask_bytes(bitmask) -> bytes:
    """The raw bytes of an xgrammar/llguidance token bitmask (a torch or
    numpy tensor)."""
    if hasattr(bitmask, "detach"):
        bitmask = bitmask.detach().cpu().numpy()
    return memoryview(bitmask).cast("B").tobytes()


# --- engine adapters --------------------------------------------------------

class Adapter:
    engine = "?"

    def __init__(self, bundle: TokenizerBundle, lane: str, opts: argparse.Namespace):
        self.bundle = bundle
        self.lane = lane
        self.opts = opts

    def compile(self, task: dict) -> None:
        raise NotImplementedError

    def reset(self) -> None:
        raise NotImplementedError

    def compute_mask(self) -> None:
        raise NotImplementedError

    def commit_token(self, token_id: int) -> bool:
        raise NotImplementedError

    def close(self) -> None:
        pass

    def version(self) -> str:
        try:
            return pkg_version(self.engine)
        except PackageNotFoundError:
            return "?"

    def module_version(self) -> str:
        try:
            return pkg_version(self.engine)
        except PackageNotFoundError:
            return "?"


class XgrammarAdapter(Adapter):
    engine = "xgrammar"

    def __init__(self, bundle, lane, opts):
        super().__init__(bundle, lane, opts)
        import xgrammar as xg

        self.xg = xg
        self.info = self._tokenizer_info()
        self.compiler = xg.GrammarCompiler(self.info, max_threads=1)
        self.bitmask = xg.allocate_token_bitmask(1, self.info.vocab_size)
        self.compiled = None
        self.matcher = None

    def _tokenizer_info(self):
        """The TokenizerInfo `from_huggingface(AutoTokenizer(...),
        vocab_size=128256)` builds: BYTE_LEVEL vocab, the raw
        get_vocab() strings, stop token [eos], add_prefix_space=false.
        `--self-check` proves the masks are bit-identical to the
        from_huggingface path."""
        xg = self.xg
        encoded = [""] * self.bundle.vocab_size
        for idx, token in self.bundle.vocab_by_id.items():
            encoded[idx] = token
        return xg.TokenizerInfo(
            encoded,
            xg.VocabType.BYTE_LEVEL,
            vocab_size=self.bundle.vocab_size,
            stop_token_ids=[self.bundle.eos_token_id],
            add_prefix_space=False,
        )

    def compile(self, task):
        xg = self.xg
        if self.lane == "maskbench":
            try:
                self.compiled = self.compiler.compile_json_schema(
                    json.dumps(task["schema"]),
                    any_whitespace=False,
                    strict_mode=True,
                )
            except Exception as exc:  # xgrammar raises on unsupported schemas
                raise CompileError(f"{type(exc).__name__}: {exc}")
        else:  # grammar lane: the exported xgrammar EBNF
            try:
                ebnf = task["export_xgrammar"]
                self.compiled = self.compiler.compile_grammar(
                    ebnf, root_rule_name=xgrammar_root_rule(ebnf)
                )
            except Exception as exc:
                raise CompileError(f"{type(exc).__name__}: {exc}")
            self._detail = {
                "pre_wall_ns": task["export_xgrammar_wall_ns"],
                "pre_cpu_ns": task["export_xgrammar_cpu_ns"],
                "export_wall_ns": task["export_xgrammar_wall_ns"],
                "export_cpu_ns": task["export_xgrammar_cpu_ns"],
            }
            return
        self._detail = {}

    def reset(self):
        self.matcher = self.xg.GrammarMatcher(self.compiled)

    def compute_mask(self):
        self.matcher.fill_next_token_bitmask(self.bitmask, 0)

    def commit_token(self, token_id):
        return bool(self.matcher.accept_token(token_id))

    def is_complete(self, _text):
        """Whether the consumed input is a complete valid string
        (xgrammar's GrammarMatcher.is_completed)."""
        return bool(self.matcher.is_completed())

    def self_check_against_hf(self):
        """Return a dict describing whether the direct TokenizerInfo gives
        bit-identical masks to TokenizerInfo.from_huggingface."""
        from transformers import AutoTokenizer

        hf = AutoTokenizer.from_pretrained(self.bundle.dir, local_files_only=True)
        hf_info = self.xg.TokenizerInfo.from_huggingface(
            hf, vocab_size=self.bundle.vocab_size
        )
        schema = {"type": "object", "properties": {"a": {"type": "integer"}}}
        masks = []
        for info in (self.info, hf_info):
            comp = self.xg.GrammarCompiler(info, max_threads=1)
            gr = comp.compile_json_schema(json.dumps(schema))
            m = self.xg.GrammarMatcher(gr)
            bm = self.xg.allocate_token_bitmask(1, info.vocab_size)
            m.fill_next_token_bitmask(bm, 0)
            masks.append(_mask_bytes(bm))
        return {
            "direct_vocab_type": str(self.info.vocab_type),
            "hf_vocab_type": str(hf_info.vocab_type),
            "direct_add_prefix_space": bool(self.info.add_prefix_space),
            "hf_add_prefix_space": bool(hf_info.add_prefix_space),
            "direct_stop": list(self.info.stop_token_ids),
            "hf_stop": list(hf_info.stop_token_ids),
            "decoded_vocab_equal": (
                list(self.info.decoded_vocab) == list(hf_info.decoded_vocab)
            ),
            "masks_equal": masks[0] == masks[1],
        }


class LlguidanceAdapter(Adapter):
    engine = "llguidance"

    def __init__(self, bundle, lane, opts):
        super().__init__(bundle, lane, opts)
        import llguidance
        import llguidance.numpy

        self.llg = llguidance
        self.np = llguidance.numpy
        self.tok = llguidance.LLTokenizer(
            os.path.join(bundle.dir, "tokenizer.json"),
            eos_token=bundle.eos_token_id,
        )
        self.mask_data = llguidance.numpy.allocate_token_bitmask(1, self.tok.vocab_size)
        self.base = None
        self.matcher = None

    def compile(self, task):
        if self.lane == "maskbench":
            grammars = json.dumps({"grammars": [{"json_schema": task["schema"]}]})
        else:
            grammars = adapt_lark_for_llguidance(task["export_llguidance"])
        base = self.llg.LLMatcher(self.tok, grammars)
        if base.is_error():
            raise CompileError(f"LLMatcher: {base.get_error()[:400]}")
        self.base = base
        if self.lane == "grammar":
            self._detail = {
                "pre_wall_ns": task["export_llguidance_wall_ns"],
                "pre_cpu_ns": task["export_llguidance_cpu_ns"],
                "export_wall_ns": task["export_llguidance_wall_ns"],
                "export_cpu_ns": task["export_llguidance_cpu_ns"],
            }
        else:
            self._detail = {}

    def reset(self):
        self.matcher = self.base.deep_copy()

    def compute_mask(self):
        self.np.fill_next_token_bitmask(self.matcher, self.mask_data, 0)

    def commit_token(self, token_id):
        allowed = (int(self.mask_data[0, token_id // 32]) & (1 << (token_id % 32))) != 0
        if allowed:
            self.matcher.consume_token(token_id)
        return allowed

    def is_complete(self, _text):
        """Whether the consumed input is a complete valid string
        (llguidance's LLMatcher.is_accepting)."""
        return bool(self.matcher.is_accepting() and not self.matcher.is_error())

    def self_check_against_hf(self):
        from transformers import AutoTokenizer
        import llguidance.hf

        hf = AutoTokenizer.from_pretrained(self.bundle.dir, local_files_only=True)
        hf_tok = llguidance.hf.from_tokenizer(hf)
        schema = {"type": "object", "properties": {"a": {"type": "integer"}}}
        grams = json.dumps({"grammars": [{"json_schema": schema}]})
        m0 = self.llg.LLMatcher(self.tok, grams)
        m1 = self.llg.LLMatcher(hf_tok, grams)
        b0 = self.np.allocate_token_bitmask(1, self.tok.vocab_size)
        b1 = self.np.allocate_token_bitmask(1, hf_tok.vocab_size)
        self.np.fill_next_token_bitmask(m0, b0, 0)
        self.np.fill_next_token_bitmask(m1, b1, 0)
        return {
            "direct_vocab_size": int(self.tok.vocab_size),
            "hf_vocab_size": int(hf_tok.vocab_size),
            "direct_eos": list(self.tok.eos_tokens),
            "hf_eos": list(hf_tok.eos_tokens),
            "masks_equal": b0.tobytes() == b1.tobytes(),
        }


class ParsanolAdapter(Adapter):
    """The published parsanol wheel's mask session.

    MaskBench's per-token step `compute_mask()` then `commit_token(t)` is
    mapped onto the session's incremental advance: the first step of a
    test rewinds the session to the empty prefix with `mask_step(h, b"")`
    (the mask at the empty prefix); each commit checks bit `t` of the
    current wire, and an allowed token advances the session with
    `mask_advance(h, text)` returning the next mask (timed inside the
    same step, exactly as upstream times `commit_token`)."""

    engine = "parsanol"

    def __init__(self, bundle, lane, opts):
        super().__init__(bundle, lane, opts)
        from parsanol._ffi import (
            mask_advance,
            mask_available,
            mask_free,
            mask_open,
            mask_step,
        )

        if not mask_available():
            raise RuntimeError("the loaded parsanol lacks the mask ABI")
        self.mask_open = mask_open
        self.mask_step = mask_step
        self.mask_advance = mask_advance
        self.mask_free = mask_free
        self.vocab = bundle.decoded_vocab()
        self.texts = [text for _, text in self.vocab]
        self.lowering = self._make_lowering(opts)
        self.handle = None
        self.mask = None

    # -- lowering hooks ---------------------------------------------------

    def _make_lowering(self, opts):
        spec = getattr(opts, "parsanol_lowering", None)
        if self.lane == "grammar":
            return None
        if not spec:
            raise RuntimeError(
                "the parsanol MaskBench lane needs --parsanol-lowering "
                "(JSON Schema -> PARG lowering, rs#1227)"
            )
        kind, _, rest = spec.partition(":")
        if kind == "python":
            module, _, func = rest.rpartition(":")
            if not module:
                module, _, func = rest.partition(":")
            import importlib
            import importlib.util

            if module.endswith(".py") or os.sep in module:
                spec_ = importlib.util.spec_from_file_location("_parsanol_lowering", module)
                mod = importlib.util.module_from_spec(spec_)
                spec_.loader.exec_module(mod)
            else:
                mod = importlib.import_module(module)
            fn = getattr(mod, func)

            def lower(schema):
                out = fn(schema)
                if isinstance(out, dict):
                    return out["artifact"], out.get("entry")
                return out[0], out[1]

            return lower
        if kind == "batch":
            # rest is a path to a batch lowering helper executed once per
            # worker: it reads a JSON array of {"name", "schema"} on stdin
            # and writes a JSON array of {"name", "artifact", "entry",
            # "lower_ns", "lower_cpu_ns", "error"} on stdout.  The helper
            # times each lowering in-process; compile() folds that into
            # TTFM alongside mask_open.
            self._batch_path = rest
            self._batch_results = None
            return "batch"
        raise RuntimeError(f"unknown --parsanol-lowering {spec!r}")

    def prepare(self, tasks: list[dict]):
        """Run the batch lowering helper once over every task's schema."""
        if self.lowering == "batch":
            request = json.dumps(
                [
                    {
                        "name": t["name"],
                        "schema_json": json.dumps(t["schema"], ensure_ascii=False),
                    }
                    for t in tasks
                ]
            )
            out = subprocess.run(
                [self._batch_path],
                input=request,
                capture_output=True,
                text=True,
                check=False,
            )
            if out.returncode != 0:
                raise RuntimeError(
                    f"lowering helper failed ({out.returncode}): {out.stderr[-800:]}"
                )
            self._batch_results = {r["name"]: r for r in json.loads(out.stdout)}

    # -- adapter interface -------------------------------------------------

    def compile(self, task):
        if self.lane == "grammar":
            artifact = task["artifact_text"]
            entry = task["entry"]
            detail = {}
            import parsanol

            self._artifact = parsanol.PargArtifact(artifact)
            self._entry = entry
        else:
            if self.lowering == "batch":
                rec = self._batch_results[task["name"]]
                if rec.get("error"):
                    raise CompileError(str(rec["error"])[:400])
                artifact, entry = rec["artifact"], rec.get("entry")
                detail = {
                    "lowering_wall_ns": int(rec.get("lower_ns", 0)),
                    "lowering_cpu_ns": int(rec.get("lower_cpu_ns", 0)),
                    "pre_wall_ns": int(rec.get("lower_ns", 0)),
                    "pre_cpu_ns": int(rec.get("lower_cpu_ns", 0)),
                }
            else:
                t0 = _now_ns()
                try:
                    artifact, entry = self.lowering(task["schema"])
                except Exception as exc:
                    raise CompileError(f"lowering: {type(exc).__name__}: {exc}")
                t1 = _now_ns()
                detail = {
                    "lowering_wall_ns": t1[0] - t0[0],
                    "lowering_cpu_ns": t1[1] - t0[1],
                    "pre_wall_ns": t1[0] - t0[0],
                    "pre_cpu_ns": t1[1] - t0[1],
                }
        self._detail = detail
        # the mask session open is timed inside compile(): the caller's
        # TTFM bracket covers lowering + mask_open.
        if self.handle is not None:
            self.mask_free(self.handle)
            self.handle = None
        try:
            self.handle = self.mask_open(artifact, entry, self.vocab)
        except Exception as exc:
            raise CompileError(f"mask_open: {type(exc).__name__}: {exc}")

    def reset(self):
        self.mask = None

    def compute_mask(self):
        if self.mask is None:
            self.mask = self.mask_step(self.handle, b"")
            self._first_step = True
        else:
            self._first_step = False

    def commit_token(self, token_id):
        wire = self.mask
        allowed = (wire[token_id >> 3] >> (token_id & 7)) & 1
        if allowed:
            self.mask = self.mask_advance(self.handle, self.texts[token_id])
        return bool(allowed)

    def is_complete(self, text):
        """Whether the consumed input is a complete valid parse of the
        artifact entry (PargArtifact.parse raises ParseFailed otherwise)."""
        try:
            self._artifact.parse(text, self._entry)
            return True
        except Exception:
            return False

    def close(self):
        if self.handle is not None:
            self.mask_free(self.handle)
            self.handle = None

    def version(self):
        try:
            import parsanol

            f = getattr(parsanol, "engine_version", None)
            return f() if callable(f) else pkg_version("parsanol")
        except Exception:
            return "?"


ADAPTERS = {
    "parsanol": ParsanolAdapter,
    "xgrammar": XgrammarAdapter,
    "llguidance": LlguidanceAdapter,
}


# --- the per-task measurement (MaskBench runner semantics) -----------------

def run_task(engine, task, tokenizer, lane="maskbench", keep_samples=True):
    """Run one task: compile (TTFM), then every test's token loop (TBM).

    Mirrors maskbench/maskbench/runner.py process_file: an exception in
    compile is a compile error; a test that fails to be accepted (valid
    instance) or is accepted (invalid instance) is a validation /
    invalidation error; per-token times are recorded for every step the
    loop reaches.

    Grammar lane only: a test's "accepted" also requires the consumed
    input to be a complete parse (`is_complete`), because the PARG
    conformance tests include inputs that are valid prefixes (MaskBench
    instances are complete JSON documents, where the token-prefix
    definition suffices)."""
    rec = {
        "name": task["name"],
        "sha256": task["sha256"],
        "ttfm_wall_ns": 0,
        "ttfm_cpu_ns": 0,
        "detail": {},
        "compile_error": None,
        "num_tokens": 0,
        "mask_wall_ns": [],
        "mask_cpu_ns": [],
        "tests": [],
        "num_valid_tests": 0,
        "num_invalid_tests": 0,
        "validation_errors": [],
        "invalidation_errors": [],
    }
    t0 = _now_ns()
    try:
        engine.compile(task)
    except CompileError as exc:
        rec["compile_error"] = str(exc)[:400]
        rec["ttfm_wall_ns"] = _now_ns()[0] - t0[0]
        return rec
    t1 = _now_ns()
    detail = dict(getattr(engine, "_detail", {}) or {})
    rec["detail"] = detail
    # The TTFM is everything before the first mask: a batch lowering
    # helper (or the grammar lane's export) times its stage in its own
    # process; fold that recorded time back in.
    rec["ttfm_wall_ns"] = (t1[0] - t0[0]) + int(detail.get("pre_wall_ns", 0))
    rec["ttfm_cpu_ns"] = (t1[1] - t0[1]) + int(detail.get("pre_cpu_ns", 0))

    wall = rec["mask_wall_ns"]
    cpu = rec["mask_cpu_ns"]
    for i, test in enumerate(task["tests"]):
        if "data" in test:
            text = instance_text(test["data"])
        else:  # grammar lane: the test carries its input text
            text = test["input"]
        token_ids = tokenizer.encode(text)
        engine.reset()
        accepted = True
        n = 0
        try:
            for tid in token_ids:
                w0, c0 = _now_ns()
                engine.compute_mask()
                ok = engine.commit_token(tid)
                w1, c1 = _now_ns()
                if keep_samples:
                    wall.append(w1 - w0)
                    cpu.append(c1 - c0)
                n += 1
                rec["num_tokens"] += 1
                if not ok:
                    accepted = False
                    break
        except Exception as exc:  # upstream: validation_error EXN
            rec["validation_errors"].append(f"test #{i}: EXN {type(exc).__name__}: {exc}"[:300])
            rec["tests"].append(
                {"i": i, "valid": bool(test["valid"]), "accepted": False, "tokens": n}
            )
            continue
        complete = None
        if lane == "grammar":
            complete = bool(engine.is_complete(text))
            accepted = accepted and complete
        test_rec = {
            "i": i,
            "valid": bool(test["valid"]),
            "accepted": accepted,
            "tokens": n,
        }
        if complete is not None:
            test_rec["complete"] = complete
        rec["tests"].append(test_rec)
        if accepted and not test["valid"]:
            rec["invalidation_errors"].append(
                f"test #{i}: should reject but didn't"[:300]
            )
        elif not accepted and test["valid"]:
            rec["validation_errors"].append(
                f"test #{i}: should accept but didn't"[:300]
            )
        else:
            if test["valid"]:
                rec["num_valid_tests"] += 1
            else:
                rec["num_invalid_tests"] += 1
    return rec


# --- worker: one engine, one leg, in this process ---------------------------

def build_grammar_tasks(artifacts_dir):
    """The export/grammar lane's tasks: exportable PARG conformance
    artifacts with embedded accept/reject tests on the artifact's
    exported entry.  Exports happen once here (the exported text ships in
    the task record so every engine compiles the same bytes)."""
    from parsanol._ffi import export_grammar

    tasks = []
    skipped = []
    for name in sorted(os.listdir(artifacts_dir)):
        if not name.endswith(".json"):
            continue
        path = os.path.join(artifacts_dir, name)
        with open(path, "rb") as fh:
            raw = fh.read()
        try:
            artifact = json.loads(raw)
        except Exception:
            continue
        if "tests" not in artifact or not artifact["tests"]:
            skipped.append({"name": name, "reason": "no embedded tests"})
            continue
        try:
            art_text = raw.decode("utf-8")
            w0, c0 = _now_ns()
            eb = export_grammar(art_text, "xgrammar")
            w1, c1 = _now_ns()
            lk = export_grammar(art_text, "llguidance")
            w2, c2 = _now_ns()
        except Exception as exc:
            skipped.append({"name": name, "reason": str(exc)[:120]})
            continue
        default_entry = artifact.get("default_entry") or next(
            iter(artifact.get("entries", {})), None
        )
        tests = []
        for t in artifact["tests"]:
            kind = t.get("kind")
            if kind not in ("accept", "capture", "shape", "reject"):
                continue
            if t.get("entry", default_entry) != default_entry:
                continue
            if t["input"] == "":
                # the token loop cannot observe EOF on an empty input;
                # upstream MaskBench tests always carry a non-empty
                # instance, so no MaskBench task is affected
                continue
            tests.append({"valid": kind != "reject", "input": t["input"], "kind": kind})
        if not tests:
            skipped.append({"name": name, "reason": "no tests on the default entry"})
            continue
        tasks.append(
            {
                "name": name,
                "sha256": hashlib.sha256(raw).hexdigest(),
                "artifact_text": art_text,
                "entry": default_entry,
                "export_xgrammar": eb,
                "export_llguidance": lk,
                "export_xgrammar_wall_ns": w1 - w0,
                "export_xgrammar_cpu_ns": c1 - c0,
                "export_llguidance_wall_ns": w2 - w1,
                "export_llguidance_cpu_ns": c2 - c1,
                "tests": tests,
            }
        )
    return tasks, skipped


def worker_main(args):
    bundle = TokenizerBundle(args.tokenizer_dir)
    adapter_cls = ADAPTERS[args.engine]
    adapter = adapter_cls(bundle, args.lane, args)
    if args.self_check:
        result = {"engine": args.engine, "self_check": adapter.self_check_against_hf()}
        with open(args.out, "w") as fh:
            json.dump(result, fh, indent=1)
        return 0

    if args.lane == "maskbench":
        with open(args.manifest) as fh:
            manifest = json.load(fh)
        tasks = [
            load_maskbench_task(os.path.join(args.data_dir, f["name"]))
            for f in manifest["files"]
        ]
        if args.limit:
            tasks = tasks[: args.limit]
    else:
        tasks, skipped = build_grammar_tasks(args.artifacts_dir)
        if args.limit:
            tasks = tasks[: args.limit]
    if hasattr(adapter, "prepare"):
        adapter.prepare(tasks)

    started = time.time()
    records = []
    for i, task in enumerate(tasks):
        rec = run_task(adapter, task, bundle, lane=args.lane)
        records.append(rec)
        if args.progress:
            print(
                f"{args.engine} [{i + 1}/{len(tasks)}] {task['name']} "
                f"ttfm={rec['ttfm_cpu_ns'] / 1e6:.1f}ms tokens={rec['num_tokens']} "
                f"err={bool(rec['compile_error'])} elapsed={time.time() - started:.0f}s",
                file=sys.stderr,
                flush=True,
            )
    elapsed = time.time() - started
    adapter.close()

    import resource

    rss_kb = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // (
        1024 if sys.platform == "darwin" else 1
    )
    out = {
        "engine": args.engine,
        "engine_version": adapter.version(),
        "module_version": adapter.module_version(),
        "lane": args.lane,
        "vocab_size": bundle.vocab_size,
        "tokenizer": {
            "source": TOKENIZER_REPO,
            "tokenizer_json_sha256": bundle.tokenizer_json_sha256,
        },
        "python": platform.python_version(),
        "platform": platform.platform(),
        "peak_rss_kb": rss_kb,
        "elapsed_s": round(elapsed, 2),
        "tasks": records,
    }
    if args.lane == "grammar":
        out["skipped_artifacts"] = skipped
    with open(args.out, "w") as fh:
        json.dump(out, fh)
    print(
        f"{args.engine}: {len(records)} tasks, {sum(t['num_tokens'] for t in records)} tokens, "
        f"{elapsed:.1f}s, peak RSS {rss_kb / 1024:.0f} MB",
        file=sys.stderr,
    )
    return 0


# --- driver: legs x engines, alternating order ------------------------------

def host_meta():
    load = os.getloadavg()
    return {
        "hostname": platform.node(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "loadavg_1_5_15": [round(x, 2) for x in load],
    }


def driver_main(args):
    engines = [e.strip() for e in args.engines.split(",") if e.strip()]
    for e in engines:
        if e not in ADAPTERS:
            raise SystemExit(f"unknown engine {e!r}")
    out = {
        "harness": "benchmarks/published/maskbench_bench.py",
        "lane": args.lane,
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "host": host_meta(),
        "inputs": {},
        "legs": [],
    }
    if args.lane == "maskbench":
        with open(args.manifest, "rb") as fh:
            raw = fh.read()
        out["inputs"]["manifest"] = args.manifest
        out["inputs"]["manifest_sha256"] = hashlib.sha256(raw).hexdigest()
    tmpdir = args.tmpdir or os.path.dirname(os.path.abspath(args.out_json))
    os.makedirs(tmpdir, exist_ok=True)
    for leg in range(args.legs):
        order = engines[leg % len(engines):] + engines[: leg % len(engines)]
        leg_rec = {
            "leg": leg,
            "order": order,
            "load_before": [round(x, 2) for x in os.getloadavg()],
            "engines": {},
        }
        for engine in order:
            wout = os.path.join(tmpdir, f".maskbench-{engine}-leg{leg}.json")
            cmd = [
                sys.executable,
                os.path.abspath(__file__),
                "--worker",
                "--engine", engine,
                "--lane", args.lane,
                "--tokenizer-dir", args.tokenizer_dir,
                "--out", wout,
            ]
            if args.lane == "maskbench":
                cmd += ["--data-dir", args.data_dir, "--manifest", args.manifest]
            else:
                cmd += ["--artifacts-dir", args.artifacts_dir]
            if args.limit:
                cmd += ["--limit", str(args.limit)]
            if args.progress:
                cmd += ["--progress"]
            if getattr(args, "parsanol_lowering", None):
                cmd += ["--parsanol-lowering", args.parsanol_lowering]
            t0 = time.time()
            if args.progress:
                proc = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
                stderr_tail = ""
            else:
                proc = subprocess.run(cmd, capture_output=True, text=True)
                stderr_tail = proc.stderr[-2000:]
            if proc.returncode != 0:
                print(
                    f"{engine} leg {leg} FAILED ({proc.returncode}):\n{stderr_tail}",
                    file=sys.stderr,
                )
                leg_rec["engines"][engine] = {
                    "engine": engine,
                    "error": stderr_tail[-1500:],
                }
            else:
                with open(wout) as fh:
                    leg_rec["engines"][engine] = json.load(fh)
                print(
                    f"leg {leg} {engine}: {time.time() - t0:.0f}s wall",
                    file=sys.stderr,
                )
            os.unlink(wout) if os.path.exists(wout) else None
        leg_rec["load_after"] = [round(x, 2) for x in os.getloadavg()]
        out["legs"].append(leg_rec)
    out["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    with open(args.out_json, "w") as fh:
        json.dump(out, fh)
    print(f"results -> {args.out_json}", file=sys.stderr)
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--worker", action="store_true")
    ap.add_argument("--engine", default=None)
    ap.add_argument("--engines", default="parsanol,xgrammar,llguidance")
    ap.add_argument("--lane", choices=("maskbench", "grammar"), default="maskbench")
    ap.add_argument("--data-dir", default=None)
    ap.add_argument("--manifest", default=None)
    ap.add_argument("--artifacts-dir", default=None)
    ap.add_argument("--tokenizer-dir", required=True)
    ap.add_argument("--legs", type=int, default=1)
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--tmpdir", default=None)
    ap.add_argument("--out", default=None, help="worker output path")
    ap.add_argument("--out-json", default=None, help="driver output path")
    ap.add_argument("--self-check", action="store_true")
    ap.add_argument("--progress", action="store_true")
    ap.add_argument(
        "--parsanol-lowering",
        default=None,
        help="python:MODULE:FUNC or batch:PATH (rs#1227 JSON Schema -> PARG)",
    )
    args = ap.parse_args()
    if args.worker:
        if not args.engine or not args.out:
            ap.error("--worker needs --engine and --out")
        return worker_main(args)
    if not args.out_json:
        ap.error("driver needs --out-json")
    if args.lane == "maskbench" and not (args.data_dir and args.manifest):
        ap.error("the maskbench lane needs --data-dir and --manifest")
    if args.lane == "grammar" and not args.artifacts_dir:
        ap.error("the grammar lane needs --artifacts-dir")
    return driver_main(args)


if __name__ == "__main__":
    sys.exit(main())
