#!/usr/bin/env python3
"""Deterministic generator of a synthetic multi-module business codebase.

Layers:
  1. A small language-neutral model (`Repo` -> `Module` -> records, enums,
     functions, tests; function bodies are a tiny expression IR).
  2. An AGL renderer (`render_agl`). A Python renderer would be a second
     function over the same IR (see README).
  3. A Python mirror of the semantics (`Sem`) so tests and hidden tests have
     expected values that do not come from running the toolchain.

Usage:
  python3 gen_repo.py --modules 30 --seed 1 --out /tmp/x [--no-verify]
"""

from __future__ import annotations

import argparse
import copy
import random
import shutil
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Optional, Union

# --------------------------------------------------------------------------
# IR

Expr = Any  # one of the node classes below


@dataclass
class Int: v: int
@dataclass
class Str: v: str
@dataclass
class Var: n: str
@dataclass
class Bin: op: str; l: Expr; r: Expr
@dataclass
class Call:
    fn: str
    args: list            # [(label | None, Expr)]; first arg is positional
    mod: Optional[str] = None   # full module name; None = same module / local
@dataclass
class Field: e: Expr; n: str
@dataclass
class Variant:            # enum constructor or Some/None/Ok/Err
    name: str
    args: list = field(default_factory=list)
    enum: Optional[str] = None
    mod: Optional[str] = None
@dataclass
class Rec: ty: str; fields: list
@dataclass
class Interp: parts: list  # str | Expr
@dataclass
class IfE: c: Expr; t: Expr; e: Expr
@dataclass
class Try: e: Expr
@dataclass
class ListLit: items: list
@dataclass
class Arm: pat: Any; e: Expr
@dataclass
class MatchE:
    scrut: Expr
    arms: list
    on: Optional[tuple] = None  # (module, enum) when matching a user enum
@dataclass
class PVar: n: str
@dataclass
class PVariant: name: str; binds: list = field(default_factory=list); enum: Optional[str] = None
@dataclass
class PWild: pass

# statements
@dataclass
class Let: n: str; e: Expr
@dataclass
class Do: e: Expr
@dataclass
class Assert: e: Expr
@dataclass
class Return: e: Expr
@dataclass
class ForIn: v: str; it: Expr; body: list
@dataclass
class IfS: c: Expr; body: list


@dataclass
class Func:
    name: str
    params: list            # [(name, type)]
    ret: str
    body: list              # statements; the last item may be an Expr (tail)
    doc: str = ""
    effects: list = field(default_factory=list)
    requires: list = field(default_factory=list)
    ensures: list = field(default_factory=list)
    pub: bool = True


@dataclass
class Test: name: str; body: list
@dataclass
class Record: name: str; fields: list; doc: str = ""
@dataclass
class Enum: name: str; variants: list; doc: str = ""   # [(name, [(field, type)])]
@dataclass
class Import: mod: str; items: list = field(default_factory=list)


@dataclass
class Module:
    name: str
    doc: str
    imports: list
    records: list = field(default_factory=list)
    enums: list = field(default_factory=list)
    funcs: list = field(default_factory=list)
    tests: list = field(default_factory=list)

    @property
    def path(self) -> str:
        return self.name.replace(".", "/") + ".agl"

    @property
    def stem(self) -> str:
        return self.name.split(".")[-1]


@dataclass
class Spec:
    """Per-module constants; they parameterise bodies and the Python mirror."""
    idx: int
    name: str
    stem: str
    domain: str
    layer: int
    deps: list
    T: str                  # record type name
    K: str                  # enum type name
    D: int; E: int; F: int  # fee constants
    B: int; C1: int; C2: int  # rank constants
    has_io: bool
    items: list             # sample (id, name, qty, price)
    bulk_min: int


@dataclass
class Repo:
    modules: list
    specs: list
    main: Module
    seed: int
    hubs: int = 0

    def files(self) -> dict:
        out = {m.path: render_agl(m) for m in self.modules}
        out["main.agl"] = render_agl(self.main)
        return out

    def mod(self, name: str) -> Module:
        for m in self.modules:
            if m.name == name:
                return m
        raise KeyError(name)


# --------------------------------------------------------------------------
# Walking helpers (used by task transformations)

def walk_exprs(node):
    """Yield every Expr node inside `node` (an expr, a stmt, or a list)."""
    if isinstance(node, list):
        for n in node:
            yield from walk_exprs(n)
        return
    if isinstance(node, tuple):
        for n in node:
            yield from walk_exprs(n)
        return
    if isinstance(node, (str, int, type(None))):
        return
    yield node
    if hasattr(node, "__dataclass_fields__"):
        for f in node.__dataclass_fields__:
            yield from walk_exprs(getattr(node, f))


def func_calls(f: Func):
    """Yield (mod, fn) of every call in a function (body and contracts)."""
    for n in walk_exprs([f.body, f.requires, f.ensures]):
        if isinstance(n, Call):
            yield n.mod, n.fn


def all_funcs(repo: Repo):
    for m in repo.modules + [repo.main]:
        for f in m.funcs:
            yield m, f
        for t in m.tests:
            yield m, t


# --------------------------------------------------------------------------
# AGL renderer

PREC = {"*": 3, "/": 3, "%": 3, "+": 2, "-": 2, "==": 1, "!=": 1, "<": 1, "<=": 1, ">": 1, ">=": 1}


def render_type(t: str) -> str:
    return t


def r_expr(e: Expr, ind: int, mod: Module, top: bool = True) -> str:
    sp = "  " * ind
    if isinstance(e, Int):
        return str(e.v)
    if isinstance(e, Str):
        return '"' + e.v.replace("\\", "\\\\").replace('"', '\\"').replace("{", "\\{") + '"'
    if isinstance(e, Var):
        return e.n
    if isinstance(e, Bin):
        p = PREC[e.op]
        def side(c, right):
            t = r_expr(c, ind, mod)
            if isinstance(c, Bin) and (PREC[c.op] < p or (right and PREC[c.op] == p)):
                return f"({t})"
            return t
        s = f"{side(e.l, False)} {e.op} {side(e.r, True)}"
        return s if top else f"({s})"
    if isinstance(e, Call):
        pre = ""
        if e.mod is not None and e.mod != mod.name:
            pre = e.mod.split(".")[-1] + "."
        parts = []
        for i, (lab, a) in enumerate(e.args):
            s = r_expr(a, ind, mod)
            parts.append(s if i == 0 or lab is None else f"{lab}: {s}")
        return f"{pre}{e.fn}({', '.join(parts)})"
    if isinstance(e, Field):
        return f"{r_expr(e.e, ind, mod, False)}.{e.n}"
    if isinstance(e, Variant):
        pre = ""
        if e.enum:
            if e.mod is not None and e.mod != mod.name:
                pre = e.mod.split(".")[-1] + "."
            pre += e.enum + "."
        if not e.args:
            return pre + e.name
        parts = []
        for i, (lab, a) in enumerate(e.args):
            s = r_expr(a, ind, mod)
            parts.append(s if i == 0 or lab is None else f"{lab}: {s}")
        return f"{pre}{e.name}({', '.join(parts)})"
    if isinstance(e, Rec):
        return e.ty + " { " + ", ".join(f"{n}: {r_expr(v, ind, mod)}" for n, v in e.fields) + " }"
    if isinstance(e, Interp):
        out = ""
        for p in e.parts:
            out += p.replace("\\", "\\\\").replace('"', '\\"').replace("{", "\\{") if isinstance(p, str) \
                else "{" + r_expr(p, ind, mod) + "}"
        return '"' + out + '"'
    if isinstance(e, IfE):
        return f"if {r_expr(e.c, ind, mod)} {{ {r_expr(e.t, ind, mod)} }} else {{ {r_expr(e.e, ind, mod)} }}"
    if isinstance(e, Try):
        return r_expr(e.e, ind, mod, False) + "?"
    if isinstance(e, ListLit):
        return "[" + ", ".join(r_expr(i, ind, mod) for i in e.items) + "]"
    if isinstance(e, MatchE):
        lines = [f"match {r_expr(e.scrut, ind, mod)} {{"]
        for a in e.arms:
            lines.append(f"{sp}  {r_pat(a.pat)} => {r_expr(a.e, ind + 1, mod)}")
        lines.append(f"{sp}}}")
        return "\n".join(lines)
    raise TypeError(f"cannot render {e!r}")


def r_pat(p) -> str:
    if isinstance(p, PWild):
        return "_"
    if isinstance(p, PVar):
        return p.n
    pre = (p.enum + ".") if p.enum else ""
    if p.binds:
        return f"{pre}{p.name}({', '.join(p.binds)})"
    return pre + p.name


def r_stmts(stmts: list, ind: int, mod: Module) -> list:
    sp = "  " * ind
    out = []
    for s in stmts:
        if isinstance(s, Let):
            out.append(f"{sp}let {s.n} = {r_expr(s.e, ind, mod)}")
        elif isinstance(s, Do):
            out.append(f"{sp}{r_expr(s.e, ind, mod)}")
        elif isinstance(s, Assert):
            out.append(f"{sp}assert {r_expr(s.e, ind, mod)}")
        elif isinstance(s, Return):
            out.append(f"{sp}return {r_expr(s.e, ind, mod)}")
        elif isinstance(s, ForIn):
            out.append(f"{sp}for {s.v} in {r_expr(s.it, ind, mod)} {{")
            out += r_stmts(s.body, ind + 1, mod)
            out.append(f"{sp}}}")
        elif isinstance(s, IfS) and len(s.body) == 1 and isinstance(s.body[0], Return):
            out.append(f"{sp}if {r_expr(s.c, ind, mod)} {{ return {r_expr(s.body[0].e, ind, mod)} }}")
        elif isinstance(s, IfS):
            out.append(f"{sp}if {r_expr(s.c, ind, mod)} {{")
            out += r_stmts(s.body, ind + 1, mod)
            out.append(f"{sp}}}")
        else:  # tail expression
            out.append(f"{sp}{r_expr(s, ind, mod)}")
    return out


def render_agl(m: Module) -> str:
    L: list[str] = []
    if m.doc:
        L.append(f"/// {m.doc}")
    L.append(f"module {m.name}")
    L.append("")
    for imp in m.imports:
        if imp.items:
            L.append(f"use {imp.mod}.{{{', '.join(imp.items)}}}")
        else:
            L.append(f"use {imp.mod}")
    if m.imports:
        L.append("")
    for r in m.records:
        if r.doc:
            L.append(f"/// {r.doc}")
        L.append(f"pub type {r.name} = {{")
        L += [f"  {n}: {t}" for n, t in r.fields]
        L += ["}", ""]
    for en in m.enums:
        if en.doc:
            L.append(f"/// {en.doc}")
        L.append(f"pub enum {en.name} {{")
        for vn, fs in en.variants:
            L.append(f"  {vn}" + (f"({', '.join(f'{n}: {t}' for n, t in fs)})" if fs else ""))
        L += ["}", ""]
    for f in m.funcs:
        if f.doc:
            L.append(f"/// {f.doc}")
        sig = f"{'pub ' if f.pub else ''}fn {f.name}({', '.join(f'{n}: {t}' for n, t in f.params)}) -> {f.ret}"
        if f.effects:
            sig += " with " + " + ".join(f.effects)
        L.append(sig)
        for c in f.requires:
            L.append(f"  requires {r_expr(c, 1, m)}")
        for c in f.ensures:
            L.append(f"  ensures {r_expr(c, 1, m)}")
        if f.requires or f.ensures:
            L.append("{")
        else:
            L[-1] += " {"
        L += r_stmts(f.body, 1, m)
        L += ["}", ""]
    for t in m.tests:
        L.append(f'test "{t.name}" {{')
        L += r_stmts(t.body, 1, m)
        L += ["}", ""]
    while L and L[-1] == "":
        L.pop()
    return "\n".join(L) + "\n"


# --------------------------------------------------------------------------
# Python mirror of the semantics

class Sem:
    """Expected values for the generated functions, computed in Python."""

    def __init__(self, specs: list):
        self.specs = specs

    @staticmethod
    def total(qty, price): return qty * price

    def fee(self, i, kind, amount, extra=None):
        s = self.specs[i]
        name, arg = kind if isinstance(kind, tuple) else (kind, None)
        if name == "Standard": return amount // s.D
        if name == "Express": return amount // s.E + s.F
        if name == "Bulk": return 0 if amount >= arg else amount // s.D
        if name == "Rush": return amount // 4 + 1000
        raise ValueError(kind)

    def label(self, kind):
        name, arg = kind if isinstance(kind, tuple) else (kind, None)
        return {"Standard": "standard", "Express": "express", "Rush": "rush"}.get(name) or f"bulk {arg}"

    def days(self, kind):
        name = kind[0] if isinstance(kind, tuple) else kind
        return {"Standard": 5, "Express": 1, "Bulk": 7, "Rush": 0}[name]

    def bucket(self, kind):
        name, arg = kind if isinstance(kind, tuple) else (kind, None)
        return {"Standard": 1, "Express": 2, "Rush": 3}.get(name, (arg or 0) // 100)

    def quote(self, i, qty, price, kind):
        t = self.total(qty, price)
        return t + self.fee(i, kind, t)

    def rank(self, i, n):
        s = self.specs[i]
        if not s.deps:
            return n * s.B + s.C2
        return self.rank(s.deps[0], n + s.C1) + s.C2

    def rank_arg_at_base(self, i, n):
        """The argument the base-layer `rank` receives for a call rank_i(n)."""
        s = self.specs[i]
        while s.deps:
            n += s.C1
            s = self.specs[s.deps[0]]
        return n, s.idx

    def score(self, i, qty, price, kind):
        return self.quote(i, qty, price, kind) + self.rank(i, qty)

    def bundle(self, i, qty, price, kind, n):
        s = self.specs[i]
        v = self.quote(i, qty, price, kind)
        if s.deps:
            v += self.fee(s.deps[0], "Express", n)
        if len(s.deps) > 1:
            v += self.fee(s.deps[1], "Standard", n)
        return v


# --------------------------------------------------------------------------
# Repo construction

DOMAINS = {
    "catalog": "item product category brand collection attribute supplier listing media tag series edition".split(),
    "customers": "customer account address contact segment loyalty preference consent profile ticket survey referral".split(),
    "inventory": "stock warehouse bin shelf lot batch transfer adjustment recount reorder receipt location".split(),
    "pricing": "pricelist discount coupon promotion markup margin currency rounding tier surcharge rebate campaign".split(),
    "orders": "order cart checkout fulfilment backorder reservation allocation hold amendment substitution preorder wishlist".split(),
    "shipping": "shipment carrier parcel route manifest dock pickup tracking zone waybill customs courier".split(),
    "payments": "payment refund ledger settlement chargeback wallet gateway authorization capture payout mandate instrument".split(),
    "billing": "invoice statement tax creditnote subscription dunning plan usage proration remittance billrun agreement".split(),
    "returns": "rma exchange inspection restock disposal warranty claim credit salvage resale triage voucher".split(),
    "reporting": "dashboard metric forecast audit export digest snapshot trend kpi alert schedule archive".split(),
}
DOMAIN_ORDER = list(DOMAINS)
SAMPLE_NAMES = ["anvil", "bolt", "crate", "dial", "easel", "flask", "gasket", "hinge", "ingot", "jar"]


def camel(s: str) -> str:
    return "".join(p[:1].upper() + p[1:] for p in s.split("_"))


def n_layers(n: int) -> int:
    return 1 if n < 2 else max(2, min(8, n // 5))


def _v(n): return Var(n)
def _i(v): return Int(v)
def _call(fn, *args, mod=None):
    """_call('f', a, ('label', b)) -> Call with the first arg positional."""
    out = []
    for i, a in enumerate(args):
        out.append((None, a) if i == 0 else a)
    return Call(fn, out, mod)
def _b(op, l, r): return Bin(op, l, r)
def _ok(e): return Variant("Ok", [(None, e)])
def _err(e): return Variant("Err", [(None, e)])
def _some(e): return Variant("Some", [(None, e)])
NONE = Variant("None")


# With hubs, a module's primary dependency is a hub with this probability, and
# its secondary dependency with HUB_SECOND. Hubs model shared core modules: a
# change to one reaches dozens of other modules.
HUB_PRIMARY = 0.25
HUB_SECOND = 0.4


def build_spec(n: int, rng: random.Random, hubs: int = 0) -> list:
    L = n_layers(n)
    hub_idx = list(range(min(hubs, max(1, n // L))))  # the first modules: all in layer 0
    specs: list[Spec] = []
    seen: dict[str, int] = {}
    for i in range(n):
        layer = i * L // n
        dom = DOMAIN_ORDER[(i * len(DOMAIN_ORDER) // n) % len(DOMAIN_ORDER)]
        pool = DOMAINS[dom]
        # Pick the next noun of the domain that is still unused; suffix on wrap.
        j = sum(1 for s in specs if s.domain == dom)
        noun = pool[j % len(pool)]
        rnd = j // len(pool)
        stem = noun if rnd == 0 else f"{noun}_{rnd + 1}"
        seen[stem] = seen.get(stem, 0) + 1
        assert seen[stem] == 1, stem
        deps: list[int] = []
        if layer > 0:
            lower = [s.idx for s in specs if s.layer == layer - 1]
            if hubs and rng.random() < HUB_PRIMARY:
                deps.append(rng.choice(hub_idx))
            else:
                deps.append(rng.choice(lower))
            if hubs and rng.random() < HUB_SECOND and any(h != deps[0] for h in hub_idx):
                deps.append(rng.choice([h for h in hub_idx if h != deps[0]]))
            elif rng.random() < 0.65:
                others = [s.idx for s in specs if s.layer < layer and s.idx != deps[0]]
                if others:
                    deps.append(rng.choice(others))
        T = camel(stem)
        items = []
        for k in range(3):
            items.append((k + 1, rng.choice(SAMPLE_NAMES) + str(k), rng.randint(1, 9), rng.choice([50, 120, 250, 400, 999])))
        specs.append(Spec(
            idx=i, name=f"{dom}.{stem}", stem=stem, domain=dom, layer=layer, deps=deps, T=T, K=T + "Kind",
            D=rng.randint(10, 40), E=rng.randint(5, 12), F=rng.randint(100, 900),
            B=rng.randint(1, 4), C1=rng.randint(0, 5), C2=rng.randint(1, 9),
            has_io=(i % 4 == 0), items=items, bulk_min=rng.choice([500, 1000, 2000])))
    return specs


def build_module(s: Spec, specs: list) -> Module:
    T, K = s.T, s.K
    deps = [specs[d] for d in s.deps]
    imports = []
    if s.has_io:
        imports.append(Import("std.io"))
    for d in deps:
        imports.append(Import(d.name))
    if deps:
        imports.append(Import(deps[0].name, [deps[0].T, deps[0].K]))
    m = Module(name=s.name, doc=f"{camel(s.stem)} handling for the {s.domain} area.", imports=imports)
    x = _v("x")
    m.records.append(Record(T, [("id", "Int"), ("name", "Str"), ("qty", "Int"), ("price", "Int")],
                            doc=f"A {s.stem} line with quantity and unit price in cents."))
    m.enums.append(Enum(K, [("Standard", []), ("Express", []), ("Bulk", [("min", "Int")])],
                        doc=f"Handling class for a {s.stem}."))
    F = m.funcs.append
    ge0 = lambda e: _b(">=", e, _i(0))
    F(Func("make", [("id", "Int"), ("name", "Str"), ("qty", "Int"), ("price", "Int")], f"Result[{T}, Str]",
           doc=f"Build a {T}, rejecting negative quantity or price.", body=[
               IfS(_b("<", _v("qty"), _i(0)), [Return(_err(Str("negative quantity")))]),
               IfS(_b("<", _v("price"), _i(0)), [Return(_err(Str("negative price")))]),
               _ok(Rec(T, [(n, _v(n)) for n in ("id", "name", "qty", "price")]))]))
    F(Func("total", [("x", T)], "Int", doc="Line total in cents.", ensures=[ge0(_v("result"))],
           body=[_b("*", Field(x, "qty"), Field(x, "price"))]))
    kv = lambda v: PVariant(v, [], K)
    F(Func("fee", [("kind", K), ("amount", "Int")], "Int", doc="Handling fee in cents for an amount.",
           requires=[ge0(_v("amount"))], ensures=[ge0(_v("result"))], body=[
               MatchE(_v("kind"), [
                   Arm(kv("Standard"), _b("/", _v("amount"), _i(s.D))),
                   Arm(kv("Express"), _b("+", _b("/", _v("amount"), _i(s.E)), _i(s.F))),
                   Arm(PVariant("Bulk", ["min"], K), IfE(_b(">=", _v("amount"), _v("min")), _i(0),
                                                         _b("/", _v("amount"), _i(s.D)))),
               ], on=(s.name, K))]))
    F(Func("label", [("kind", K)], "Str", doc="Short display name of the handling class.", body=[
        MatchE(_v("kind"), [
            Arm(kv("Standard"), Str("standard")),
            Arm(kv("Express"), Str("express")),
            Arm(PVariant("Bulk", ["min"], K), Interp(["bulk ", _v("min")])),
        ], on=(s.name, K))]))
    F(Func("days", [("kind", K)], "Int", doc="Delivery days promised for the class.", body=[
        MatchE(_v("kind"), [Arm(kv("Standard"), _i(5)), Arm(kv("Express"), _i(1)),
                            Arm(PVariant("Bulk", ["min"], K), _i(7))], on=(s.name, K))]))
    F(Func("quote", [("x", T), ("kind", K)], "Int", doc="Total plus handling fee.", body=[
        Let("t", _call("total", x)),
        _b("+", _v("t"), _call("fee", _v("kind"), ("amount", _v("t"))))]))
    F(Func("checked_quote", [("id", "Int"), ("name", "Str"), ("qty", "Int"), ("price", "Int"), ("kind", K)],
           "Result[Int, Str]", doc="Validate the inputs, then quote them.", body=[
               Let("x", Try(_call("make", _v("id"), ("name", _v("name")), ("qty", _v("qty")), ("price", _v("price"))))),
               _ok(_call("quote", _v("x"), ("kind", _v("kind"))))]))
    F(Func("lookup", [("xs", f"List[{T}]"), ("id", "Int")], f"Option[{T}]", doc="Find a line by id.", body=[
        ForIn("y", _v("xs"), [IfS(_b("==", Field(_v("y"), "id"), _v("id")), [Return(_some(_v("y")))])]),
        NONE]))
    F(Func("describe", [("x", T)], "Str", doc="One-line description.", body=[
        Interp([Field(x, "name"), " x", Field(x, "qty"), " @ ", Field(x, "price")])]))
    if s.has_io:
        F(Func("show", [("x", T)], "Unit", effects=["io"], doc="Print the description.",
               body=[Do(Call("print", [(None, _call("describe", x))], "std.io"))]))
        F(Func("report", [("xs", f"List[{T}]")], "Unit", effects=["io"], doc="Print every line.",
               body=[ForIn("y", _v("xs"), [Do(_call("show", _v("y")))])]))
    # rank chain
    if not deps:
        rank_body = [_b("+", _b("*", _v("n"), _i(s.B)), _i(s.C2))]
    else:
        rank_body = [_b("+", Call("rank", [(None, _b("+", _v("n"), _i(s.C1)))], deps[0].name), _i(s.C2))]
    F(Func("rank", [("n", "Int")], "Int", doc="Priority rank, accumulated along the dependency chain.",
           requires=[ge0(_v("n"))], ensures=[_b(">=", _v("result"), _v("n"))], body=rank_body))
    F(Func("score", [("x", T), ("kind", K)], "Int", doc="Quote plus rank of the quantity.", body=[
        _b("+", _call("quote", x, ("kind", _v("kind"))), _call("rank", Field(x, "qty")))]))
    if deps:
        d1 = deps[0]
        body = [_call("quote", x, ("kind", _v("kind")))]
        expr = body[0]
        expr = _b("+", expr, Call("fee", [(None, Variant("Express", [], d1.K, d1.name)), ("amount", _v("n"))], d1.name))
        if len(deps) > 1:
            d2 = deps[1]
            expr = _b("+", expr, Call("fee", [(None, Variant("Standard", [], d2.K, d2.name)), ("amount", _v("n"))], d2.name))
        F(Func("bundle", [("x", T), ("kind", K), ("n", "Int")], "Int",
               doc="Quote plus the handling fees of the layers below.", requires=[ge0(_v("n"))], body=[expr]))
        F(Func("adopt", [("d", d1.T), ("qty", "Int")], f"Result[{T}, Str]",
               doc=f"Create a {T} from a {d1.T}, priced at its total.", body=[
                   _call("make", Field(_v("d"), "id"), ("name", Field(_v("d"), "name")), ("qty", _v("qty")),
                         ("price", Call("total", [(None, _v("d"))], d1.name)))]))
        F(Func("bucket", [("k", d1.K)], "Int", doc=f"Priority bucket of a {d1.T} handling class.", body=[
            MatchE(_v("k"), [
                Arm(PVariant("Standard", [], d1.K), _i(1)),
                Arm(PVariant("Express", [], d1.K), _i(2)),
                Arm(PVariant("Bulk", ["m"], d1.K), _b("/", _v("m"), _i(100))),
            ], on=(d1.name, d1.K))]))
    return m


def build_tests(m: Module, s: Spec, specs: list, sem: Sem):
    T, K = s.T, s.K
    deps = [specs[d] for d in s.deps]
    mk = lambda it: Rec(T, [("id", _i(it[0])), ("name", Str(it[1])), ("qty", _i(it[2])), ("price", _i(it[3]))])
    a, b, c = s.items
    kinds = [("Standard", Variant("Standard", [], K)), ("Express", Variant("Express", [], K)),
             (("Bulk", s.bulk_min), Variant("Bulk", [("min", _i(s.bulk_min))], K))]
    eq = lambda l, r: Assert(_b("==", l, r))
    T_ = m.tests.append
    bm = s.bulk_min
    amt = 1000
    kS, kE, kB = kinds[0][1], kinds[1][1], kinds[2][1]
    T_(Test("total and quote", [
        Let("x", mk(a)),
        eq(_call("total", _v("x")), _i(sem.total(a[2], a[3]))),
        eq(_call("quote", _v("x"), ("kind", kE)), _i(sem.quote(s.idx, a[2], a[3], "Express")))]))
    T_(Test("fee by class", [
        eq(_call("fee", kS, ("amount", _i(amt))), _i(sem.fee(s.idx, "Standard", amt))),
        eq(_call("fee", kE, ("amount", _i(amt))), _i(sem.fee(s.idx, "Express", amt)))]))
    T_(Test("fee bulk below and at threshold", [
        eq(_call("fee", kB, ("amount", _i(bm - 1))), _i(sem.fee(s.idx, ("Bulk", bm), bm - 1))),
        eq(_call("fee", kB, ("amount", _i(bm))), _i(0))]))
    T_(Test("label and days", [
        eq(_call("label", kE), Str(sem.label("Express"))),
        eq(_call("label", kB), Str(sem.label(("Bulk", bm)))),
        eq(_call("days", kS), _i(sem.days("Standard"))),
        eq(_call("days", kE), _i(sem.days("Express")))]))
    T_(Test("make and checked_quote validate", [
        eq(_call("make", _i(1), ("name", Str("z")), ("qty", _i(-1)), ("price", _i(5))), _err(Str("negative quantity"))),
        eq(_call("make", _i(1), ("name", Str("z")), ("qty", _i(2)), ("price", _i(-5))), _err(Str("negative price"))),
        eq(_call("make", _i(c[0]), ("name", Str(c[1])), ("qty", _i(0)), ("price", _i(c[3]))), _ok(Rec(T, [("id", _i(c[0])), ("name", Str(c[1])), ("qty", _i(0)), ("price", _i(c[3]))]))),
        eq(_call("checked_quote", _i(1), ("name", Str("z")), ("qty", _i(-2)), ("price", _i(5)), ("kind", kS)), _err(Str("negative quantity"))),
        eq(_call("checked_quote", _i(1), ("name", Str("z")), ("qty", _i(a[2])), ("price", _i(a[3])), ("kind", kS)),
           _ok(_i(sem.quote(s.idx, a[2], a[3], "Standard"))))]))
    T_(Test("lookup finds by id", [
        Let("xs", ListLit([mk(a), mk(b), mk(c)])),
        eq(_call("lookup", _v("xs"), ("id", _i(b[0]))), _some(mk(b))),
        eq(_call("lookup", _v("xs"), ("id", _i(99))), NONE)]))
    T_(Test("rank and score", [
        eq(_call("rank", _i(3)), _i(sem.rank(s.idx, 3))),
        eq(_call("score", mk(a), ("kind", kS)), _i(sem.score(s.idx, a[2], a[3], "Standard")))]))
    if deps:
        d1 = deps[0]
        T_(Test("bundle, adopt and bucket", [
            eq(_call("bundle", mk(a), ("kind", kE), ("n", _i(2000))), _i(sem.bundle(s.idx, a[2], a[3], "Express", 2000))),
            eq(_call("adopt", Rec(d1.T, [("id", _i(7)), ("name", Str("w")), ("qty", _i(2)), ("price", _i(30))]), ("qty", _i(4))),
               _ok(Rec(T, [("id", _i(7)), ("name", Str("w")), ("qty", _i(4)), ("price", _i(60))]))),
            eq(_call("bucket", Variant("Standard", [], d1.K)), _i(1)),
            eq(_call("bucket", Variant("Bulk", [("min", _i(900))], d1.K)), _i(9))]))
    if s.has_io:
        T_(Test("show and report run", [Do(_call("report", ListLit([mk(a), mk(b)])))]))


def generate(n_modules: int, seed: int = 1, hubs: int = 0) -> Repo:
    rng = random.Random(seed)
    specs = build_spec(n_modules, rng, hubs)
    sem = Sem(specs)
    modules = []
    for s in specs:
        m = build_module(s, specs)
        build_tests(m, s, specs, sem)
        modules.append(m)
    # main: imports every module nobody depends on, so the whole graph is loaded.
    used = {d for s in specs for d in s.deps}
    sinks = [s for s in specs if s.idx not in used]
    show = sinks[-4:] if len(sinks) >= 4 else sinks
    imports = [Import("std.io")] + [Import(s.name) for s in sinks]
    main = Module("main", "Entry point: prints a small report over the top-layer modules.", imports)
    body: list = []
    for s in show:
        body.append(Do(Call("print", [(None, Interp([s.stem, " label ", Call("label", [(None, Variant("Express", [], s.K, s.name))], s.name),
                                                     " rank ", Call("rank", [(None, _i(2))], s.name)]))], "std.io")))
    main.funcs.append(Func("main", [], "Unit", effects=["io"], body=body))
    first = sinks[0]
    main.tests.append(Test("entry module links", [Assert(_b("==", Call("rank", [(None, _i(1))], first.name), _i(sem.rank(first.idx, 1))))]))
    return Repo(modules, specs, main, seed, hubs)


# --------------------------------------------------------------------------
# I/O + verification

def write_repo(files: dict, out: Path) -> None:
    for rel, text in files.items():
        p = out / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)


def check_and_test(out: Path, flags=None) -> dict:
    """Run `agl check` and `agl test` on main.agl; returns timings and counts."""
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from lib import agl
    t0 = time.time()
    ok, diags = agl.check("main.agl", cwd=out, extra=flags)
    t_check = time.time() - t0
    t0 = time.time()
    res = agl.test("main.agl", cwd=out, timeout=600, extra=flags)
    t_test = time.time() - t0
    return {"check_ok": ok, "diagnostics": diags[:5], "tests": res, "check_s": t_check, "test_s": t_test}


def count_lines(files: dict) -> int:
    return sum(t.count("\n") for t in files.values())


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--modules", type=int, default=30)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", required=True)
    ap.add_argument("--hubs", type=int, default=0, help="shared core modules many others depend on (harder tasks)")
    ap.add_argument("--no-verify", action="store_true", help="skip agl check/test")
    a = ap.parse_args(argv)
    repo = generate(a.modules, a.seed, a.hubs)
    out = Path(a.out)
    if out.exists():
        shutil.rmtree(out)
    files = repo.files()
    write_repo(files, out)
    print(f"generated {len(files)} files, {count_lines(files)} lines in {out}")
    if not a.no_verify:
        r = check_and_test(out)
        t = r["tests"]
        assert r["check_ok"], f"agl check failed: {r['diagnostics']}"
        assert t["compiled"] and t["failed"] == 0 and t["passed"] > 0, f"agl test failed: {t['diagnostics'][:3]} {[x for x in t['results'] if x.get('status') != 'pass'][:3]}"
        print(f"agl check ok ({r['check_s']:.2f}s); agl test: {t['passed']} passed ({r['test_s']:.2f}s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
