#!/usr/bin/env python3
"""Mechanical HumanEval -> AGL translator (MultiPL-E style, no LLM).

Reads bench/data/HumanEval.jsonl.gz and writes bench/gen/problems/:
  HumanEval_<n>/prompt.agl   doc comment + signature (what the model sees)
  HumanEval_<n>/tests.agl    one `test "case N"` block per translated assert
  HumanEval_<n>/prompt.py    original Python prompt
  HumanEval_<n>/tests.py     original tests + `check(<entry_point>)`
  index.json                 per-problem status and skip summary

Output is deterministic. Run: python3 bench/gen/translate.py [--validate]
"""
from __future__ import annotations

import argparse
import ast
import gzip
import inspect
import json
import re
import shutil
import sys
from collections import Counter
from decimal import Decimal
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = HERE.parent / "data" / "HumanEval.jsonl.gz"
OUT = HERE / "problems"

KEYWORDS = {
    "module", "use", "pub", "fn", "type", "enum", "let", "var", "if", "else", "match", "for", "in",
    "while", "break", "continue", "return", "true", "false", "test", "assert", "requires", "ensures",
    "with", "and", "or", "not",
}
STD_MODULES = {"io", "list", "str", "int", "float", "map", "fs", "time", "rand", "env", "debug"}
RESERVED = KEYWORDS | STD_MODULES | {"result", "Some", "None", "Ok", "Err"}


class Skip(Exception):
    """Raised with a short reason code."""

    def __init__(self, reason: str, detail: str = ""):
        super().__init__(reason)
        self.reason = reason
        self.detail = detail


# ----------------------------------------------------------------- types
# A type is a tuple: ("Int",), ("List", T), ("Map", K, V), ("Option", T) ...

def ty_str(t) -> str:
    if len(t) == 1:
        return t[0]
    return f"{t[0]}[{', '.join(ty_str(a) for a in t[1:])}]"


def convert_annotation(node) -> tuple:
    if node is None:
        raise Skip("missing_hint")
    if isinstance(node, ast.Constant) and node.value is None:
        raise Skip("none_type")
    if isinstance(node, ast.Name):
        simple = {"int": "Int", "float": "Float", "str": "Str", "bool": "Bool"}
        if node.id in simple:
            return (simple[node.id],)
        if node.id in ("list", "List", "dict", "Dict"):
            raise Skip("untyped_container")
        if node.id == "Any":
            raise Skip("any")
        if node.id == "Tuple" or node.id == "tuple":
            raise Skip("tuple")
        raise Skip("unsupported_type", node.id)
    if isinstance(node, ast.Subscript):
        base = node.value.id if isinstance(node.value, ast.Name) else ast.unparse(node.value)
        sl = node.slice
        args = list(sl.elts) if isinstance(sl, ast.Tuple) else [sl]
        if base in ("List", "list"):
            return ("List", convert_annotation(args[0]))
        if base in ("Dict", "dict"):
            if len(args) != 2:
                raise Skip("unsupported_type", base)
            k = convert_annotation(args[0])
            if k not in (("Int",), ("Str",)):
                raise Skip("bad_map_key", ty_str(k))
            return ("Map", k, convert_annotation(args[1]))
        if base == "Optional":
            return ("Option", convert_annotation(args[0]))
        if base in ("Tuple", "tuple"):
            raise Skip("tuple")
        if base == "Union":
            raise Skip("union")
        raise Skip("unsupported_type", base)
    raise Skip("unsupported_type", ast.dump(node)[:40])


# --------------------------------------------------------------- literals

def snake(name: str) -> str:
    s = re.sub(r"(.)([A-Z][a-z]+)", r"\1_\2", name)
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    return re.sub(r"_+", "_", s.lower())


def agl_str(s: str) -> str:
    out = []
    for ch in s:
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "{":
            out.append("\\{")
        elif ch == "}":
            out.append("\\}")
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\0":
            out.append("\\0")
        elif ord(ch) < 32 or ord(ch) == 127:
            raise Skip("bad_literal", "control character")
        else:
            out.append(ch)
    return '"' + "".join(out) + '"'


def agl_float(x: float) -> str:
    if x != x or x in (float("inf"), float("-inf")):
        raise Skip("bad_literal", "non-finite float")
    s = format(Decimal(repr(x)), "f")
    if "." not in s:
        s += ".0"
    return s


def const_value(node):
    """Evaluate a literal-ish AST node (numbers, strings, bools, None, unary minus)."""
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.USub, ast.UAdd)):
        v = const_value(node.operand)
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            return -v if isinstance(node.op, ast.USub) else v
    raise Skip("non_literal")


def conv(node, t) -> str:
    """Convert a Python literal AST node to AGL source of type `t`."""
    kind = t[0]
    if kind == "Option":
        if isinstance(node, ast.Constant) and node.value is None:
            return "None"
        return f"Some({conv(node, t[1])})"
    if kind in ("Int", "Float", "Str", "Bool"):
        v = const_value(node)
        if kind == "Bool":
            if isinstance(v, bool):
                return "true" if v else "false"
        elif kind == "Str":
            if isinstance(v, str):
                return agl_str(v)
        elif kind == "Int":
            if isinstance(v, int) and not isinstance(v, bool):
                if abs(v) >= 2**63:
                    raise Skip("bad_literal", "int too large")
                return str(v)
        elif kind == "Float":
            if isinstance(v, (int, float)) and not isinstance(v, bool):
                return agl_float(float(v))
        raise Skip("type_mismatch", f"{kind} vs {v!r}")
    if kind == "List":
        if not isinstance(node, ast.List):
            raise Skip("type_mismatch", "expected list")
        return "[" + ", ".join(conv(e, t[1]) for e in node.elts) + "]"
    if kind == "Map":
        if not isinstance(node, ast.Dict) or any(k is None for k in node.keys):
            raise Skip("type_mismatch", "expected dict")
        out = "map.new()"
        for k, v in zip(node.keys, node.values):
            out = f"map.set({out}, key: {conv(k, t[1])}, value: {conv(v, t[2])})"
        return out
    raise Skip("type_mismatch", kind)


def literal(node):
    try:
        return ast.literal_eval(node)
    except (ValueError, SyntaxError, TypeError):
        raise Skip("non_literal")


def infer_type(v) -> tuple:
    if isinstance(v, bool):
        return ("Bool",)
    if isinstance(v, int):
        return ("Int",)
    if isinstance(v, float):
        return ("Float",)
    if isinstance(v, str):
        return ("Str",)
    if v is None:
        return ("Option", ("?",))
    if isinstance(v, tuple):
        raise Skip("tuple")
    if isinstance(v, list):
        t = ("?",)
        for e in v:
            t = merge(t, infer_type(e))
        return ("List", t)
    if isinstance(v, dict):
        k, t = ("?",), ("?",)
        for key, val in v.items():
            k, t = merge(k, infer_type(key)), merge(t, infer_type(val))
        if k not in (("?",), ("Int",), ("Str",)):
            raise Skip("bad_map_key")
        return ("Map", k, t)
    raise Skip("unsupported_type", type(v).__name__)


def merge(a: tuple, b: tuple) -> tuple:
    if a == b or b == ("?",):
        return a
    if a == ("?",):
        return b
    if {a, b} == {("Int",), ("Float",)}:
        return ("Float",)
    if a[0] == "Option" or b[0] == "Option":
        ia = a[1] if a[0] == "Option" else a
        ib = b[1] if b[0] == "Option" else b
        return ("Option", merge(ia, ib))
    if a[0] == b[0] and a[0] in ("List", "Map"):
        return (a[0],) + tuple(merge(x, y) for x, y in zip(a[1:], b[1:]))
    raise Skip("inconsistent_types")


def has_unknown(t: tuple) -> bool:
    return t == ("?",) or any(isinstance(x, tuple) and has_unknown(x) for x in t[1:])


# ----------------------------------------------------------- problem model

class Problem:
    def __init__(self, row: dict):
        self.row = row
        self.tid = row["task_id"]
        self.num = int(self.tid.split("/")[1])
        self.entry = row["entry_point"]          # Python name
        self.name = snake(self.entry)            # AGL name
        self.params: list[tuple[str, str, tuple]] = []  # (python name, agl name, type)
        self.ret: tuple = ()
        self.uses: set[str] = set()
        self.parse_signature()

    def parse_signature(self) -> None:
        tree = ast.parse(self.row["prompt"])
        funcs = [n for n in tree.body if isinstance(n, ast.FunctionDef)]
        if len(funcs) != 1 or funcs[0].name != self.entry:
            if len(funcs) > 1:
                raise Skip("helper_fn", ",".join(f.name for f in funcs))
            raise Skip("no_entry")
        fn = funcs[0]
        self.fn = fn
        a = fn.args
        if a.vararg or a.kwarg or a.kwonlyargs or a.defaults:
            raise Skip("default_or_varargs")
        taken = set()
        self.inferred = False
        for arg in a.args:
            try:
                t = convert_annotation(arg.annotation)
            except Skip as e:
                if e.reason not in ("missing_hint", "untyped_container"):
                    raise
                t = None
                self.inferred = True
            name = snake(arg.arg)
            if name in RESERVED or name == self.name or name in taken:
                name = name + "_value"
            taken.add(name)
            self.params.append((arg.arg, name, t))
        try:
            self.ret = convert_annotation(fn.returns)
        except Skip as e:
            if e.reason not in ("missing_hint", "untyped_container"):
                raise
            self.ret = None
            self.inferred = True
        if not self.params:
            raise Skip("no_params")
        if self.name in RESERVED:
            raise Skip("bad_name")

    # -- calls and asserts
    def call(self, node: ast.Call) -> str:
        if node.keywords or len(node.args) != len(self.params):
            raise Skip("bad_call")
        parts = []
        for i, (arg, (_, name, t)) in enumerate(zip(node.args, self.params)):
            c = conv(arg, t)
            parts.append(c if i == 0 else f"{name}: {c}")
        return f"{self.name}({', '.join(parts)})"

    def is_cand(self, node, names=("candidate",)) -> bool:
        return isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in names

    def analyze(self, test: ast.expr, names=("candidate",)) -> dict:
        """Classify an assert: {"kind", "call", "expected", "eps"}; kind in true/false/eq/ne/approx."""
        if self.is_cand(test, names):
            return {"kind": "true", "call": test}
        if isinstance(test, ast.UnaryOp) and isinstance(test.op, ast.Not) and self.is_cand(test.operand, names):
            return {"kind": "false", "call": test.operand}
        if isinstance(test, ast.Compare) and len(test.ops) == 1:
            op, left, right = test.ops[0], test.left, test.comparators[0]
            def untuple(n):
                if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id == "tuple" and len(n.args) == 1:
                    return n.args[0]
                return None
            if untuple(left) is not None and untuple(right) is not None:
                left, right = untuple(left), untuple(right)
            if (isinstance(op, ast.Lt) and isinstance(left, ast.Call) and isinstance(left.func, ast.Name)
                    and left.func.id == "abs" and len(left.args) == 1
                    and isinstance(left.args[0], ast.BinOp) and isinstance(left.args[0].op, ast.Sub)
                    and self.is_cand(left.args[0].left, names)):
                return {"kind": "approx", "call": left.args[0].left, "expected": left.args[0].right, "eps": right}
            if self.is_cand(left, names):
                if isinstance(op, (ast.Eq, ast.Is)):
                    if isinstance(op, ast.Is) and not (isinstance(right, ast.Constant) and isinstance(right.value, bool)):
                        raise Skip("untranslatable")
                    return {"kind": "eq", "call": left, "expected": right}
                if isinstance(op, (ast.NotEq, ast.IsNot)):
                    return {"kind": "ne", "call": left, "expected": right}
        raise Skip("untranslatable")

    def observed_types(self, info: dict) -> tuple[list, object]:
        """Types of the arguments and the result seen in one assert (for inference)."""
        call = info["call"]
        if len(call.args) != len(self.params) or call.keywords:
            raise Skip("bad_call")
        args = [infer_type(literal(a)) for a in call.args]
        k = info["kind"]
        if k in ("true", "false"):
            res = ("Bool",)
        elif k == "approx":
            literal(info["expected"])
            res = ("Float",)
        else:
            res = infer_type(literal(info["expected"]))
        return args, res

    def render(self, info: dict) -> str:
        k, ret = info["kind"], self.ret
        call = self.call(info["call"])
        if k == "true":
            if ret != ("Bool",):
                raise Skip("untranslatable")
            return call
        if k == "false":
            if ret != ("Bool",):
                raise Skip("untranslatable")
            return f"not {call}"
        if k == "approx":
            eps = const_value(info["eps"])
            if ret != ("Float",) or eps <= 0:
                raise Skip("untranslatable")
            self.uses.add("float")
            return f"float.abs({call} - {conv(info['expected'], ret)}) < {agl_float(float(eps))}"
        lit = conv(info["expected"], ret)
        if ret == ("Float",) and k == "eq":
            self.uses.add("float")
            return f"float.abs({call} - {lit}) < 0.000001"
        return f"{call} {'==' if k == 'eq' else '!='} {lit}"

    def tests(self) -> tuple[list[str], int, Counter]:
        """Translate check(candidate). Returns (AGL boolean expressions, total asserts, dropped reasons)."""
        tree = ast.parse(self.row["test"])
        check = next((n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "check"), None)
        if check is None:
            raise Skip("no_check")
        total, dropped, infos = 0, Counter(), []
        for st in check.body:
            if not isinstance(st, ast.Assert):
                continue
            total += 1
            try:
                info = self.analyze(st.test)
                infos.append((info, self.observed_types(info) if self.inferred else None))
            except Skip as e:
                dropped[e.reason] += 1
        if self.inferred:
            self.infer(infos, dropped)
        exprs = []
        for info, _ in infos:
            try:
                exprs.append(self.render(info))
            except Skip as e:
                dropped[e.reason] += 1
        return exprs, total, dropped

    def infer(self, infos: list, dropped: Counter) -> None:
        """Fill missing parameter/return types from the literals seen in the tests."""
        slots: list = [p[2] for p in self.params] + [self.ret]
        missing = [i for i, t in enumerate(slots) if t is None]
        merged = {i: ("?",) for i in missing}
        keep = []
        for info, obs in infos:
            args, res = obs
            seen = args + [res]
            try:
                new = {i: merge(merged[i], seen[i]) for i in missing}
            except Skip as e:
                dropped[e.reason] += 1
                continue
            merged.update(new)
            keep.append((info, obs))
        infos[:] = keep
        if missing and not keep and dropped:
            raise Skip(dropped.most_common(1)[0][0])
        for i in missing:
            t = merged[i]
            if has_unknown(t):
                raise Skip("uninferable_type")
            slots[i] = t
        self.params = [(p[0], p[1], slots[j]) for j, p in enumerate(self.params)]
        self.ret = slots[-1]

    # -- prompt
    def doc_lines(self) -> list[str]:
        doc = ast.get_docstring(self.fn, clean=False) or ""
        lines = inspect.cleandoc(doc).splitlines()
        out, i = [], 0
        while i < len(lines):
            s = lines[i].strip()
            if s.startswith(">>>"):
                expr_src = s[3:].strip()
                j = i + 1
                exp = []
                while j < len(lines) and lines[j].strip() and not lines[j].strip().startswith(">>>"):
                    exp.append(lines[j].strip())
                    j += 1
                i = j
                try:
                    call = ast.parse(expr_src, mode="eval").body
                    exp_node = ast.parse("\n".join(exp), mode="eval").body
                    if not self.is_cand(call, (self.entry,)):
                        raise Skip("x")
                    out.append(f"{self.call(call)} == {conv(exp_node, self.ret)}")
                except (Skip, SyntaxError):
                    pass
                continue
            out.append(lines[i].rstrip())
            i += 1
        while out and not out[-1].strip():
            out.pop()
        return out

    def signature(self) -> str:
        ps = ", ".join(f"{n}: {ty_str(t)}" for _, n, t in self.params)
        return f"fn {self.name}({ps}) -> {ty_str(self.ret)}"

    def prompt_agl(self) -> str:
        lines = [("/// " + l).rstrip() for l in self.doc_lines()]
        return "\n".join(lines + [self.signature()]) + "\n"

    def tests_agl(self, exprs: list[str]) -> str:
        uses = "".join(f"use std.{u}\n" for u in sorted(self.uses | {"map"} if any("map." in e for e in exprs) else self.uses))
        blocks = [f'test "case {i}" {{\n  assert {e}\n}}\n' for i, e in enumerate(exprs, 1)]
        return uses + ("\n" if uses else "") + "\n".join(blocks)


def load_rows() -> list[dict]:
    with gzip.open(DATA, "rt") as f:
        return [json.loads(l) for l in f if l.strip()]


def translate_all(out: Path) -> dict:
    rows = load_rows()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    index, skipped = [], Counter()
    for row in sorted(rows, key=lambda r: int(r["task_id"].split("/")[1])):
        num = int(row["task_id"].split("/")[1])
        entry = {"id": f"HumanEval_{num}", "task_id": row["task_id"], "entry_point": row["entry_point"]}
        try:
            p = Problem(row)
            exprs, total, dropped = p.tests()
            entry.update(n_asserts=total, n_tests=len(exprs), dropped=dict(dropped))
            if not exprs:
                raise Skip("no_tests")
        except Skip as e:
            entry.update(status="skipped", reason=e.reason, detail=e.detail)
            skipped[e.reason] += 1
            index.append(entry)
            continue
        d = out / entry["id"]
        d.mkdir()
        (d / "prompt.agl").write_text(p.prompt_agl())
        (d / "tests.agl").write_text(p.tests_agl(exprs))
        (d / "prompt.py").write_text(row["prompt"])
        (d / "tests.py").write_text(row["test"].rstrip() + f"\n\ncheck({row['entry_point']})\n")
        entry["status"] = "translated"
        entry["signature"] = p.signature()
        entry["types"] = "inferred" if p.inferred else "hinted"
        index.append(entry)
    n_ok = sum(1 for e in index if e["status"] == "translated")
    tests_total = sum(e.get("n_asserts", 0) for e in index if e["status"] == "translated")
    tests_kept = sum(e.get("n_tests", 0) for e in index if e["status"] == "translated")
    summary = {
        "total": len(index), "translated": n_ok, "skipped": dict(sorted(skipped.items(), key=lambda kv: (-kv[1], kv[0]))),
        "asserts_in_translated_problems": tests_total, "asserts_translated": tests_kept,
    }
    (out / "index.json").write_text(json.dumps({"summary": summary, "problems": index}, indent=1) + "\n")
    return summary


def coverage_line(s: dict) -> str:
    sk = ", ".join(f"{k} {v}" for k, v in s["skipped"].items())
    return (f"translated {s['translated']}/{s['total']} (skipped: {sk}); "
            f"asserts kept {s['asserts_translated']}/{s['asserts_in_translated_problems']}")


def validate(out: Path) -> int:
    """Type-check every prompt+tests with a panicking stub body (needs the agl binary)."""
    sys.path.insert(0, str(HERE.parent / "lib"))
    import tempfile
    import agl
    idx = json.loads((out / "index.json").read_text())["problems"]
    bad = 0
    for e in idx:
        if e["status"] != "translated":
            continue
        d = out / e["id"]
        sig = (d / "prompt.agl").read_text().rstrip("\n")
        tests = (d / "tests.agl").read_text()
        uses = [l for l in tests.splitlines() if l.startswith("use ")]
        body = "\n".join(l for l in tests.splitlines() if not l.startswith("use "))
        src = "module main\n" + "\n".join(uses) + "\nuse std.debug\n" + sig + ' {\n  debug.panic("stub")\n}\n' + body
        with tempfile.TemporaryDirectory() as t:
            (Path(t) / "main.agl").write_text(src)
            ok, diags = agl.check(Path(t) / "main.agl")
        if not ok:
            bad += 1
            print(f"{e['id']}: {[ (x.get('code'), x.get('message')) for x in diags[:2] ]}")
    print(f"validate: {bad} problem(s) failed to type-check")
    return bad


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(OUT))
    ap.add_argument("--validate", action="store_true", help="type-check all outputs with agl (needs a build)")
    a = ap.parse_args()
    s = translate_all(Path(a.out))
    print(coverage_line(s))
    if a.validate:
        sys.exit(1 if validate(Path(a.out)) else 0)


if __name__ == "__main__":
    main()
