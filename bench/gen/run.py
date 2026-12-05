#!/usr/bin/env python3
"""Code-generation benchmark harness (HumanEval translated to AGL, plus the Python original).

  python3 bench/gen/run.py --lang agl --model claude-opus-5-5 --limit 20 --attempts 3
  python3 bench/gen/run.py --lang python --model claude-opus-5-5
  python3 bench/gen/run.py --reference          # reference solutions, no API
  python3 bench/gen/run.py --self-test          # offline end-to-end check with a scripted model

Set AGL_BIN to use a specific `agl` build. See bench/gen/README.md.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(REPO / "bench" / "lib"))
sys.path.insert(0, str(HERE))
import agl  # noqa: E402
from llm import DEFAULT_EFFORT, DEFAULT_MODEL, FatalAPIError, Model, ScriptedBackend, Usage, make_model  # noqa: E402

PROBLEMS = HERE / "problems"
REFERENCE = HERE / "reference"
RESULTS = REPO / "bench" / "results"

AGL_INSTRUCTIONS = """You are an expert AGL programmer. The language card above describes the whole language.

Task: implement the function whose doc comment and signature are given. Rules:
- Reply with the complete function in ONE ```agl code block.
- Do not write a `module` line and do not write tests. `use std.X` lines (if you need them) go at the top of the block.
- Keep the given function name, parameter names and types exactly. You may add small helper functions.
- Examples in the doc comment are checked by hidden tests; follow them."""

PY_INSTRUCTIONS = """You are an expert Python programmer.
Complete the function whose signature and docstring are given. Reply with the complete function
(including any imports it needs) in ONE ```python code block. Do not write tests."""


# ------------------------------------------------------------------ problems

def load_problems(ids: list[str] | None, limit: int | None) -> list[dict]:
    idx = json.loads((PROBLEMS / "index.json").read_text())["problems"]
    probs = [p for p in idx if p["status"] == "translated"]
    if ids:
        want = {("HumanEval_" + i.split("/")[-1].replace("HumanEval_", "")) for i in ids}
        probs = [p for p in probs if p["id"] in want]
    if limit:
        probs = probs[:limit]
    for p in probs:
        d = PROBLEMS / p["id"]
        p["dir"] = d
        p["prompt_agl"] = (d / "prompt.agl").read_text()
        p["tests_agl"] = (d / "tests.agl").read_text()
        p["prompt_py"] = (d / "prompt.py").read_text()
        p["tests_py"] = (d / "tests.py").read_text()
    return probs


def extract_block(text: str, lang: str) -> str:
    blocks = re.findall(r"```([A-Za-z0-9_+-]*)[ \t]*\n(.*?)```", text, re.S)
    if not blocks:
        return ""
    for tag, body in reversed(blocks):
        if tag.lower() == lang:
            return body
    return blocks[-1][1]


# ------------------------------------------------------------------ AGL side

def assemble_agl(code: str, tests: str) -> tuple[str, int]:
    """module main + merged `use` lines + code + tests. Returns (source, first line of the tests)."""
    uses: list[str] = []
    body: list[str] = []
    for src, sink in ((code, body), (tests, None)):
        for line in src.splitlines():
            s = line.strip()
            if s.startswith("module ") and sink is body:
                continue
            if line.startswith("use "):
                if s not in uses:
                    uses.append(s)
            elif sink is body:
                body.append(line.rstrip())
    test_body = "\n".join(l for l in tests.splitlines() if not l.startswith("use ")).strip("\n")
    head = "module main\n\n" + ("\n".join(uses) + "\n\n" if uses else "") + "\n".join(body).strip("\n") + "\n\n"
    return head + test_body + "\n", head.count("\n") + 1


def format_diags(diags: list[dict], src: str, tests_line: int) -> str:
    lines = src.splitlines()
    out = []
    for d in diags[:12]:
        loc = d.get("location") or {}
        ln = loc.get("line", 0)
        out.append(f"{d.get('code', '?')}: {d.get('message', '')}")
        if ln >= tests_line:
            out.append("  (located in the hidden tests: your function's name, parameter names or types do not match the given signature)")
            continue
        out.append(f"  at line {ln}, col {loc.get('col', 0)}: {lines[ln - 1].strip() if 0 < ln <= len(lines) else ''}")
        for n in d.get("notes") or []:
            out.append(f"  note: {n}")
        fx = d.get("fix")
        if fx:
            out.append(f"  fix: {fx.get('description', '')} -> insert `{fx.get('replacement', '')}` at line {fx.get('location', {}).get('line', '?')}, col {fx.get('location', {}).get('col', '?')}")
    return "\n".join(out)


def _messages(diags: list[dict], limit: int = 8) -> list[str]:
    """The first diagnostics as "CODE: message", kept in the results for error analysis."""
    return [f"{d.get('code', '?')}: {d.get('message', '')}" for d in diags[:limit]]


def eval_agl(code: str, prob: dict, flags: list[str], timeout: float) -> dict:
    """Compile and test one candidate. Returns an attempt record (+ private `_feedback`)."""
    src, tests_line = assemble_agl(code, prob["tests_agl"])
    with tempfile.TemporaryDirectory() as t:
        path = Path(t) / "main.agl"
        path.write_text(src)
        ok, diags = agl.check(path, extra=flags)
        if not ok:
            return {"compiled": False, "passed": False, "tests_passed": 0, "codes": [d.get("code", "?") for d in diags] or ["UNKNOWN"],
                    "messages": _messages(diags), "_feedback": format_diags(diags, src, tests_line) or "the compiler rejected the program"}
        r = agl.test(path, timeout=timeout, extra=flags)
    if not r["compiled"] and not r["timed_out"]:
        return {"compiled": False, "passed": False, "tests_passed": 0, "codes": [d.get("code", "?") for d in r["diagnostics"]] or ["UNKNOWN"],
                "messages": _messages(r["diagnostics"]), "_feedback": format_diags(r["diagnostics"], src, tests_line)}
    ok_all = r["compiled"] and r["failed"] == 0 and r["passed"] == prob["n_tests"] and not r["timed_out"]
    return {"compiled": True, "passed": ok_all, "tests_passed": r["passed"], "timed_out": r["timed_out"], "codes": []}


# --------------------------------------------------------------- Python side

def eval_py(code: str, prob: dict, flags: list[str], timeout: float) -> dict:
    with tempfile.TemporaryDirectory() as t:
        path = Path(t) / "main.py"
        path.write_text(code.rstrip() + "\n\n\n" + prob["tests_py"])
        c = subprocess.run([sys.executable, "-I", "-m", "py_compile", str(path)], capture_output=True, text=True)
        if c.returncode != 0:
            return {"compiled": False, "passed": False, "tests_passed": 0, "codes": ["SyntaxError"], "_feedback": c.stderr.strip()[-800:]}
        try:
            p = subprocess.run([sys.executable, "-I", str(path)], capture_output=True, text=True, timeout=timeout, cwd=t)
        except subprocess.TimeoutExpired:
            return {"compiled": True, "passed": False, "tests_passed": 0, "timed_out": True, "codes": []}
    return {"compiled": True, "passed": p.returncode == 0, "tests_passed": prob["n_tests"] if p.returncode == 0 else 0,
            "timed_out": False, "codes": []}


# ------------------------------------------------------------------- solving

def task_prompt(prob: dict, lang: str) -> str:
    if lang == "agl":
        return f"Implement this function.\n\n```agl\n{prob['prompt_agl'].rstrip()}\n```\n"
    return f"Complete this function.\n\n```python\n{prob['prompt_py'].rstrip()}\n```\n"


def solve(prob: dict, lang: str, model: Model, system: str, attempts: int, flags: list[str], timeout: float) -> dict:
    evaluate = eval_agl if lang == "agl" else eval_py
    rec = {"id": prob["id"], "lang": lang, "model": model.model, "attempts": [], "passed": False, "pass_at_1": False,
           "n_attempts": 0, "error": None}
    usage, t0 = Usage(), time.time()
    base = task_prompt(prob, lang)
    msg, code = base, ""
    for k in range(max(1, attempts)):
        try:
            text, u, stop = model.complete(system, msg)
        except FatalAPIError:  # bad key, unknown model: stop the run
            raise
        except Exception as e:  # record transient API failures, keep the sweep going
            rec["error"] = f"{type(e).__name__}: {e}"
            break
        usage.merge(u)
        code = extract_block(text, lang)
        if code.strip():
            a = evaluate(code, prob, flags, timeout)
        else:
            a = {"compiled": False, "passed": False, "tests_passed": 0, "codes": ["NO_CODE"],
                 "_feedback": f"your reply contained no ```{lang} code block"}
        fb = a.pop("_feedback", "")
        a.update(attempt=k + 1, stop_reason=stop, tokens=u.total_tokens, code=code)
        rec["attempts"].append(a)
        rec["n_attempts"] = k + 1
        rec["final_code"] = code
        if a["passed"]:
            rec["passed"] = True
            rec["pass_at_1"] = k == 0
            break
        if a["compiled"]:
            break  # compiled but wrong: no feedback is given about hidden tests
        kind = "compile" if lang == "agl" else "parse"
        msg = (f"{base}\nYour previous answer:\n```{lang}\n{code.rstrip()}\n```\n\n"
               f"It did not {kind}. Diagnostics:\n{fb}\n\nReturn the complete corrected function in one ```{lang} block.")
    rec["usage"] = usage.to_dict()
    rec["cost_usd"] = usage.cost_usd(model.model)
    rec["seconds"] = round(time.time() - t0, 2)
    return rec


def solve_reference(prob: dict, lang: str, flags: list[str], timeout: float) -> dict | None:
    t0 = time.time()
    if lang == "agl":
        f = REFERENCE / f"{prob['id']}.agl"
        if not f.exists():
            return None
        code = f.read_text()
    else:
        rows = {r["task_id"]: r for r in __import__("translate").load_rows()}
        r = rows[prob["task_id"]]
        code = r["prompt"] + r["canonical_solution"]
    a = (eval_agl if lang == "agl" else eval_py)(code, prob, flags, timeout)
    a.pop("_feedback", None)
    a.update(attempt=1, stop_reason="reference", tokens=0)
    return {"id": prob["id"], "lang": lang, "model": "reference", "attempts": [a], "passed": a["passed"], "pass_at_1": a["passed"],
            "n_attempts": 1, "error": None, "final_code": code, "usage": Usage().to_dict(), "cost_usd": 0.0,
            "seconds": round(time.time() - t0, 2)}


# ------------------------------------------------------------------- reports

def summarize(recs: list[dict], meta: dict) -> dict:
    n = len(recs)
    solved = [r for r in recs if r["passed"]]
    codes = Counter(c for r in recs for a in r["attempts"] for c in a["codes"])
    tokens = sum(r["usage"]["total_tokens"] for r in recs)
    costs = [r["cost_usd"] for r in recs]
    return {
        **meta,
        "problems": n,
        "pass_at_1": sum(r["pass_at_1"] for r in recs) / n if n else 0.0,
        "pass_after_feedback": len(solved) / n if n else 0.0,
        "first_attempt_compile_rate": sum(1 for r in recs if r["attempts"] and r["attempts"][0]["compiled"]) / n if n else 0.0,
        "mean_attempts": sum(r["n_attempts"] for r in recs) / n if n else 0.0,
        "total_tokens": tokens,
        "tokens_per_solved": tokens / len(solved) if solved else None,
        "cost_usd": None if any(c is None for c in costs) else round(sum(costs), 4),
        "seconds": round(sum(r["seconds"] for r in recs), 1),
        "errors": sum(1 for r in recs if r["error"]),
        "top_diagnostic_codes": codes.most_common(15),
    }


def render_md(s: dict, recs: list[dict]) -> str:
    def pct(x): return f"{100 * x:.1f}%"
    lines = [f"# Generation benchmark: {s['lang']} / {s['model']}", "",
             f"- run: {s['timestamp']}, effort `{s.get('effort')}`, attempts per problem {s['max_attempts']}, agl flags `{s.get('agl_flags', '')}`",
             f"- problems: {s['problems']}",
             f"- pass@1: **{pct(s['pass_at_1'])}**; pass after compiler feedback: **{pct(s['pass_after_feedback'])}**",
             f"- first-attempt compile rate: {pct(s['first_attempt_compile_rate'])}; mean attempts: {s['mean_attempts']:.2f}",
             f"- tokens: {s['total_tokens']} total, " + (f"{s['tokens_per_solved']:.0f} per solved problem" if s["tokens_per_solved"] else "no solved problems"),
             f"- cost: {s['cost_usd']} USD" + (" at API list prices (run through Claude Code, billed to its sign-in)" if s.get("via") == "claude-code" else "")
             + f"; wall time {s['seconds']}s; API errors {s['errors']}", ""]
    if s["top_diagnostic_codes"]:
        lines += ["## Top diagnostic codes (all attempts)", "", "| code | count |", "|---|---|"]
        lines += [f"| {c} | {k} |" for c, k in s["top_diagnostic_codes"]]
        lines.append("")
    failed = [r["id"] for r in recs if not r["passed"]]
    if failed:
        lines += ["## Unsolved", "", ", ".join(failed), ""]
    return "\n".join(lines)


def write_results(recs: list[dict], meta: dict, out_dir: Path) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    stem = f"gen-{meta['lang']}-{meta['model']}-{meta['timestamp']}"
    with open(out_dir / f"{stem}.jsonl", "w") as f:
        for r in recs:
            f.write(json.dumps(r) + "\n")
    s = summarize(recs, meta)
    (out_dir / f"{stem}.json").write_text(json.dumps(s, indent=1) + "\n")
    (out_dir / f"{stem}.md").write_text(render_md(s, recs))
    return out_dir / f"{stem}.json"


def run_all(probs: list[dict], args, model: Model | None, out_dir: Path) -> tuple[list[dict], dict, Path | None]:
    flags = shlex.split(args.agl_flags or "") if args.lang == "agl" else []
    system = ""
    if args.lang == "agl":
        system = agl.run(["card"]).stdout.strip() + "\n\n" + AGL_INSTRUCTIONS
    else:
        system = PY_INSTRUCTIONS
    if args.reference:
        work = lambda p: solve_reference(p, args.lang, flags, args.timeout)
    else:
        work = lambda p: solve(p, args.lang, model, system, args.attempts if args.lang == "agl" else args.attempts, flags, args.timeout)
    with ThreadPoolExecutor(max_workers=max(1, args.jobs)) as ex:
        recs = [r for r in ex.map(work, probs) if r is not None]
    meta = {"lang": args.lang, "model": "reference" if args.reference else model.model, "effort": None if args.reference else model.effort,
            "via": None if args.reference else model.via,
            "max_attempts": 1 if args.reference else args.attempts, "agl_flags": args.agl_flags or "",
            "timestamp": datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")}
    path = write_results(recs, meta, out_dir) if recs else None
    return recs, meta, path


# ------------------------------------------------------------------ self-test

def _blk(lang: str, code: str) -> dict:
    return {"content": [{"type": "text", "text": f"Here you go.\n```{lang}\n{code}\n```\n"}]}


def self_test() -> None:
    probs = load_problems(["53", "13", "2"], None)
    assert [p["id"] for p in probs] == ["HumanEval_2", "HumanEval_13", "HumanEval_53"], probs
    by = {p["id"]: p for p in probs}
    seen_requests: list = []
    # Problems run in index order: 2 (wrong answer), 13 (compile error then fixed), 53 (correct).
    script = [
        _blk("agl", "fn truncate_number(number: Float) -> Float {\n  number\n}"),
        _blk("agl", "fn greatest_common_divisor(a: Int, b: Int) -> Int {\n  undefined_name\n}"),
        lambda kw: (seen_requests.append(kw["messages"][0]["content"]) or
                    _blk("agl", "fn greatest_common_divisor(a: Int, b: Int) -> Int {\n  var x = a\n  var y = b\n  while y != 0 {\n    let t = x % y\n    x = y\n    y = t\n  }\n  x\n}")),
        _blk("agl", "fn add(x: Int, y: Int) -> Int {\n  x + y\n}"),
    ]
    be = ScriptedBackend(script)
    model = Model(model=DEFAULT_MODEL, effort="low", backend=be)
    args = argparse.Namespace(lang="agl", attempts=3, agl_flags="", reference=False, timeout=30.0, jobs=1)
    with tempfile.TemporaryDirectory() as t:
        recs, meta, path = run_all(probs, args, model, Path(t))
        r2, r13, r53 = {r["id"]: r for r in recs}["HumanEval_2"], {r["id"]: r for r in recs}["HumanEval_13"], {r["id"]: r for r in recs}["HumanEval_53"]
        assert r53["pass_at_1"] and r53["passed"] and r53["n_attempts"] == 1, r53
        assert not r13["pass_at_1"] and r13["passed"] and r13["n_attempts"] == 2, r13
        assert not r13["attempts"][0]["compiled"] and r13["attempts"][0]["codes"], r13["attempts"][0]
        assert r13["attempts"][1]["compiled"] and r13["attempts"][1]["passed"]
        assert not r2["passed"] and r2["n_attempts"] == 1 and r2["attempts"][0]["compiled"] and r2["attempts"][0]["tests_passed"] < by["HumanEval_2"]["n_tests"], r2
        assert len(be.requests) == 4
        # The feedback prompt carries diagnostics and never the hidden tests.
        fb = seen_requests[0]
        assert r13["attempts"][0]["codes"][0] in fb and "undefined_name" in fb and "case 1" not in fb and "assert" not in fb, fb
        # Usage: 100 input + 20 output tokens per scripted request.
        assert r13["usage"]["input_tokens"] == 200 and r13["usage"]["output_tokens"] == 40 and r13["usage"]["requests"] == 2
        assert abs(r13["cost_usd"] - (200 * 4.0 + 40 * 20.0) / 1e6) < 1e-12
        s = json.loads(path.read_text())
        assert s["problems"] == 3 and abs(s["pass_at_1"] - 1 / 3) < 1e-9 and abs(s["pass_after_feedback"] - 2 / 3) < 1e-9, s
        assert abs(s["mean_attempts"] - 4 / 3) < 1e-9 and s["tokens_per_solved"] == (120 * 4) / 2, s
        assert s["top_diagnostic_codes"][0][0] == r13["attempts"][0]["codes"][0]
        assert path.with_suffix(".jsonl").exists() and path.with_suffix(".md").exists()
        assert len(path.with_suffix(".jsonl").read_text().splitlines()) == 3
        # System prompt = language card + instructions.
        sysmsg = be.requests[0]["system"]
        assert "AGL language card" in sysmsg and "ONE ```agl code block" in sysmsg

        # Python path: one correct, one wrong.
        be2 = ScriptedBackend([_blk("python", "def add(x: int, y: int) -> int:\n    return x + y"),
                               _blk("python", "def add(x: int, y: int) -> int:\n    return x - y")])
        pargs = argparse.Namespace(lang="python", attempts=1, agl_flags="", reference=False, timeout=10.0, jobs=1)
        pm = Model(backend=be2)
        p53 = [by["HumanEval_53"]]
        ra, _, _ = run_all(p53, pargs, pm, Path(t))
        rb, _, _ = run_all(p53, pargs, pm, Path(t))
        assert ra[0]["passed"] and not rb[0]["passed"] and rb[0]["attempts"][0]["compiled"], (ra, rb)
    print("run.py self-test ok")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--lang", choices=["agl", "python"], default="agl")
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--effort", default=DEFAULT_EFFORT)
    ap.add_argument("--via", choices=["auto", "api", "claude-code"], default="auto",
                    help="api: Claude API key; claude-code: `claude -p` (e.g. a Claude subscription); auto: the API if a key is set")
    ap.add_argument("--limit", type=int)
    ap.add_argument("--ids", nargs="*", help="problem numbers or HumanEval_<n> (space or comma separated)")
    ap.add_argument("--attempts", type=int, default=3, help="max attempts: 1 + compile-feedback retries")
    ap.add_argument("--agl-flags", default="", help='extra flags for agl check/test, e.g. "--relax=labels --no-fixes"')
    ap.add_argument("--reference", action="store_true", help="run reference solutions (AGL) / canonical solutions (Python); no API")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--timeout", type=float, default=30.0, help="seconds per test run")
    ap.add_argument("--jobs", type=int, default=1, help="problems solved in parallel")
    ap.add_argument("--out-dir", default=str(RESULTS))
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return
    ids = [x for i in (args.ids or []) for x in i.split(",") if x]
    if args.reference and args.lang == "agl" and not ids:
        ids = [p.stem for p in sorted(REFERENCE.glob("HumanEval_*.agl"))]
    probs = load_problems(ids or None, args.limit)
    if not probs:
        sys.exit("no problems selected")
    model = None if args.reference else make_model(args.model, args.effort, args.via)
    if args.reference:
        sys.path.insert(0, str(HERE))
    try:
        recs, meta, path = run_all(probs, args, model, Path(args.out_dir))
    except FatalAPIError as e:
        sys.exit(f"stopped: {e}")
    s = summarize(recs, meta)
    print(f"{meta['lang']}/{meta['model']}: {len(recs)} problems, pass@1 {100 * s['pass_at_1']:.1f}%, "
          f"after feedback {100 * s['pass_after_feedback']:.1f}%, mean attempts {s['mean_attempts']:.2f}, tokens {s['total_tokens']}, cost {s['cost_usd']}")
    for r in recs:
        if not r["passed"]:
            print(f"  FAIL {r['id']}: " + (r["error"] or json.dumps(r["attempts"][-1]["codes"] or r["attempts"][-1]["tests_passed"])))
    if path:
        print(f"wrote {path}")
    if args.reference and any(not r["passed"] for r in recs):
        sys.exit(1)


if __name__ == "__main__":
    main()
