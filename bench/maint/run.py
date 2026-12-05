#!/usr/bin/env python3
"""Agent runner for the maintenance benchmark.

  python3 run.py --tasks DIR [--condition tools|plain] [--model M] [--effort E] [--limit N]
                 [--agl-flags "--relax=labels"] [--max-turns 60] [--max-tokens-per-task 1500000]
  python3 run.py --self-test        (offline; scripted agents, no API key)

Every task is copied to a temp dir, an agent edits it through file tools, and the result
is verified with the task's hidden checks (see tasks.py).
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

import tasks as T  # noqa: E402
from lib import agl  # noqa: E402
from lib.llm import DEFAULT_EFFORT, DEFAULT_MODEL, FatalAPIError, Model, ScriptedBackend, Tool, make_model  # noqa: E402

RESULTS = HERE.parent / "results"
OUT_CAP = 8000          # characters of tool output returned to the model
READ_TOOLS = {"list_files", "read_file", "agl_sig", "agl_context", "agl_users"}
EDIT_TOOLS = {"write_file", "replace_in_file", "agl_replace_definition", "agl_add_definition",
              "agl_delete_definition", "agl_rename", "agl_fix"}

INSTRUCTIONS = """You are a software engineer maintaining an existing AGL codebase. The project root is the
working directory; the entry file is main.agl and every module `a.b.c` lives in a/b/c.agl.
Make the requested change with the file tools, using agl_check and agl_test to verify your work
(agl_check checks main.agl and everything it imports; agl_test runs every test block).
Keep changes minimal and do not weaken or delete existing tests. When you are finished and the
project checks and tests clean, reply with a short summary and make no further tool calls."""

TOOL_HINTS = {
    "agl_sig": "agl_sig(path) prints the public interface of one module file (signatures and docs, no bodies).",
    "agl_context": "agl_context(path, name) prints one definition, the signatures it depends on and every place that uses it.",
    "agl_users": "agl_users(name) lists every reference to a definition across the project (name like billing.tax.rate).",
    "agl_replace_definition": "agl_replace_definition(name, source) replaces one whole definition (with its /// docs) by name, then re-checks the project.",
    "agl_add_definition": "agl_add_definition(module, source, after?) adds a definition to a module, then re-checks the project.",
    "agl_delete_definition": "agl_delete_definition(name) deletes a definition, then re-checks the project.",
    "agl_rename": "agl_rename(name, new_name) renames a function, type, enum or variant and every reference to it, imports included.",
    "agl_fix": "agl_fix() applies every machine-applicable fix the checker suggests, then re-checks.",
}


# --------------------------------------------------------------------------
# Tools


class Env:
    """The sandboxed project directory plus the toolchain flags."""

    def __init__(self, root: Path, flags: list):
        self.root = root.resolve()
        self.flags = flags

    def path(self, rel: str) -> Path:
        p = (self.root / rel).resolve()
        if self.root != p and self.root not in p.parents:
            raise ValueError(f"path `{rel}` is outside the project")
        return p

    def agl(self, args: list, cap: int = OUT_CAP, stdin: str | None = None, error_codes: tuple = ()) -> tuple:
        """Run agl with the condition's flags. `error_codes` are exit codes reported as tool errors
        (the edit commands exit 3 when they refuse an edit)."""
        r = agl.run([*args, *self.flags], cwd=self.root, timeout=120, stdin=stdin)
        out = (r.stdout + r.stderr).strip()
        if len(out) > cap:
            out = out[:cap] + f"\n... (truncated, {len(out) - cap} more characters)"
        return out or "(no output)", r.code in error_codes


def _schema(**props) -> dict:
    return {"type": "object", "properties": {k: {"type": "string", "description": d} for k, d in props.items()},
            "required": list(props)}


def base_tools(env: Env) -> list:
    def list_files(_):
        rows = []
        for p in sorted(env.root.rglob("*.agl")):
            rows.append(f"{p.relative_to(env.root)} ({p.read_text().count(chr(10))} lines)")
        return "\n".join(rows), False

    def read_file(i):
        try:
            p = env.path(i["path"])
            return p.read_text(), False
        except (OSError, ValueError, KeyError) as e:
            return f"error: {e}", True

    def write_file(i):
        try:
            p = env.path(i["path"])
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(i["content"])
            return f"wrote {i['path']} ({len(i['content'])} characters)", False
        except (OSError, ValueError, KeyError) as e:
            return f"error: {e}", True

    def replace_in_file(i):
        try:
            p = env.path(i["path"])
            text = p.read_text()
            old = i["old"]
            n = text.count(old) if old else 0
            if n != 1:
                return (f"error: `old` must match exactly once in {i['path']}, found {n} matches"
                        + (" (it is empty)" if not old else ""), True)
            p.write_text(text.replace(old, i.get("new", ""), 1))
            return f"replaced 1 occurrence in {i['path']}", False
        except (OSError, ValueError, KeyError) as e:
            return f"error: {e}", True

    def agl_check(_):
        return env.agl(["check", "main.agl"])

    def agl_test(_):
        # Passing tests are left out, so failures and the summary line stay within the output cap.
        out, is_err = env.agl(["test", "main.agl"], cap=10**9)
        kept = [l for l in out.splitlines() if not (l.startswith("test ") and l.endswith(" ... ok"))]
        out = "\n".join(kept)
        if len(out) > OUT_CAP:
            out = out[:OUT_CAP] + f"\n... (truncated, {len(out) - OUT_CAP} more characters)"
        return out or "(no output)", is_err

    return [
        Tool("list_files", "List the .agl files of the project with their line counts.", {"type": "object", "properties": {}}, list_files),
        Tool("read_file", "Read a file (path relative to the project root).", _schema(path="File path"), read_file),
        Tool("write_file", "Create or overwrite a file with the given content.", _schema(path="File path", content="Full file content"), write_file),
        Tool("replace_in_file", "Replace one exact occurrence of `old` with `new` in a file. Fails unless `old` matches exactly once.",
             _schema(path="File path", old="Exact text to replace (must be unique in the file)", new="Replacement text"), replace_in_file),
        Tool("agl_check", "Type-check main.agl and everything it imports. Returns diagnostics with fixes.", {"type": "object", "properties": {}}, agl_check),
        Tool("agl_test", "Run every test block of every loaded module. Returns failures.", {"type": "object", "properties": {}}, agl_test),
    ]


def agl_tool_factories(env: Env) -> dict:
    def sig(i):
        try:
            return env.agl(["sig", str(env.path(i["path"]).relative_to(env.root))])
        except (ValueError, KeyError) as e:
            return f"error: {e}", True

    def ctx(i):
        try:
            return env.agl(["context", str(env.path(i["path"]).relative_to(env.root)), i["name"]])
        except (ValueError, KeyError) as e:
            return f"error: {e}", True

    return {
        "agl_sig": Tool("agl_sig", "Print the public interface of a module file.", _schema(path="Module file path"), sig),
        "agl_context": Tool("agl_context", "Print a definition with its dependencies' signatures and its users. `name` may be qualified, e.g. billing.tax.rate.",
                            _schema(path="Any file of the project (usually main.agl or the module file)", name="Definition name"), ctx),
    }


def edit_tool_factories(env: Env) -> dict:
    """Structural edits by definition name (`agl edit`, `agl rename`, `agl fix`, `agl users`).
    Names are resolved from main.agl, which imports every module, so `a.b.name` works everywhere."""
    def obj(required: list, **props) -> dict:
        return {"type": "object", "properties": {k: {"type": "string", "description": d} for k, d in props.items()},
                "required": required}

    def call(args: list, stdin: str | None = None) -> tuple:
        return env.agl(args, stdin=stdin, error_codes=(3,))

    def guard(f):
        def run(i):
            try:
                return f(i)
            except KeyError as e:
                return f"error: missing input {e}", True
        return run

    return {
        "agl_users": Tool("agl_users", "List every reference to a definition across the project.",
                          obj(["name"], name="Qualified definition name, e.g. billing.tax.rate"),
                          guard(lambda i: call(["users", "main.agl", i["name"]]))),
        "agl_replace_definition": Tool(
            "agl_replace_definition", "Replace one whole definition (including its /// docs) by name with new source, then re-check the project and report diagnostics.",
            obj(["name", "source"], name="Qualified definition name, e.g. billing.tax.rate", source="The complete new definition"),
            guard(lambda i: call(["edit", "replace", "main.agl", i["name"], "--with", "-"], stdin=i["source"]))),
        "agl_add_definition": Tool(
            "agl_add_definition", "Add a new definition to a module (at the end, or after a named definition), then re-check.",
            obj(["module", "source"], module="Dotted module name, e.g. billing.tax", source="The complete new definition",
                after="Optional: name of the definition to insert after"),
            guard(lambda i: call(["edit", "add", "main.agl", "--with", "-", "--module", i["module"],
                                  *(["--after", i["after"]] if i.get("after") else [])], stdin=i["source"]))),
        "agl_delete_definition": Tool(
            "agl_delete_definition", "Delete a definition (and its /// docs) by name, then re-check.",
            obj(["name"], name="Qualified definition name"),
            guard(lambda i: call(["edit", "delete", "main.agl", i["name"]]))),
        "agl_rename": Tool(
            "agl_rename", "Rename a function, type, enum or variant and update every reference across the project, imports included.",
            obj(["name", "new_name"], name="Qualified definition name (Enum.Variant for a variant)", new_name="The new name (not qualified)"),
            guard(lambda i: call(["rename", "main.agl", i["name"], i["new_name"]]))),
        "agl_fix": Tool("agl_fix", "Apply every machine-applicable fix the checker suggests, then re-check.",
                        {"type": "object", "properties": {}}, lambda i: call(["fix", "main.agl"])),
    }


# A condition is the list of extra tool names added on top of the base tools. New conditions
# (structural-edit tools from an MCP server, ablation flags via --agl-flags) register here.
CONDITIONS: dict = {
    "plain": [],
    "tools": ["agl_sig", "agl_context"],
    "edit": ["agl_sig", "agl_context", "agl_users", "agl_replace_definition", "agl_add_definition",
             "agl_delete_definition", "agl_rename", "agl_fix"],
}
EXTRA_TOOL_FACTORIES = [agl_tool_factories, edit_tool_factories]   # each: Env -> {name: Tool}


def tools_for(condition: str, env: Env) -> list:
    if condition not in CONDITIONS:
        raise SystemExit(f"unknown condition `{condition}` (known: {', '.join(CONDITIONS)})")
    available: dict = {}
    for f in EXTRA_TOOL_FACTORIES:
        available.update(f(env))
    return base_tools(env) + [available[n] for n in CONDITIONS[condition]]


def system_prompt(condition: str) -> str:
    card = agl.run(["card"]).stdout
    hints = "\n".join(TOOL_HINTS[n] for n in CONDITIONS[condition] if n in TOOL_HINTS)
    return f"{INSTRUCTIONS}\n\n{hints}\n\n# AGL language card\n{card}".replace("\n\n\n", "\n\n")


# --------------------------------------------------------------------------
# One task


def run_task(task: Path, model: Model, condition: str, flags: list, max_turns: int, max_tokens: int | None,
             keep_transcript: bool = False) -> dict:
    spec = json.loads((task / "verify.json").read_text())
    with tempfile.TemporaryDirectory(prefix="maint-") as w:
        work = Path(w)
        shutil.copytree(task / "repo", work, dirs_exist_ok=True)
        env = Env(work, flags)
        tools = tools_for(condition, env)
        res = model.run_agent(system_prompt(condition), (task / "task.md").read_text(), tools,
                              max_turns=max_turns, max_total_tokens=max_tokens, keep_transcript=keep_transcript)
        claimed_done = res.stop == "end_turn"
        v = T.verify(task, work, flags, claimed_done=claimed_done)
    by_name: dict = {}
    for c in res.tool_calls:
        by_name[c["name"]] = by_name.get(c["name"], 0) + 1
    edit_failures = sum(1 for c in res.tool_calls if c["name"] in EDIT_TOOLS and c["is_error"])
    ctx_chars = sum(c["output_chars"] for c in res.tool_calls if c["name"] in READ_TOOLS and not c["is_error"])
    row = {
        # A transient API failure says nothing about the task: count it apart and leave it out of the rates.
        "task": task.name, "kind": spec["kind"], "outcome": "api_error" if res.stop == "error" else v["outcome"], "stop": res.stop,
        "turns": res.turns, "tool_calls": by_name, "tool_errors": sum(1 for c in res.tool_calls if c["is_error"]),
        "edit_failures": edit_failures, "usage": res.usage.to_dict(), "cost_usd": res.usage.cost_usd(model.model),
        "seconds": round(res.seconds, 2), "context_tokens_read": round(ctx_chars / 4),
        "check_ok": v["check_ok"], "original": v["original"], "hidden": v["hidden"], "details": v["details"][:5],
        "error": res.error, "final_text": res.final_text[:500],
    }
    if keep_transcript:
        row["transcript"] = res.transcript
    return row


# --------------------------------------------------------------------------
# Summaries


def summarize(rows: list, meta: dict) -> dict:
    def agg(rs: list) -> dict:
        api_errors = sum(1 for r in rs if r["outcome"] == "api_error")
        rs = [r for r in rs if r["outcome"] != "api_error"]
        n = len(rs)
        if not n:
            return {"n": 0, "api_errors": api_errors}
        outcomes = {o: sum(1 for r in rs if r["outcome"] == o) for o in T.OUTCOMES}
        tool_calls: dict = {}
        for r in rs:
            for k, c in r["tool_calls"].items():
                tool_calls[k] = tool_calls.get(k, 0) + c
        tokens = sum(r["usage"]["total_tokens"] for r in rs)
        succ = outcomes["success"]
        costs = [r["cost_usd"] for r in rs if r["cost_usd"] is not None]
        return {
            "n": n, "api_errors": api_errors, "outcomes": outcomes, "success_rate": round(succ / n, 3),
            "silent_regression_rate": round(outcomes["silent_regression"] / n, 3),
            "mean_turns": round(sum(r["turns"] for r in rs) / n, 1),
            "tool_calls": tool_calls, "edit_failures": sum(r["edit_failures"] for r in rs),
            "tokens_total": tokens, "tokens_per_task": round(tokens / n),
            "tokens_per_success": round(tokens / succ) if succ else None,
            "cost_usd": round(sum(costs), 4) if costs else None,
            "seconds": round(sum(r["seconds"] for r in rs), 1),
            "context_tokens_read": sum(r["context_tokens_read"] for r in rs),
        }
    kinds = sorted({r["kind"] for r in rows})
    return {**meta, "overall": agg(rows), "by_kind": {k: agg([r for r in rows if r["kind"] == k]) for k in kinds}}


def summary_md(s: dict) -> str:
    o = s["overall"]
    L = [f"# Maintenance benchmark: {s['condition']} / {s['model']}", "",
         f"Tasks: {o['n']}  ·  flags: `{s.get('agl_flags') or ''}`  ·  via {s.get('via') or 'api'}  ·  {s['timestamp']}", ""]
    hdr = "| kind | n | success | compile_fail | regression | silent_regr | incomplete | turns | edit fails | tokens/task | tokens/success | ctx tokens | cost $ |"
    L += [hdr, "|" + "---|" * 13]

    def row(name, a):
        if not a.get("outcomes"):
            return f"| {name} | 0 |" + " |" * 11
        oc = a["outcomes"]
        return (f"| {name} | {a['n']} | {oc['success']} | {oc['compile_fail']} | {oc['regression']} | "
                f"{oc['silent_regression']} | {oc['incomplete']} | {a['mean_turns']} | {a['edit_failures']} | "
                f"{a['tokens_per_task']} | {a['tokens_per_success']} | {a['context_tokens_read']} | {a['cost_usd']} |")
    for k, a in s["by_kind"].items():
        L.append(row(k, a))
    L.append(row("**all**", o))
    if o.get("api_errors"):
        L += ["", f"API errors (tasks left out of the table): {o['api_errors']}"]
    L += ["", "Tool calls (all tasks): " + ", ".join(f"{k}={v}" for k, v in sorted(o["tool_calls"].items())), ""]
    return "\n".join(L)


def run_all(args) -> int:
    flags = shlex.split(args.agl_flags or "")
    tdirs = sorted(p for p in Path(args.tasks).iterdir() if (p / "verify.json").exists())
    if args.limit:
        tdirs = tdirs[: args.limit]
    if not tdirs:
        raise SystemExit(f"no tasks under {args.tasks}")
    model = make_model(args.model, args.effort, args.via)
    RESULTS.mkdir(parents=True, exist_ok=True)
    ts = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    stem = RESULTS / f"maint-{args.condition}-{args.model}-{ts}"
    rows: list = []
    t_all = time.time()

    def one(t):
        r = run_task(t, model, args.condition, flags, args.max_turns, args.max_tokens_per_task, args.save_transcripts)
        print(f"{t.name}: {r['outcome']} turns={r['turns']} tokens={r['usage']['total_tokens']} edit_failures={r['edit_failures']}", flush=True)
        return r
    try:
        with open(f"{stem}.jsonl", "w") as fh, ThreadPoolExecutor(max_workers=args.jobs) as ex:
            for r in ex.map(one, tdirs):
                rows.append(r)
                fh.write(json.dumps(r) + "\n")
                fh.flush()
    except FatalAPIError as e:  # bad key, unknown model: no point running the other tasks
        print(f"stopped: {e}", file=sys.stderr)
        return 1
    meta = {"condition": args.condition, "model": args.model, "effort": args.effort, "via": model.via, "agl_flags": args.agl_flags,
            "timestamp": ts, "tasks_dir": str(args.tasks), "wall_seconds": round(time.time() - t_all, 1)}
    s = summarize(rows, meta)
    Path(f"{stem}.json").write_text(json.dumps(s, indent=2) + "\n")
    Path(f"{stem}.md").write_text(summary_md(s))
    print(f"wrote {stem}.jsonl/.json/.md")
    print(summary_md(s))
    return 0


# --------------------------------------------------------------------------
# Self-test


def _tu(name, inp, i=[0]):
    i[0] += 1
    return {"type": "tool_use", "id": f"tu{i[0]}", "name": name, "input": inp}


def _resp(*blocks):
    return {"content": list(blocks)}


def _say(text):
    return {"content": [{"type": "text", "text": text}]}


def _scripted_solver(task: Path, full: bool, condition: str) -> list:
    """Scripted replay: explore, one deliberately failing edit, then write the reference files."""
    ref = {p.relative_to(task / "reference").as_posix(): p.read_text() for p in sorted((task / "reference").rglob("*.agl"))}
    spec = json.loads((task / "verify.json").read_text())
    owner = spec["meta"]["module"].replace(".", "/") + ".agl"
    steps = [_resp(_tu("list_files", {})), _resp(_tu("read_file", {"path": owner}))]
    if condition == "tools":
        steps += [_resp(_tu("agl_sig", {"path": owner})), _resp(_tu("agl_context", {"path": "main.agl", "name": f"{spec['meta']['module']}.{spec['meta']['old']}"}))]
    steps.append(_resp(_tu("replace_in_file", {"path": owner, "old": "this text does not occur", "new": "x"})))
    items = list(ref.items())
    if not full:  # partial: only the file that defines the function, none of its callers
        items = [(owner, ref[owner])]
    for path, text in items:
        steps.append(_resp(_tu("write_file", {"path": path, "content": text})))
    steps += [_resp(_tu("agl_check", {})), _resp(_tu("agl_test", {})), _say("Done: renamed and updated all callers.")]
    return steps


def self_test() -> int:
    sys.path.insert(0, str(HERE))
    with tempfile.TemporaryDirectory(prefix="maint-selftest-") as tmp:
        tmp = Path(tmp)
        print("== generating one task of each kind (12 modules)")
        made = {k: T.make_task(k, 12, 5, tmp / "tasks") for k in T.KINDS}
        print("== reference solutions verify as success; starting repos do not")
        for k, d in made.items():
            c = T.check_reference(d)
            print(f"  {k}: reference={c['reference']} start={c['start']}")
            assert c["reference"] == "success", (k, c)
            assert c["start"] != "success", (k, c)
        print("== classification checks")
        assert T.classify({"check_ok": False}, True) == "compile_fail"
        assert T.classify({"check_ok": False}, False) == "incomplete"
        assert T.classify({"check_ok": True, "original_ok": False}, True) == "regression"
        assert T.classify({"check_ok": True, "original_ok": True, "hidden_ok": False}, True) == "silent_regression"
        assert T.classify({"check_ok": True, "original_ok": True, "hidden_ok": True}, False) == "success"

        task = made["rename_fn"]
        for condition in ("tools", "plain"):
            print(f"== scripted correct agent, condition={condition}")
            be = ScriptedBackend(_scripted_solver(task, True, condition))
            row = run_task(task, Model("scripted", None, backend=be), condition, [], 40, None)
            assert row["outcome"] == "success", row
            assert row["edit_failures"] == 1, row
            assert row["stop"] == "end_turn" and row["turns"] == len(be.requests), row
            names = set(row["tool_calls"])
            assert ("agl_sig" in names) == (condition == "tools"), names
            assert row["tool_calls"]["agl_check"] == 1 and row["tool_calls"]["write_file"] >= 2
            assert row["context_tokens_read"] > 0 and row["usage"]["total_tokens"] > 0
            offered = {t["name"] for t in be.requests[0]["tools"]}
            assert ("agl_context" in offered) == (condition == "tools"), offered
            assert "AGL language card" in be.requests[0]["system"] and "Standard library" in be.requests[0]["system"]
            print(f"  outcome={row['outcome']} turns={row['turns']} calls={row['tool_calls']}")
        print("== scripted agent using structural edits, condition=edit")
        meta = json.loads((task / "verify.json").read_text())["meta"]
        qual = f"{meta['module']}.{meta['old']}"
        be = ScriptedBackend([
            _resp(_tu("agl_rename", {"name": qual, "new_name": "Bad-Name"})),     # refused: exit 3
            _resp(_tu("agl_rename", {"name": qual, "new_name": meta["new"]})),
            _resp(_tu("agl_check", {})),
            _say("Renamed."),
        ])
        row = run_task(task, Model("scripted", None, backend=be), "edit", [], 40, None)
        assert row["outcome"] == "success", row
        assert row["tool_calls"]["agl_rename"] == 2 and row["edit_failures"] == 1, row
        offered = {t["name"] for t in be.requests[0]["tools"]}
        assert {"agl_rename", "agl_replace_definition", "agl_users"} <= offered, offered
        print(f"  outcome={row['outcome']} calls={row['tool_calls']} edit_failures={row['edit_failures']}")
        print("== ablation flags reach the agent's own agl calls")
        env = Env(tmp, ["--relax=bogus"])
        out, _ = {t.name: t for t in base_tools(env)}["agl_check"].run({})
        assert "unknown rule" in out, out
        print("== scripted partial agent (edits the definition only, claims done)")
        be = ScriptedBackend(_scripted_solver(task, False, "tools"))
        row = run_task(task, Model("scripted", None, backend=be), "tools", [], 40, None)
        assert row["outcome"] == "compile_fail", row
        print(f"  outcome={row['outcome']} details={row['details'][:1]}")
        print("== agent that runs out of turns")
        be = ScriptedBackend([_resp(_tu("list_files", {})) for _ in range(3)])
        row = run_task(task, Model("scripted", None, backend=be), "tools", [], 3, None)
        assert row["outcome"] == "incomplete" and row["stop"] == "max_turns", row
        print("== sandbox: paths outside the project are rejected")
        env = Env(tmp, [])
        out, err = {t.name: t for t in base_tools(env)}["read_file"].run({"path": "../etc/passwd"})
        assert err and "outside" in out
        print("== summary + report files")
        s = summarize([row], {"condition": "tools", "model": "scripted", "timestamp": "t", "agl_flags": ""})
        assert s["overall"]["outcomes"]["incomplete"] == 1
        summary_md(s)
        print("== run_all end to end with a scripted model (written to a temp results dir)")
        global RESULTS
        old, RESULTS = RESULTS, tmp / "results"
        try:
            args = argparse.Namespace(tasks=str(tmp / "tasks"), limit=1, condition="plain", model="scripted", effort=None,
                                      agl_flags="", max_turns=3, max_tokens_per_task=None, jobs=1, save_transcripts=False,
                                      via="api")
            real = make_model
            globals()["make_model"] = lambda m, e, via: Model(m, e, backend=ScriptedBackend([_say("nothing to do")]))
            try:
                run_all(args)
            finally:
                globals()["make_model"] = real
            files = sorted(p.name for p in (tmp / "results").iterdir())
            assert len(files) == 3 and {f.rsplit(".", 1)[1] for f in files} == {"jsonl", "json", "md"}, files
        finally:
            RESULTS = old
    print("self-test passed")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--tasks", help="directory of task directories (from tasks.py)")
    ap.add_argument("--condition", default="tools", choices=sorted(CONDITIONS))
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--effort", default=DEFAULT_EFFORT)
    ap.add_argument("--via", choices=["auto", "api", "claude-code"], default="auto",
                    help="api: Claude API key; claude-code: `claude -p` (e.g. a Claude subscription); auto: the API if a key is set")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--agl-flags", default="", help="extra flags passed to every agl call (the agent's tools and the verifier)")
    ap.add_argument("--max-turns", type=int, default=60)
    ap.add_argument("--max-tokens-per-task", type=int, default=1_500_000)
    ap.add_argument("--jobs", type=int, default=1)
    ap.add_argument("--save-transcripts", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    if not a.tasks:
        ap.error("--tasks is required")
    return run_all(a)


if __name__ == "__main__":
    sys.exit(main())
