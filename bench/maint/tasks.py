#!/usr/bin/env python3
"""Task generators and the verifier for the maintenance benchmark.

A task directory contains:
  repo/          the starting codebase (what the agent sees and edits)
  task.md        the instruction
  verify.json    what the verifier checks
  hidden/        test files copied in ONLY at verification time
  reference/     files of a reference solution (never shown to the agent)

Usage:
  python3 tasks.py --modules 30 --seed 1 --out DIR [--kinds rename_fn,add_variant,...]
                   [--per-kind 1] [--check-reference]
"""

from __future__ import annotations

import argparse
import copy
import json
import random
import re
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))

import gen_repo as G  # noqa: E402
from gen_repo import (Arm, Assert, Bin, Call, Do, Field, Func, IfE, Import, Int, Interp, Let, MatchE,  # noqa: E402
                      Module, PVariant, Rec, Str, Test, Var, Variant)
from lib import agl  # noqa: E402

KINDS = ["rename_fn", "add_variant", "add_effect", "fix_bug", "change_signature"]
OUTCOMES = ["success", "compile_fail", "regression", "silent_regression", "incomplete"]

# --------------------------------------------------------------------------
# helpers


def _i(v): return Int(v)
def _v(n): return Var(n)
def eq(l, r): return Assert(Bin("==", l, r))


def qual(spec, name):  # module-qualified type name as written outside the module
    return f"{spec.stem}.{name}"


def rec_of(spec, item, qualified=True):
    t = qual(spec, spec.T) if qualified else spec.T
    return Rec(t, [("id", _i(item[0])), ("name", Str(item[1])), ("qty", _i(item[2])), ("price", _i(item[3]))])


def kind_of(spec, name, arg=None):
    args = [("min", _i(arg))] if arg is not None else []
    return Variant(name, args, spec.K, spec.name)


def mcall(spec, fn, *args):
    return Call(fn, [(None, a) if i == 0 else a for i, a in enumerate(args)], spec.name)


def hidden_module(stem: str, specs_used: list, tests: list, extra_main=None) -> Module:
    imports = [Import(s.name) for s in specs_used]
    if extra_main:
        imports.insert(0, Import("std.io"))
    m = Module(stem, "Hidden checks.", imports)
    m.tests = tests
    if extra_main:
        m.funcs.append(extra_main)
    return m


def callers_of(repo: G.Repo) -> dict:
    """(module, fn) -> set of modules (other than the owner) calling it from non-test code."""
    out: dict = {}
    for m in repo.modules + [repo.main]:
        for f in m.funcs:
            for cm, fn in G.func_calls(f):
                if cm is not None and cm != m.name:
                    out.setdefault((cm, fn), set()).add(m.name)
    return out


def spec_by_name(repo, name):
    return next(s for s in repo.specs if s.name == name)


def floor(repo, best: int) -> int:
    """Smallest fan-in a task target may have: at least 3 callers normally; with
    hubs, at least half of the most-used candidate's, so the change is wide."""
    return max(3, best // 2) if repo.hubs else min(3, best)


def pick(pool: list, rng: random.Random, variant: int):
    """Deterministic choice that cycles through a shuffled pool, so variants differ."""
    pool = sorted(pool, key=repr)
    rng.shuffle(pool)
    return pool[variant % len(pool)]


def diff_files(old: dict, new: dict) -> dict:
    return {p: t for p, t in new.items() if old.get(p) != t}


# --------------------------------------------------------------------------
# task builders: each returns a dict(task_md, new_repo (reference), hidden{file: text}, verify{...})


def build_rename_fn(repo: G.Repo, rng: random.Random, variant: int = 0) -> dict:
    cand = callers_of(repo)
    opts = [(k, len(v)) for k, v in cand.items() if k[1] in ("fee", "total")]
    best = max(c for _, c in opts)
    pool = sorted(k for k, c in opts if c >= floor(repo, best))
    mod, old = pick(pool, rng, variant)
    new = {"fee": "handling_fee", "total": "line_total"}[old]
    ref = copy.deepcopy(repo)
    for m in ref.modules + [ref.main]:
        for f in m.funcs + m.tests:
            for n in G.walk_exprs([f.body, getattr(f, "requires", []), getattr(f, "ensures", [])]):
                if isinstance(n, Call) and n.fn == old and (n.mod == mod or (n.mod is None and m.name == mod)):
                    n.fn = new
    for f in ref.mod(mod).funcs:
        if f.name == old:
            f.name = new
    s = spec_by_name(repo, mod)
    sem = G.Sem(repo.specs)
    deps = sorted(cand[(mod, old)])
    deps_specs = [spec_by_name(repo, d) for d in deps if d != "main"][:3]
    tests = []
    if old == "fee":
        tests.append(Test("renamed fee", [
            eq(mcall(s, new, kind_of(s, "Standard"), ("amount", _i(1000))), _i(sem.fee(s.idx, "Standard", 1000))),
            eq(mcall(s, new, kind_of(s, "Express"), ("amount", _i(1000))), _i(sem.fee(s.idx, "Express", 1000))),
            eq(mcall(s, new, kind_of(s, "Bulk", 50), ("amount", _i(49))), _i(sem.fee(s.idx, ("Bulk", 50), 49)))]))
    else:
        it = s.items[1]
        tests.append(Test("renamed total", [eq(mcall(s, new, rec_of(s, it)), _i(sem.total(it[2], it[3])))]))
    for d in deps_specs:
        it = d.items[0]
        tests.append(Test(f"{d.stem} still works", [
            eq(mcall(d, "bundle", rec_of(d, it), ("kind", kind_of(d, "Express")), ("n", _i(2000))),
               _i(sem.bundle(d.idx, it[2], it[3], "Express", 2000)))]))
    h = hidden_module("hidden_rename", [s] + deps_specs, tests)
    stem = s.stem
    other = ", ".join(sorted(cand[(mod, old)]))
    md = (f"Rename the function `{old}` in module `{mod}` to `{new}`.\n\n"
          f"It is used from several other modules of the project. Update every use so the project still "
          f"type-checks and all existing tests still pass. Do not change behaviour, and do not rename "
          f"functions with the same name in other modules.\n")
    forbid = [{"glob": "**/*.agl", "regex": rf"\b{stem}\.{old}\(", "why": f"call to old name `{stem}.{old}`"},
              {"glob": s.name.replace(".", "/") + ".agl", "regex": rf"(?<![\w.]){old}\(", "why": f"old name `{old}` still used in {mod}"}]
    return {"md": md, "ref": ref, "hidden": {"hidden_rename.agl": G.render_agl(h)},
            "verify": {"hidden_tests": [{"file": "hidden_rename.agl", "min_passed": len(tests)}], "forbid": forbid},
            "meta": {"module": mod, "old": old, "new": new, "caller_modules": len(cand[(mod, old)])}}


def build_add_variant(repo: G.Repo, rng: random.Random, variant: int = 0) -> dict:
    dependents = {s.idx: [t for t in repo.specs if t.deps and t.deps[0] == s.idx] for s in repo.specs}
    best = max(len(v) for v in dependents.values())
    pool = [s for s in repo.specs if len(dependents[s.idx]) >= (floor(repo, best) if repo.hubs else 2)] or [s for s in repo.specs if dependents[s.idx]]
    s = pick(pool, rng, variant)
    deps = dependents[s.idx]
    ref = copy.deepcopy(repo)
    arms = {"fee": Bin("+", Bin("/", _v("amount"), _i(4)), _i(1000)), "label": Str("rush"), "days": _i(0), "bucket": _i(3)}
    ref.mod(s.name).enums[0].variants.append(("Rush", []))
    for m in ref.modules:
        for f in m.funcs:
            for n in G.walk_exprs(f.body):
                if isinstance(n, MatchE) and n.on == (s.name, s.K):
                    n.arms.append(Arm(PVariant("Rush", [], s.K), arms[f.name]))
    sem = G.Sem(repo.specs)
    rush = kind_of(s, "Rush")
    tests = [Test("rush in the owning module", [
        eq(mcall(s, "fee", rush, ("amount", _i(1000))), _i(sem.fee(s.idx, "Rush", 1000))),
        eq(mcall(s, "fee", rush, ("amount", _i(7))), _i(sem.fee(s.idx, "Rush", 7))),
        eq(mcall(s, "label", rush), Str(sem.label("Rush"))),
        eq(mcall(s, "days", rush), _i(sem.days("Rush"))),
        eq(mcall(s, "quote", rec_of(s, s.items[0]), ("kind", rush)), _i(sem.quote(s.idx, s.items[0][2], s.items[0][3], "Rush"))),
        eq(mcall(s, "fee", kind_of(s, "Bulk", 500), ("amount", _i(499))), _i(sem.fee(s.idx, ("Bulk", 500), 499)))])]
    for d in deps:
        tests.append(Test(f"rush in {d.stem}", [eq(mcall(d, "bucket", rush), _i(3)),
                                                 eq(mcall(d, "bucket", kind_of(s, "Express")), _i(2))]))
    h = hidden_module("hidden_variant", [s] + deps, tests)
    dep_list = ", ".join(f"`{d.name}`" for d in deps)
    md = (f"Add a new handling class `Rush` (no fields) to the enum `{s.K}` in module `{s.name}`.\n\n"
          f"Behaviour of the new variant:\n"
          f"- `fee`: one quarter of the amount (integer division) plus a flat 1000.\n"
          f"- `label`: `\"rush\"`.\n"
          f"- `days`: 0 (same day).\n"
          f"- `bucket`, in every module that classifies a `{s.K}` ({dep_list}): bucket 3.\n\n"
          f"Every place that matches on `{s.K}` must handle it. The project must type-check and all existing "
          f"tests must keep passing.\n")
    return {"md": md, "ref": ref, "hidden": {"hidden_variant.agl": G.render_agl(h)},
            "verify": {"hidden_tests": [{"file": "hidden_variant.agl", "min_passed": len(tests)}], "forbid": []},
            "meta": {"module": s.name, "enum": s.K, "matching_modules": len(deps) + 1}}


def _rank_chains(repo):
    """root idx -> list of module idx whose primary-dep chain ends at root."""
    chains: dict = {}
    for s in repo.specs:
        r = s
        while r.deps:
            r = repo.specs[r.deps[0]]
        chains.setdefault(r.idx, []).append(s.idx)
    return chains


def build_add_effect(repo: G.Repo, rng: random.Random, variant: int = 0) -> dict:
    chains = _rank_chains(repo)
    if repo.hubs:  # the longest chains: the effect reaches the most functions
        longest = max(len(c) for c in chains.values())
        mid = [r for r in chains if len(chains[r]) >= floor(repo, longest)]
    else:
        mid = [r for r in chains if 4 <= len(chains[r]) <= 10]
    root = pick(mid or [max(chains, key=lambda r: len(chains[r]))], rng, variant)
    top = max(chains[root], key=lambda i: (repo.specs[i].layer, -i))
    ref = copy.deepcopy(repo)
    rs = repo.specs[root]
    target = next(f for f in ref.mod(rs.name).funcs if f.name == "rank")
    target.effects = ["io"]
    target.body = [Do(Call("print", [(None, Interp(["rank ", _v("n")]))], "std.io"))] + target.body
    if not any(i.mod == "std.io" for i in ref.mod(rs.name).imports):
        ref.mod(rs.name).imports.insert(0, Import("std.io"))
    changed = True
    io_fns = {(rs.name, "rank")}
    while changed:  # propagate the effect to every non-test caller
        changed = False
        for m in ref.modules + [ref.main]:
            for f in m.funcs:
                if (m.name, f.name) in io_fns:
                    continue
                for cm, fn in G.func_calls(f):
                    if ((cm or m.name), fn) in io_fns:
                        f.effects = ["io"]
                        io_fns.add((m.name, f.name))
                        changed = True
                        break
    sem = G.Sem(repo.specs)
    t = repo.specs[top]
    base_n, _ = sem.rank_arg_at_base(top, 2)
    expect = f"rank {base_n}\n{sem.rank(top, 2)}\n"
    main_fn = Func("main", [], "Unit", effects=["io"], body=[
        Do(Call("print", [(None, Interp([mcall(t, "rank", _i(2))]))], "std.io"))])
    h = hidden_module("hidden_effect", [t], [], extra_main=main_fn)
    md = (f"Add logging to `rank` in module `{rs.name}`: each time it is called it must print one line "
          f"`rank N` (N is its argument) using `io.print`.\n\n"
          f"AGL tracks effects in signatures, so make whatever other changes are needed for the project to "
          f"type-check. Do not change what any function returns. All existing tests must keep passing.\n")
    return {"md": md, "ref": ref, "hidden": {"hidden_effect.agl": G.render_agl(h)},
            "verify": {"hidden_tests": [], "hidden_runs": [{"file": "hidden_effect.agl", "stdout": expect}],
                       "forbid": []},
            "meta": {"module": rs.name, "chain_modules": len(chains[root]), "io_functions": len(io_fns)}}


def _mut_total(repo, s):
    f = next(f for f in repo.mod(s.name).funcs if f.name == "total")
    f.body[0].op = "+"
    it = s.items[0]
    return (f"In module `{s.name}`, the line total of an item with quantity {it[2]} at price {it[3]} comes out "
            f"as {it[2] + it[3]} but should be {it[2] * it[3]}.")


def _mut_bulk(repo, s):
    f = next(f for f in repo.mod(s.name).funcs if f.name == "fee")
    node = next(n for n in G.walk_exprs(f.body) if isinstance(n, IfE))
    node.c.op = ">"
    bm = s.bulk_min
    return (f"In module `{s.name}`, a bulk order (`Bulk(min: {bm})`) whose amount is exactly {bm} is still charged "
            f"a fee, but the bulk threshold is inclusive and the fee should be 0.")


def _mut_make(repo, s):
    f = next(f for f in repo.mod(s.name).funcs if f.name == "make")
    f.body[0].c.r.v = 1
    return (f"In module `{s.name}`, creating a line with quantity 0 is rejected with \"negative quantity\", "
            f"but zero is a valid quantity (only negative ones are errors).")


def _mut_express(repo, s):
    f = next(f for f in repo.mod(s.name).funcs if f.name == "fee")
    node = next(n for n in G.walk_exprs(f.body) if isinstance(n, Bin) and n.op == "+")
    node.op = "-"
    sem = G.Sem(repo.specs)
    good = sem.fee(s.idx, "Express", 1000)
    bad = 1000 // s.E - s.F
    got = str(bad) if bad >= 0 else "a failed `ensures` contract"
    return (f"In module `{s.name}`, the Express handling fee for an amount of 1000 is {got} but should be {good}.")


MUTATIONS = {"total": _mut_total, "bulk_boundary": _mut_bulk, "make_zero": _mut_make, "express_flat": _mut_express}


def build_fix_bug(repo: G.Repo, rng: random.Random, variant: int = 0) -> dict:
    s, mname = pick([(sp, mn) for sp in repo.specs for mn in MUTATIONS], rng, variant)
    ref = repo  # the reference solution is the unmodified repo
    bug = copy.deepcopy(repo)
    symptom = MUTATIONS[mname](bug, s)
    sem = G.Sem(repo.specs)
    it = s.items[2]
    tests = [Test("total", [eq(mcall(s, "total", rec_of(s, (9, "q", 4, 175))), _i(700)),
                            eq(mcall(s, "total", rec_of(s, it)), _i(sem.total(it[2], it[3])))]),
             Test("fee", [
                 eq(mcall(s, "fee", kind_of(s, "Express"), ("amount", _i(1000))), _i(sem.fee(s.idx, "Express", 1000))),
                 eq(mcall(s, "fee", kind_of(s, "Express"), ("amount", _i(2400))), _i(sem.fee(s.idx, "Express", 2400))),
                 eq(mcall(s, "fee", kind_of(s, "Bulk", 300), ("amount", _i(300))), _i(0)),
                 eq(mcall(s, "fee", kind_of(s, "Bulk", 300), ("amount", _i(299))), _i(sem.fee(s.idx, ("Bulk", 300), 299)))]),
             Test("make", [
                 eq(mcall(s, "make", _i(1), ("name", Str("a")), ("qty", _i(0)), ("price", _i(10))),
                    Variant("Ok", [(None, rec_of(s, (1, "a", 0, 10)))])),
                 eq(mcall(s, "make", _i(1), ("name", Str("a")), ("qty", _i(-3)), ("price", _i(10))),
                    Variant("Err", [(None, Str("negative quantity"))]))])]
    h = hidden_module("hidden_bug", [s], tests)
    md = (f"A bug report came in:\n\n> {symptom}\n\nFind the cause and fix it. Keep the change minimal; "
          f"do not edit or delete existing tests. The project must type-check and all tests must pass.\n")
    return {"md": md, "ref": ref, "start": bug, "hidden": {"hidden_bug.agl": G.render_agl(h)},
            "verify": {"hidden_tests": [{"file": "hidden_bug.agl", "min_passed": len(tests)}], "forbid": []},
            "meta": {"module": s.name, "mutation": mname}}


def build_change_signature(repo: G.Repo, rng: random.Random, variant: int = 0) -> dict:
    cand = callers_of(repo)
    opts = [(k, len(v)) for k, v in cand.items() if k[1] == "fee"]
    best = max(c for _, c in opts)
    mod, fn = pick([k for k, c in opts if c >= floor(repo, best)], rng, variant)
    s = spec_by_name(repo, mod)
    ref = copy.deepcopy(repo)
    for m in ref.modules + [ref.main]:
        for f in m.funcs + m.tests:
            for n in G.walk_exprs([f.body, getattr(f, "requires", []), getattr(f, "ensures", [])]):
                if isinstance(n, Call) and n.fn == fn and (n.mod == mod or (n.mod is None and m.name == mod)):
                    n.args.append(("tax_pct", _i(0)))
    f = next(f for f in ref.mod(mod).funcs if f.name == fn)
    f.params.append(("tax_pct", "Int"))
    f.requires.append(Bin(">=", _v("tax_pct"), _i(0)))
    f.doc = "Handling fee in cents for an amount, increased by tax_pct percent."
    f.body = [Let("base", f.body[0]),
              Bin("+", _v("base"), Bin("/", Bin("*", _v("base"), _v("tax_pct")), _i(100)))]
    sem = G.Sem(repo.specs)

    def fee_tax(kind, amount, pct):
        b = sem.fee(s.idx, kind, amount)
        return b + b * pct // 100
    deps = [spec_by_name(repo, d) for d in sorted(cand[(mod, fn)]) if d != "main"][:3]
    tests = [Test("fee with tax", [
        eq(mcall(s, "fee", kind_of(s, "Standard"), ("amount", _i(1000)), ("tax_pct", _i(10))), _i(fee_tax("Standard", 1000, 10))),
        eq(mcall(s, "fee", kind_of(s, "Express"), ("amount", _i(1000)), ("tax_pct", _i(25))), _i(fee_tax("Express", 1000, 25))),
        eq(mcall(s, "fee", kind_of(s, "Express"), ("amount", _i(1000)), ("tax_pct", _i(0))), _i(fee_tax("Express", 1000, 0)))])]
    for d in deps:
        it = d.items[0]
        tests.append(Test(f"{d.stem} unchanged", [
            eq(mcall(d, "bundle", rec_of(d, it), ("kind", kind_of(d, "Express")), ("n", _i(2000))),
               _i(sem.bundle(d.idx, it[2], it[3], "Express", 2000)))]))
    tests.append(Test("quote unchanged", [
        eq(mcall(s, "quote", rec_of(s, s.items[1]), ("kind", kind_of(s, "Express"))),
           _i(sem.quote(s.idx, s.items[1][2], s.items[1][3], "Express")))]))
    h = hidden_module("hidden_sig", [s] + deps, tests)
    md = (f"Change `fee` in module `{mod}` so it takes a new labelled parameter `tax_pct: Int`, added as the "
          f"last parameter. The returned fee becomes the old fee plus `tax_pct` percent of it "
          f"(`fee + fee * tax_pct / 100`, integer arithmetic), and the function requires `tax_pct >= 0`.\n\n"
          f"Every existing caller (in this and other modules, including tests) must keep its current "
          f"behaviour, so they must pass `tax_pct: 0`. The project must type-check and all existing tests "
          f"must keep passing.\n")
    return {"md": md, "ref": ref, "hidden": {"hidden_sig.agl": G.render_agl(h)},
            "verify": {"hidden_tests": [{"file": "hidden_sig.agl", "min_passed": len(tests)}], "forbid": []},
            "meta": {"module": mod, "caller_modules": len(cand[(mod, fn)])}}


BUILDERS = {"rename_fn": build_rename_fn, "add_variant": build_add_variant, "add_effect": build_add_effect,
            "fix_bug": build_fix_bug, "change_signature": build_change_signature}


# --------------------------------------------------------------------------
# task directories


def write_files(files: dict, root: Path) -> None:
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)


def make_task(kind: str, modules: int, seed: int, out: Path, variant: int = 0, hubs: int = 0) -> Path:
    repo = G.generate(modules, seed, hubs)
    rng = random.Random(f"{kind}/{seed}")
    t = BUILDERS[kind](repo, rng, variant)
    d = out / f"{kind}-{variant}"
    if d.exists():
        shutil.rmtree(d)
    start = t.get("start", repo)
    start_files = start.files()
    write_files(start_files, d / "repo")
    ref_files = t["ref"].files()
    write_files(diff_files(start_files, ref_files), d / "reference")
    write_files(t["hidden"], d / "hidden")
    (d / "task.md").write_text(t["md"])
    # baseline: number of original tests (so deleting tests cannot pass)
    base = agl.test("main.agl", cwd=d / "repo")
    ref_run = _in_tmp_copy(d, lambda w: agl.test("main.agl", cwd=w))
    v = {"kind": kind, "entry": "main.agl", "original_tests": ref_run["passed"], "modules": modules, "seed": seed, "hubs": hubs,
         "start_failed_tests": base["failed"], "meta": t["meta"], **t["verify"]}
    v.setdefault("hidden_runs", [])
    (d / "verify.json").write_text(json.dumps(v, indent=2) + "\n")
    return d


def _in_tmp_copy(task: Path, fn, apply_reference: bool = True):
    with tempfile.TemporaryDirectory() as w:
        shutil.copytree(task / "repo", w, dirs_exist_ok=True)
        if apply_reference and (task / "reference").exists():
            shutil.copytree(task / "reference", w, dirs_exist_ok=True)
        return fn(Path(w))


# --------------------------------------------------------------------------
# verification


def verify(task: Path, work: Path, flags: list | None = None, claimed_done: bool = True) -> dict:
    """Verify `work` against the task's hidden checks and classify the outcome."""
    spec = json.loads((task / "verify.json").read_text())
    flags = flags or []
    # Hidden files are copied in only now, overwriting nothing the agent owns (names are reserved).
    for f in (task / "hidden").glob("*"):
        shutil.copy(f, work / f.name)
    res = {"check_ok": False, "original": {}, "hidden": [], "forbidden": [], "details": []}
    try:
        ok, diags = agl.check(spec["entry"], cwd=work, extra=flags)
        res["check_ok"] = ok
        if not ok:
            res["details"] += [f"{d.get('code')}: {d.get('message')}" for d in diags[:3]]
        orig = agl.test(spec["entry"], cwd=work, timeout=120, extra=flags) if ok else None
        if orig:
            res["original"] = {"passed": orig["passed"], "failed": orig["failed"]}
            res["original_ok"] = (orig["compiled"] and orig["failed"] == 0 and not orig["timed_out"]
                                  and orig["passed"] >= spec["original_tests"])
            if not res["original_ok"]:
                res["details"].append(f"original tests: {orig['passed']} passed, {orig['failed']} failed, "
                                      f"expected >= {spec['original_tests']}")
        else:
            res["original_ok"] = False
        hidden_ok = ok
        for h in spec.get("hidden_tests", []):
            r = agl.test(h["file"], cwd=work, timeout=120, extra=flags)
            good = r["compiled"] and r["failed"] == 0 and r["passed"] >= h["min_passed"]
            res["hidden"].append({"file": h["file"], "ok": good, "passed": r["passed"], "failed": r["failed"]})
            if not good:
                res["details"].append(f"hidden {h['file']}: compiled={r['compiled']} passed={r['passed']} failed={r['failed']}")
            hidden_ok &= good
        for h in spec.get("hidden_runs", []):
            r = agl.run(["run", h["file"], *flags], cwd=work, timeout=60)
            good = r.code == 0 and r.stdout == h["stdout"]
            res["hidden"].append({"file": h["file"], "ok": good})
            if not good:
                res["details"].append(f"hidden run {h['file']}: exit {r.code}, stdout {r.stdout[:120]!r} "
                                      f"expected {h['stdout'][:120]!r}")
            hidden_ok &= good
        for fb in spec.get("forbid", []):
            for p in work.glob(fb["glob"]):
                if p.name.startswith("hidden_"):
                    continue
                if re.search(fb["regex"], p.read_text()):
                    res["forbidden"].append(f"{p.relative_to(work)}: {fb['why']}")
        if res["forbidden"]:
            res["details"] += res["forbidden"][:3]
        res["hidden_ok"] = hidden_ok and not res["forbidden"]
    finally:
        for f in (task / "hidden").glob("*"):
            (work / f.name).unlink(missing_ok=True)
    res["outcome"] = classify(res, claimed_done)
    return res


def classify(res: dict, claimed_done: bool) -> str:
    if res["check_ok"] and res.get("original_ok") and res.get("hidden_ok"):
        return "success"
    if not claimed_done:
        return "incomplete"
    if not res["check_ok"]:
        return "compile_fail"
    if not res.get("original_ok"):
        return "regression"
    return "silent_regression"


def check_reference(task: Path) -> dict:
    """The reference solution must verify as success; the starting repo must not."""
    r = _in_tmp_copy(task, lambda w: verify(task, w))
    s = _in_tmp_copy(task, lambda w: verify(task, w), apply_reference=False)
    return {"reference": r["outcome"], "start": s["outcome"], "details": r["details"]}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--modules", type=int, default=30)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", required=True)
    ap.add_argument("--kinds", default=",".join(KINDS))
    ap.add_argument("--per-kind", type=int, default=1)
    ap.add_argument("--hubs", type=int, default=0, help="shared core modules many others depend on: wider, harder changes")
    ap.add_argument("--check-reference", action="store_true")
    a = ap.parse_args(argv)
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    bad = 0
    for kind in a.kinds.split(","):
        for v in range(a.per_kind):
            d = make_task(kind, a.modules, a.seed, out, v, a.hubs)
            line = f"{d.name}: {json.loads((d / 'verify.json').read_text())['meta']}"
            if a.check_reference:
                c = check_reference(d)
                ok = c["reference"] == "success" and c["start"] != "success"
                bad += not ok
                line += f"  reference={c['reference']} start={c['start']} {'OK' if ok else 'FAIL ' + str(c['details'])}"
            print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
