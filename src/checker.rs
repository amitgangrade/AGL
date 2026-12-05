//! Name resolution, type checking, effect checking and style checking.
//!
//! Design notes:
//! * Top-level signatures are fully explicit; inference is local to bodies
//!   (Hindley-Milner style unification, no generalization of locals).
//! * Effects are declared, never inferred, at the top level, so a signature
//!   tells an agent everything a call can do.
//! * Every error carries a stable code and, when the intent is clear, a
//!   machine-applicable fix.

use crate::ast::*;
use crate::diag::{suggest, Diag, Span};
use crate::loader::{ModId, Program};
use crate::parser::parse_signature;
use crate::std_lib::{self, BUILTINS, KNOWN_EFFECTS};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ItemRef {
    pub module: ModId,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Effects {
    pub set: BTreeSet<String>,
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Str,
    Unit,
    Never,
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Option(Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    Adt(ItemRef, String, Vec<Ty>),
    Fn(Vec<Ty>, Box<Ty>, Effects),
    Param(String),
    Var(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EnumRef {
    User(ItemRef),
    Option,
    Result,
}

#[derive(Clone, Debug)]
pub enum Res {
    Local(String),
    LocalField(String, Vec<String>),
    Fn(ItemRef),
    Builtin(usize),
    Variant(EnumRef, usize),
    Record(ItemRef),
    /// `xs.len()` accepted under `--relax=methods`: builtin `usize` called
    /// with the local `String` (through the field path) as first argument.
    Method(usize, String, Vec<String>),
    /// Like `Method`, for a receiver that is any expression (`f(x).len()`):
    /// the callee is `Field(receiver, name)` and the receiver is evaluated.
    MethodOn(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Dep {
    Item(ItemRef),
    Builtin(usize),
}

/// What kind of syntax a recorded item reference is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// A name in a `use a.b.{x}` list.
    Import,
    /// A type name in a signature, body, type annotation or record literal.
    Type,
    /// A function used by name (called or passed as a value).
    Value,
    /// An enum variant in a constructor or a pattern (the enum is the item).
    Variant,
}

/// One resolved reference to a top-level item, recorded for agent tooling
/// (`agl users`, `agl rename`, `agl effects`).
#[derive(Clone, Debug)]
pub struct ItemUse {
    /// The path segment that names the item, e.g. `Shape` in `geo.Shape.Circle`.
    pub span: Span,
    pub item: ItemRef,
    /// For variant references: the variant index and the span of its segment.
    pub variant: Option<(usize, Span)>,
    /// The item whose source contains the reference (`None` in `use` lists).
    pub from: Option<ItemRef>,
    pub kind: RefKind,
}

#[derive(Clone, Debug)]
pub struct FnSig {
    pub generics: Vec<String>,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub effects: Effects,
}

#[derive(Clone, Debug)]
pub struct RecordInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
pub struct EnumInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub variants: Vec<(String, Vec<(String, Ty)>)>,
}

#[derive(Default)]
pub struct Checked {
    pub res: HashMap<NodeId, Res>,
    pub fns: HashMap<ItemRef, FnSig>,
    pub records: HashMap<ItemRef, RecordInfo>,
    pub enums: HashMap<ItemRef, EnumInfo>,
    pub builtin_sigs: Vec<FnSig>,
    pub deps: HashMap<ItemRef, BTreeSet<Dep>>,
    /// Every resolved reference to a top-level item, in checking order.
    pub refs: Vec<ItemUse>,
}

impl Checked {
    pub fn enum_name(&self, e: EnumRef) -> String {
        match e {
            EnumRef::Option => "Option".into(),
            EnumRef::Result => "Result".into(),
            EnumRef::User(r) => self.enums.get(&r).map(|i| i.name.clone()).unwrap_or_default(),
        }
    }
    pub fn variant_name(&self, e: EnumRef, idx: usize) -> String {
        match e {
            EnumRef::Option => ["None", "Some"][idx].into(),
            EnumRef::Result => ["Ok", "Err"][idx].into(),
            EnumRef::User(r) => self.enums.get(&r).map(|i| i.variants[idx].0.clone()).unwrap_or_default(),
        }
    }
    pub fn variant_fields(&self, e: EnumRef, idx: usize) -> Vec<String> {
        match (e, idx) {
            (EnumRef::Option, 0) => vec![],
            (EnumRef::Option, _) | (EnumRef::Result, 0) => vec!["value".into()],
            (EnumRef::Result, _) => vec!["error".into()],
            (EnumRef::User(r), i) => self.enums.get(&r).map(|e| e.variants[i].1.iter().map(|f| f.0.clone()).collect()).unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ModTarget {
    User(ModId),
    Std(&'static str),
}

/// Standard modules usable without `use`: the pure core.
pub const PRELUDE: &[&str] = &["list", "str", "int", "float", "map"];

#[derive(Clone, Copy, Debug)]
enum Binding {
    Item(ItemRef),
    Builtin(usize),
    Module(ModTarget),
}

struct Local {
    name: String,
    ty: Ty,
    mutable: bool,
    decl: Span,
    is_let: bool,
}

struct FnCtx {
    scopes: Vec<Vec<Local>>,
    ret: Ty,
    effects: Effects,
    loop_depth: u32,
    lambda_floor: usize,
    effect_insert: Span,
    has_with: bool,
    generics: Vec<String>,
    contract: bool,
}

impl FnCtx {
    fn lookup(&self, name: &str) -> Option<(usize, &Local)> {
        for (i, s) in self.scopes.iter().enumerate().rev() {
            if let Some(l) = s.iter().rev().find(|l| l.name == name) {
                return Some((i, l));
            }
        }
        None
    }
    fn local_names(&self) -> Vec<String> {
        self.scopes.iter().flat_map(|s| s.iter().map(|l| l.name.clone())).collect()
    }
}

const BUILTIN_TYPES: &[&str] = &["Int", "Float", "Bool", "Str", "Unit", "Never", "List", "Map", "Option", "Result"];

/// Names other languages use, mapped to the AGL equivalent. LLMs trained on
/// mainstream code reach for these first, so we answer with a direct fix.
const TYPE_SYNONYMS: &[(&str, &str)] = &[
    ("String", "Str"),
    ("string", "Str"),
    ("str", "Str"),
    ("int", "Int"),
    ("i32", "Int"),
    ("i64", "Int"),
    ("usize", "Int"),
    ("Integer", "Int"),
    ("long", "Int"),
    ("float", "Float"),
    ("f32", "Float"),
    ("f64", "Float"),
    ("double", "Float"),
    ("Double", "Float"),
    ("bool", "Bool"),
    ("boolean", "Bool"),
    ("Boolean", "Bool"),
    ("Vec", "List"),
    ("Array", "List"),
    ("ArrayList", "List"),
    ("HashMap", "Map"),
    ("Dict", "Map"),
    ("Dictionary", "Map"),
    ("void", "Unit"),
    ("None", "Unit"),
    ("Maybe", "Option"),
    ("Optional", "Option"),
];

const VALUE_SYNONYMS: &[(&str, &str, &str)] = &[
    ("println", "io.print", "printing is an effect; add `use std.io` and call `io.print(text)`"),
    ("print", "io.print", "printing is an effect; add `use std.io` and call `io.print(text)`"),
    ("printf", "io.print", "use string interpolation: `io.print(\"x = {x}\")`"),
    ("console", "io.print", "use `io.print(text)` from `std.io`"),
    ("len", "list.len", "AGL has no global `len`; use `list.len(xs)`, `str.len(s)` or `map.len(m)`"),
    ("null", "None", "AGL has no null; use `Option[T]` with `None` / `Some(x)`"),
    ("True", "true", "Bool literals are lower case: `true` and `false`"),
    ("False", "false", "Bool literals are lower case: `true` and `false`"),
    ("nil", "None", "AGL has no null; use `Option[T]` with `None` / `Some(x)`"),
    ("self", "", "AGL has no methods or `self`; write a function taking the value as its first parameter"),
    ("this", "", "AGL has no methods or `this`; write a function taking the value as its first parameter"),
    ("panic", "debug.panic", "add `use std.debug` and call `debug.panic(message)`"),
    ("assert_eq", "", "use the statement `assert a == b`"),
];

/// Rule ablations for the evaluation (`agl check --relax=a,b`). Each flag
/// switches one rule off so its value can be measured; the default is the
/// full language.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Arguments after the first need no label (E0304 off).
    pub labels: bool,
    /// `xs.len()` calls standard-library functions (E0344 off).
    pub methods: bool,
    /// Locals may shadow other locals and module items (E0502 off).
    pub shadowing: bool,
    /// Naming style is not enforced (E0501 off).
    pub naming: bool,
    /// Effects need not be declared (E0401 and E0403 off).
    pub effects: bool,
}

impl Options {
    pub const NAMES: &'static [&'static str] = &["labels", "methods", "shadowing", "naming", "effects"];

    /// Parse a comma-separated list such as `labels,effects`.
    pub fn parse(list: &str) -> Result<Options, String> {
        let mut o = Options::default();
        for n in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            match n {
                "labels" => o.labels = true,
                "methods" => o.methods = true,
                "shadowing" => o.shadowing = true,
                "naming" => o.naming = true,
                "effects" => o.effects = true,
                "all" => o = Options { labels: true, methods: true, shadowing: true, naming: true, effects: true },
                _ => return Err(format!("unknown rule `{}` for --relax (expected one of: {}, all)", n, Options::NAMES.join(", "))),
            }
        }
        Ok(o)
    }
}

pub struct Checker<'p> {
    prog: &'p Program,
    opts: Options,
    pub diags: Vec<Diag>,
    scopes: Vec<HashMap<String, Binding>>,
    item_names: Vec<HashMap<String, usize>>,
    pub out: Checked,
    subst: Vec<Option<Ty>>,
    cur_mod: ModId,
    cur_item: Option<ItemRef>,
    std_mode: bool,
}

/// Process-wide rule ablations, set once from `--relax=...` so every command
/// (check, test, edits, the MCP server) checks under the same rules.
static DEFAULT_OPTIONS: std::sync::OnceLock<Options> = std::sync::OnceLock::new();

pub fn set_default_options(o: Options) {
    let _ = DEFAULT_OPTIONS.set(o);
}

pub fn check(prog: &Program) -> (Checked, Vec<Diag>) {
    check_with(prog, DEFAULT_OPTIONS.get().copied().unwrap_or_default())
}

pub fn check_with(prog: &Program, opts: Options) -> (Checked, Vec<Diag>) {
    let mut c = Checker {
        prog,
        opts,
        diags: vec![],
        scopes: vec![],
        item_names: vec![],
        out: Checked::default(),
        subst: vec![],
        cur_mod: 0,
        cur_item: None,
        std_mode: false,
    };
    c.load_builtins();
    c.build_scopes();
    c.collect_types();
    c.collect_fns();
    c.check_bodies();
    (c.out, c.diags)
}

impl<'p> Checker<'p> {
    // ------------------------------------------------------------------
    // Setup
    // ------------------------------------------------------------------

    fn load_builtins(&mut self) {
        self.std_mode = true;
        let mut ids = 0u32;
        for b in BUILTINS {
            let decl = parse_signature(b.sig, u32::MAX, &mut ids).expect("invalid builtin signature");
            let generics: Vec<String> = decl.generics.iter().map(|g| g.0.clone()).collect();
            let params = decl.params.iter().map(|p| (p.name.0.clone(), self.resolve_type(&p.ty, &generics))).collect();
            let ret = self.resolve_type(&decl.ret, &generics);
            let effects = self.resolve_effects(&decl.effects);
            self.out.builtin_sigs.push(FnSig { generics, params, ret, effects });
        }
        self.std_mode = false;
    }

    fn build_scopes(&mut self) {
        let prog = self.prog;
        for m in &prog.modules {
            let mut names = HashMap::new();
            for (ii, it) in m.items.iter().enumerate() {
                if let Some(n) = it.name() {
                    names.entry(n.to_string()).or_insert(ii);
                }
            }
            self.item_names.push(names);
        }
        for (mi, m) in prog.modules.iter().enumerate() {
            let mut scope: HashMap<String, Binding> = HashMap::new();
            for (ii, it) in m.items.iter().enumerate() {
                let (n, sp) = match it {
                    Item::Fn(f) => (&f.name.0, f.name.1),
                    Item::Record(r) => (&r.name.0, r.name.1),
                    Item::Enum(e) => (&e.name.0, e.name.1),
                    Item::Test(_) => continue,
                };
                if scope.contains_key(n) {
                    self.diags.push(Diag::error("E0203", sp, format!("`{}` is defined more than once in module `{}`", n, m.dotted())));
                    continue;
                }
                scope.insert(n.clone(), Binding::Item(ItemRef { module: mi, index: ii }));
            }
            for u in &m.uses {
                let segs: Vec<&str> = u.path.iter().map(|s| s.0.as_str()).collect();
                let target = if segs[0] == "std" && segs.len() == 2 {
                    match std_lib::module_static(segs[1]) {
                        Some(s) => ModTarget::Std(s),
                        None => continue,
                    }
                } else {
                    match prog.by_name.get(&segs.join(".")) {
                        Some(&id) => ModTarget::User(id),
                        None => continue,
                    }
                };
                match &u.items {
                    None => {
                        let alias = u.path.last().unwrap();
                        if scope.contains_key(&alias.0) {
                            self.diags.push(Diag::error("E0203", alias.1, format!("`{}` is already defined in this module", alias.0)));
                        } else {
                            scope.insert(alias.0.clone(), Binding::Module(target));
                        }
                    }
                    Some(list) => {
                        for (name, sp) in list {
                            let b = match target {
                                ModTarget::User(mid) => match self.item_names[mid].get(name) {
                                    Some(&ii) => {
                                        let it = &prog.modules[mid].items[ii];
                                        if !it.is_pub() {
                                            self.diags.push(
                                                Diag::error("E0208", *sp, format!("`{}` is private to module `{}`", name, prog.modules[mid].dotted()))
                                                    .note("only `pub` items can be imported; make it `pub` or use a public API of that module"),
                                            );
                                        }
                                        self.record_use(*sp, ItemRef { module: mid, index: ii }, None, RefKind::Import);
                                        Binding::Item(ItemRef { module: mid, index: ii })
                                    }
                                    None => {
                                        let mut d = Diag::error("E0204", *sp, format!("module `{}` has no item `{}`", prog.modules[mid].dotted(), name));
                                        if let Some(s) = suggest(name, self.item_names[mid].keys().map(|k| k.as_str())) {
                                            d = d.fix(*sp, s.clone(), format!("did you mean `{}`?", s));
                                        }
                                        self.diags.push(d);
                                        continue;
                                    }
                                },
                                ModTarget::Std(sm) => match std_lib::find(sm, name) {
                                    Some(i) => Binding::Builtin(i),
                                    None => {
                                        let mut d = Diag::error("E0204", *sp, format!("module `std.{}` has no function `{}`", sm, name));
                                        if let Some(s) = suggest(name, BUILTINS.iter().filter(|b| b.module == sm).map(|b| b.name)) {
                                            d = d.fix(*sp, s.clone(), format!("did you mean `{}`?", s));
                                        }
                                        self.diags.push(d);
                                        continue;
                                    }
                                },
                            };
                            if scope.contains_key(name) {
                                self.diags.push(Diag::error("E0203", *sp, format!("`{}` is already defined in this module", name)));
                            } else {
                                scope.insert(name.clone(), b);
                            }
                        }
                    }
                }
            }
            // The prelude: pure core modules are in scope without `use`. Modules
            // that carry an effect (io, fs, net, time, rand, env) must still be
            // imported, so a file's `use` lines list its capabilities.
            for m in PRELUDE {
                if let Some(s) = std_lib::module_static(m) {
                    scope.entry(m.to_string()).or_insert(Binding::Module(ModTarget::Std(s)));
                }
            }
            self.scopes.push(scope);
        }
    }

    fn check_name_style(&mut self, name: &Name, upper: bool, what: &str) {
        if self.opts.naming {
            return;
        }
        if upper && !is_camel(&name.0) {
            let fixed = to_camel(&name.0);
            self.diags.push(
                Diag::error("E0501", name.1, format!("{} `{}` must be UpperCamelCase", what, name.0))
                    .fix(name.1, fixed, "rename to the canonical style"),
            );
        } else if !upper && !is_snake(&name.0) {
            let fixed = to_snake(&name.0);
            self.diags.push(
                Diag::error("E0501", name.1, format!("{} `{}` must be snake_case", what, name.0))
                    .fix(name.1, fixed, "rename to the canonical style"),
            );
        }
    }

    fn collect_types(&mut self) {
        let prog = self.prog;
        for (mi, m) in prog.modules.iter().enumerate() {
            self.cur_mod = mi;
            for (ii, it) in m.items.iter().enumerate() {
                let r = ItemRef { module: mi, index: ii };
                self.cur_item = Some(r);
                match it {
                    Item::Record(rd) => {
                        self.check_name_style(&rd.name, true, "type");
                        let generics: Vec<String> = rd.generics.iter().map(|g| g.0.clone()).collect();
                        for g in &rd.generics {
                            self.check_name_style(g, true, "type parameter");
                        }
                        let mut fields = vec![];
                        let mut seen = HashSet::new();
                        for f in &rd.fields {
                            self.check_name_style(&f.name, false, "field");
                            if !seen.insert(f.name.0.clone()) {
                                self.diags.push(Diag::error("E0203", f.name.1, format!("field `{}` is declared twice", f.name.0)));
                            }
                            let t = self.resolve_type(&f.ty, &generics);
                            fields.push((f.name.0.clone(), t));
                        }
                        self.out.records.insert(r, RecordInfo { name: rd.name.0.clone(), generics, fields });
                    }
                    Item::Enum(ed) => {
                        self.check_name_style(&ed.name, true, "enum");
                        let generics: Vec<String> = ed.generics.iter().map(|g| g.0.clone()).collect();
                        let mut variants = vec![];
                        let mut seen = HashSet::new();
                        for v in &ed.variants {
                            self.check_name_style(&v.name, true, "variant");
                            if !seen.insert(v.name.0.clone()) {
                                self.diags.push(Diag::error("E0203", v.name.1, format!("variant `{}` is declared twice", v.name.0)));
                            }
                            let mut fs = vec![];
                            for f in &v.fields {
                                self.check_name_style(&f.name, false, "field");
                                let t = self.resolve_type(&f.ty, &generics);
                                fs.push((f.name.0.clone(), t));
                            }
                            variants.push((v.name.0.clone(), fs));
                        }
                        self.out.enums.insert(r, EnumInfo { name: ed.name.0.clone(), generics, variants });
                    }
                    _ => {}
                }
            }
        }
        self.cur_item = None;
    }

    fn collect_fns(&mut self) {
        let prog = self.prog;
        for (mi, m) in prog.modules.iter().enumerate() {
            self.cur_mod = mi;
            for (ii, it) in m.items.iter().enumerate() {
                if let Item::Fn(f) = it {
                    let r = ItemRef { module: mi, index: ii };
                    self.cur_item = Some(r);
                    self.check_name_style(&f.name, false, "function");
                    let generics: Vec<String> = f.generics.iter().map(|g| g.0.clone()).collect();
                    let mut params = vec![];
                    let mut seen = HashSet::new();
                    for p in &f.params {
                        self.check_name_style(&p.name, false, "parameter");
                        if !seen.insert(p.name.0.clone()) {
                            self.diags.push(Diag::error("E0203", p.name.1, format!("parameter `{}` is declared twice", p.name.0)));
                        }
                        params.push((p.name.0.clone(), self.resolve_type(&p.ty, &generics)));
                    }
                    let ret = self.resolve_type(&f.ret, &generics);
                    let effects = self.resolve_effects(&f.effects);
                    self.out.fns.insert(r, FnSig { generics, params, ret, effects });
                }
            }
        }
        self.cur_item = None;
    }

    fn check_bodies(&mut self) {
        let prog = self.prog;
        for (mi, m) in prog.modules.iter().enumerate() {
            self.cur_mod = mi;
            for (ii, it) in m.items.iter().enumerate() {
                let r = ItemRef { module: mi, index: ii };
                self.cur_item = Some(r);
                match it {
                    Item::Fn(f) => self.check_fn(r, f),
                    Item::Test(t) => {
                        let mut cx = FnCtx {
                            scopes: vec![vec![]],
                            ret: Ty::Unit,
                            effects: Effects { set: BTreeSet::new(), open: true },
                            loop_depth: 0,
                            lambda_floor: 0,
                            effect_insert: t.span,
                            has_with: false,
                            generics: vec![],
                            contract: false,
                        };
                        let bt = self.check_block(&mut cx, &t.body);
                        if !self.unify(&Ty::Unit, &bt) {
                            let sp = t.body.tail.as_ref().map(|e| e.span).unwrap_or(t.body.span);
                            self.diags.push(Diag::error("E0311", sp, format!("a test body must have type `Unit`, found `{}`", self.show(&bt))));
                        }
                    }
                    _ => {}
                }
            }
        }
        self.cur_item = None;
    }

    // ------------------------------------------------------------------
    // Types
    // ------------------------------------------------------------------

    fn fresh(&mut self) -> Ty {
        self.subst.push(None);
        Ty::Var(self.subst.len() as u32 - 1)
    }

    fn resolve(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Var(v) = t {
            match &self.subst[v as usize] {
                Some(x) => t = x.clone(),
                None => break,
            }
        }
        t
    }

    fn zonk(&self, t: &Ty) -> Ty {
        match self.resolve(t) {
            Ty::List(a) => Ty::List(Box::new(self.zonk(&a))),
            Ty::Map(a, b) => Ty::Map(Box::new(self.zonk(&a)), Box::new(self.zonk(&b))),
            Ty::Option(a) => Ty::Option(Box::new(self.zonk(&a))),
            Ty::Result(a, b) => Ty::Result(Box::new(self.zonk(&a)), Box::new(self.zonk(&b))),
            Ty::Adt(r, n, args) => Ty::Adt(r, n, args.iter().map(|a| self.zonk(a)).collect()),
            Ty::Fn(ps, r, e) => Ty::Fn(ps.iter().map(|p| self.zonk(p)).collect(), Box::new(self.zonk(&r)), e),
            t => t,
        }
    }

    pub fn show(&self, t: &Ty) -> String {
        show_ty(&self.zonk(t))
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Var(x) => x == v,
            Ty::List(a) | Ty::Option(a) => self.occurs(v, &a),
            Ty::Map(a, b) | Ty::Result(a, b) => self.occurs(v, &a) || self.occurs(v, &b),
            Ty::Adt(_, _, args) => args.iter().any(|a| self.occurs(v, a)),
            Ty::Fn(ps, r, _) => ps.iter().any(|p| self.occurs(v, p)) || self.occurs(v, &r),
            _ => false,
        }
    }

    /// Unify `expected` with `actual`. Function effects are directional:
    /// the actual function's effects must be a subset of the expected ones.
    fn unify(&mut self, expected: &Ty, actual: &Ty) -> bool {
        let a = self.resolve(expected);
        let b = self.resolve(actual);
        match (&a, &b) {
            (Ty::Never, _) | (_, Ty::Never) => true,
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(x), t) | (t, Ty::Var(x)) => {
                if self.occurs(*x, t) {
                    false
                } else {
                    self.subst[*x as usize] = Some(t.clone());
                    true
                }
            }
            (Ty::Int, Ty::Int) | (Ty::Float, Ty::Float) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str) | (Ty::Unit, Ty::Unit) => true,
            (Ty::List(x), Ty::List(y)) | (Ty::Option(x), Ty::Option(y)) => self.unify(x, y),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) | (Ty::Result(k1, v1), Ty::Result(k2, v2)) => self.unify(k1, k2) && self.unify(v1, v2),
            (Ty::Adt(r1, _, a1), Ty::Adt(r2, _, a2)) => {
                r1 == r2 && a1.len() == a2.len() && a1.clone().iter().zip(a2.clone().iter()).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Fn(p1, r1, e1), Ty::Fn(p2, r2, e2)) => {
                p1.len() == p2.len()
                    && p1.clone().iter().zip(p2.clone().iter()).all(|(x, y)| self.unify(x, y))
                    && self.unify(r1, r2)
                    && (e1.open || e2.set.is_subset(&e1.set))
            }
            (Ty::Param(x), Ty::Param(y)) => x == y,
            _ => false,
        }
    }

    fn resolve_effects(&mut self, effs: &[Name]) -> Effects {
        let mut e = Effects::default();
        for (n, sp) in effs {
            if self.std_mode && n == "any" {
                e.open = true;
            } else if KNOWN_EFFECTS.iter().any(|(k, _)| k == n) {
                e.set.insert(n.clone());
            } else {
                let mut d = Diag::error("E0402", *sp, format!("unknown effect `{}`", n))
                    .note(format!("effects are a closed set: {}", KNOWN_EFFECTS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")));
                if let Some(s) = suggest(n, KNOWN_EFFECTS.iter().map(|(k, _)| *k)) {
                    d = d.fix(*sp, s.clone(), format!("did you mean `{}`?", s));
                }
                self.diags.push(d);
            }
        }
        e
    }

    fn dep(&mut self, d: Dep) {
        if let Some(r) = self.cur_item {
            self.out.deps.entry(r).or_default().insert(d);
        }
    }

    fn item(&self, r: ItemRef) -> &'p Item {
        &self.prog.modules[r.module].items[r.index]
    }

    fn type_candidates(&self, generics: &[String]) -> Vec<String> {
        let mut c: Vec<String> = BUILTIN_TYPES.iter().map(|s| s.to_string()).collect();
        c.extend(generics.iter().cloned());
        for (k, b) in &self.scopes[self.cur_mod] {
            if let Binding::Item(r) = b {
                if matches!(self.item(*r), Item::Record(_) | Item::Enum(_)) {
                    c.push(k.clone());
                }
            }
        }
        c
    }

    fn resolve_type_item(&mut self, path: &[Name], generics: &[String]) -> Result<ItemRef, Diag> {
        let sp = path[0].1.to(path.last().unwrap().1);
        let found = if path.len() == 1 {
            match self.scopes[self.cur_mod].get(&path[0].0) {
                Some(Binding::Item(r)) if matches!(self.item(*r), Item::Record(_) | Item::Enum(_)) => Some(*r),
                _ => None,
            }
        } else if path.len() == 2 {
            match self.scopes[self.cur_mod].get(&path[0].0) {
                Some(Binding::Module(ModTarget::User(mid))) => match self.item_names[*mid].get(&path[1].0) {
                    Some(&ii) => {
                        let r = ItemRef { module: *mid, index: ii };
                        if !self.item(r).is_pub() {
                            return Err(Diag::error("E0208", sp, format!("type `{}` is private to its module", path[1].0)));
                        }
                        if matches!(self.item(r), Item::Record(_) | Item::Enum(_)) {
                            Some(r)
                        } else {
                            None
                        }
                    }
                    None => None,
                },
                _ => None,
            }
        } else {
            None
        };
        match found {
            Some(r) => {
                self.dep(Dep::Item(r));
                self.record_use(path.last().unwrap().1, r, None, RefKind::Type);
                Ok(r)
            }
            None => {
                let name = path.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(".");
                let mut d = Diag::error("E0202", sp, format!("unknown type `{}`", name));
                if let Some((_, agl)) = TYPE_SYNONYMS.iter().find(|(k, _)| *k == name) {
                    d = d.fix(sp, agl.to_string(), format!("AGL spells this type `{}`", agl));
                } else {
                    let cands = self.type_candidates(generics);
                    if let Some(s) = suggest(&name, cands.iter().map(|s| s.as_str())) {
                        d = d.fix(sp, s.clone(), format!("did you mean `{}`?", s));
                    }
                }
                Err(d)
            }
        }
    }

    fn resolve_type(&mut self, te: &TypeExpr, generics: &[String]) -> Ty {
        match te {
            TypeExpr::Func { params, ret, effects, .. } => {
                let ps = params.iter().map(|p| self.resolve_type(p, generics)).collect();
                let r = self.resolve_type(ret, generics);
                let e = self.resolve_effects(effects);
                Ty::Fn(ps, Box::new(r), e)
            }
            TypeExpr::Named { path, args, span } => {
                let argt: Vec<Ty> = args.iter().map(|a| self.resolve_type(a, generics)).collect();
                if path.len() == 1 {
                    let n = path[0].0.as_str();
                    let arity = match n {
                        "Int" | "Float" | "Bool" | "Str" | "Unit" | "Never" => Some(0),
                        "List" | "Option" => Some(1),
                        "Map" | "Result" => Some(2),
                        _ => None,
                    };
                    if let Some(k) = arity {
                        if argt.len() != k {
                            self.diags.push(Diag::error("E0211", *span, format!("`{}` takes {} type argument(s), found {}", n, k, argt.len())));
                            return self.fresh();
                        }
                        let mut a = argt.into_iter();
                        return match n {
                            "Int" => Ty::Int,
                            "Float" => Ty::Float,
                            "Bool" => Ty::Bool,
                            "Str" => Ty::Str,
                            "Unit" => Ty::Unit,
                            "Never" => Ty::Never,
                            "List" => Ty::List(Box::new(a.next().unwrap())),
                            "Option" => Ty::Option(Box::new(a.next().unwrap())),
                            "Map" => Ty::Map(Box::new(a.next().unwrap()), Box::new(a.next().unwrap())),
                            _ => Ty::Result(Box::new(a.next().unwrap()), Box::new(a.next().unwrap())),
                        };
                    }
                    if generics.iter().any(|g| g == n) {
                        if !argt.is_empty() {
                            self.diags.push(Diag::error("E0211", *span, format!("type parameter `{}` takes no type arguments", n)));
                        }
                        return Ty::Param(n.to_string());
                    }
                }
                if self.std_mode {
                    panic!("unknown type in builtin signature: {:?}", path);
                }
                match self.resolve_type_item(path, generics) {
                    Ok(r) => {
                        let (name, ng) = match self.item(r) {
                            Item::Record(rd) => (rd.name.0.clone(), rd.generics.len()),
                            Item::Enum(ed) => (ed.name.0.clone(), ed.generics.len()),
                            _ => unreachable!(),
                        };
                        if ng != argt.len() {
                            self.diags.push(Diag::error("E0211", *span, format!("`{}` takes {} type argument(s), found {}", name, ng, argt.len())));
                            return self.fresh();
                        }
                        Ty::Adt(r, name, argt)
                    }
                    Err(d) => {
                        self.diags.push(d);
                        self.fresh()
                    }
                }
            }
        }
    }

    fn subst_params(t: &Ty, map: &HashMap<String, Ty>) -> Ty {
        match t {
            Ty::Param(n) => map.get(n).cloned().unwrap_or_else(|| t.clone()),
            Ty::List(a) => Ty::List(Box::new(Self::subst_params(a, map))),
            Ty::Option(a) => Ty::Option(Box::new(Self::subst_params(a, map))),
            Ty::Map(a, b) => Ty::Map(Box::new(Self::subst_params(a, map)), Box::new(Self::subst_params(b, map))),
            Ty::Result(a, b) => Ty::Result(Box::new(Self::subst_params(a, map)), Box::new(Self::subst_params(b, map))),
            Ty::Adt(r, n, args) => Ty::Adt(*r, n.clone(), args.iter().map(|a| Self::subst_params(a, map)).collect()),
            Ty::Fn(ps, r, e) => Ty::Fn(ps.iter().map(|p| Self::subst_params(p, map)).collect(), Box::new(Self::subst_params(r, map)), e.clone()),
            t => t.clone(),
        }
    }

    fn fresh_map(&mut self, generics: &[String]) -> (HashMap<String, Ty>, Vec<Ty>) {
        let mut map = HashMap::new();
        let mut vars = vec![];
        for g in generics {
            let v = self.fresh();
            map.insert(g.clone(), v.clone());
            vars.push(v);
        }
        (map, vars)
    }

    fn instantiate_sig(&mut self, sig: &FnSig) -> Ty {
        let (map, _) = self.fresh_map(&sig.generics);
        Ty::Fn(
            sig.params.iter().map(|(_, t)| Self::subst_params(t, &map)).collect(),
            Box::new(Self::subst_params(&sig.ret, &map)),
            sig.effects.clone(),
        )
    }

    fn instantiate_variant(&mut self, e: EnumRef, idx: usize) -> (Ty, Vec<(String, Ty)>) {
        match e {
            EnumRef::Option => {
                let v = self.fresh();
                let fields = if idx == 0 { vec![] } else { vec![("value".to_string(), v.clone())] };
                (Ty::Option(Box::new(v)), fields)
            }
            EnumRef::Result => {
                let t = self.fresh();
                let er = self.fresh();
                let fields = if idx == 0 { vec![("value".to_string(), t.clone())] } else { vec![("error".to_string(), er.clone())] };
                (Ty::Result(Box::new(t), Box::new(er)), fields)
            }
            EnumRef::User(r) => match self.out.enums.get(&r).cloned() {
                Some(info) => {
                    let (map, vars) = self.fresh_map(&info.generics);
                    let fields = info.variants[idx].1.iter().map(|(n, t)| (n.clone(), Self::subst_params(t, &map))).collect();
                    (Ty::Adt(r, info.name.clone(), vars), fields)
                }
                None => (self.fresh(), vec![]),
            },
        }
    }

    // ------------------------------------------------------------------
    // Name resolution
    // ------------------------------------------------------------------

    fn res_in_item(&mut self, r: ItemRef, rest: &[Name], name: &Name, span: Span) -> Result<Res, Diag> {
        match self.item(r) {
            Item::Fn(_) => {
                if rest.is_empty() {
                    self.dep(Dep::Item(r));
                    self.record_use(name.1, r, None, RefKind::Value);
                    Ok(Res::Fn(r))
                } else {
                    Err(Diag::error("E0206", span, format!("`{}` is a function; it has no member `{}`", name.0, rest[0].0)))
                }
            }
            Item::Enum(ed) => {
                if rest.is_empty() {
                    let ex = ed.variants.first().map(|v| v.name.0.clone()).unwrap_or_default();
                    return Err(Diag::error("E0207", span, format!("enum type `{}` cannot be used as a value", name.0))
                        .note(format!("pick a variant, e.g. `{}.{}`", name.0, ex)));
                }
                if rest.len() > 1 {
                    return Err(Diag::error("E0206", span, format!("variant `{}.{}` has no member `{}`", name.0, rest[0].0, rest[1].0)));
                }
                match ed.variants.iter().position(|v| v.name.0 == rest[0].0) {
                    Some(idx) => {
                        self.dep(Dep::Item(r));
                        self.record_use(name.1, r, Some((idx, rest[0].1)), RefKind::Variant);
                        Ok(Res::Variant(EnumRef::User(r), idx))
                    }
                    None => {
                        let mut d = Diag::error("E0205", rest[0].1, format!("enum `{}` has no variant `{}`", name.0, rest[0].0))
                            .note(format!("variants: {}", ed.variants.iter().map(|v| v.name.0.as_str()).collect::<Vec<_>>().join(", ")));
                        if let Some(s) = suggest(&rest[0].0, ed.variants.iter().map(|v| v.name.0.as_str())) {
                            d = d.fix(rest[0].1, s.clone(), format!("did you mean `{}`?", s));
                        }
                        Err(d)
                    }
                }
            }
            Item::Record(_) => Err(Diag::error("E0207", span, format!("record type `{}` cannot be used as a value", name.0))
                .note(format!("construct it with a literal: `{} {{ field: value, ... }}`", name.0))),
            Item::Test(_) => unreachable!(),
        }
    }

    fn resolve_value_path(&mut self, segs: &[Name], span: Span) -> Result<Res, Diag> {
        let first = &segs[0];
        let binding = self.scopes[self.cur_mod].get(&first.0).copied();
        match binding {
            Some(Binding::Item(r)) => self.res_in_item(r, &segs[1..], first, span),
            Some(Binding::Builtin(i)) => {
                if segs.len() == 1 {
                    self.dep(Dep::Builtin(i));
                    Ok(Res::Builtin(i))
                } else {
                    Err(Diag::error("E0206", span, format!("`{}` is a function; it has no member `{}`", first.0, segs[1].0)))
                }
            }
            Some(Binding::Module(ModTarget::Std(m))) => {
                if segs.len() != 2 {
                    return Err(Diag::error("E0207", span, format!("module `{}` cannot be used as a value; call one of its functions like `{}.name(...)`", first.0, first.0)));
                }
                match std_lib::find(m, &segs[1].0) {
                    Some(i) => {
                        self.dep(Dep::Builtin(i));
                        Ok(Res::Builtin(i))
                    }
                    None => {
                        let mut d = Diag::error("E0204", segs[1].1, format!("module `std.{}` has no function `{}`", m, segs[1].0))
                            .note(format!("functions in std.{}: {}", m, BUILTINS.iter().filter(|b| b.module == m).map(|b| b.name).collect::<Vec<_>>().join(", ")));
                        if let Some(s) = suggest(&segs[1].0, BUILTINS.iter().filter(|b| b.module == m).map(|b| b.name)) {
                            d = d.fix(segs[1].1, s.clone(), format!("did you mean `{}`?", s));
                        }
                        Err(d)
                    }
                }
            }
            Some(Binding::Module(ModTarget::User(mid))) => {
                if segs.len() < 2 {
                    return Err(Diag::error("E0207", span, format!("module `{}` cannot be used as a value", first.0)));
                }
                match self.item_names[mid].get(&segs[1].0) {
                    Some(&ii) => {
                        let r = ItemRef { module: mid, index: ii };
                        if !self.item(r).is_pub() {
                            return Err(Diag::error("E0208", segs[1].1, format!("`{}` is private to module `{}`", segs[1].0, self.prog.modules[mid].dotted())));
                        }
                        self.res_in_item(r, &segs[2..], &segs[1], span)
                    }
                    None => {
                        let mut d = Diag::error("E0204", segs[1].1, format!("module `{}` has no item `{}`", self.prog.modules[mid].dotted(), segs[1].0));
                        if let Some(s) = suggest(&segs[1].0, self.item_names[mid].keys().map(|k| k.as_str())) {
                            d = d.fix(segs[1].1, s.clone(), format!("did you mean `{}`?", s));
                        }
                        Err(d)
                    }
                }
            }
            None => {
                if segs.len() == 1 {
                    match first.0.as_str() {
                        "None" => return Ok(Res::Variant(EnumRef::Option, 0)),
                        "Some" => return Ok(Res::Variant(EnumRef::Option, 1)),
                        "Ok" => return Ok(Res::Variant(EnumRef::Result, 0)),
                        "Err" => return Ok(Res::Variant(EnumRef::Result, 1)),
                        _ => {}
                    }
                }
                let mut d = Diag::error("E0201", first.1, format!("unknown name `{}`", first.0));
                if let Some((_, agl, note)) = VALUE_SYNONYMS.iter().find(|(k, _, _)| *k == first.0) {
                    d = d.note(*note);
                    if !agl.is_empty() {
                        d = d.fix(first.1, agl.to_string(), format!("use `{}`", agl));
                    }
                } else if let Some(m) = std_lib::module_static(&first.0) {
                    d = d.note(format!("to use the standard module, add `use std.{}` at the top of the file", m));
                }
                Err(d)
            }
        }
    }

    fn res_type(&mut self, res: &Res) -> (Ty, Option<Vec<String>>) {
        match res {
            Res::Fn(r) => match self.out.fns.get(r).cloned() {
                Some(sig) => {
                    let labels = sig.params.iter().map(|p| p.0.clone()).collect();
                    (self.instantiate_sig(&sig), Some(labels))
                }
                None => (self.fresh(), None),
            },
            Res::Builtin(i) => {
                let sig = self.out.builtin_sigs[*i].clone();
                let labels = sig.params.iter().map(|p| p.0.clone()).collect();
                (self.instantiate_sig(&sig), Some(labels))
            }
            Res::Variant(e, idx) => {
                let (et, fields) = self.instantiate_variant(*e, *idx);
                if fields.is_empty() {
                    (et, None)
                } else {
                    let labels = fields.iter().map(|f| f.0.clone()).collect();
                    (Ty::Fn(fields.into_iter().map(|f| f.1).collect(), Box::new(et), Effects::default()), Some(labels))
                }
            }
            _ => (self.fresh(), None),
        }
    }

    fn path_display(segs: &[Name]) -> String {
        segs.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(".")
    }

    fn check_path(&mut self, cx: &mut FnCtx, segs: &[Name], id: NodeId, span: Span) -> (Ty, Option<Vec<String>>) {
        if let Some((_, local)) = cx.lookup(&segs[0].0) {
            let mut t = local.ty.clone();
            for seg in &segs[1..] {
                t = self.field_type(&t, seg);
            }
            let res = if segs.len() == 1 {
                Res::Local(segs[0].0.clone())
            } else {
                Res::LocalField(segs[0].0.clone(), segs[1..].iter().map(|s| s.0.clone()).collect())
            };
            self.out.res.insert(id, res);
            return (t, None);
        }
        match self.resolve_value_path(segs, span) {
            Ok(res) => {
                let (t, labels) = self.res_type(&res);
                self.out.res.insert(id, res);
                (t, labels)
            }
            Err(mut d) => {
                if d.code == "E0201" && d.fix.is_none() {
                    let mut cands = cx.local_names();
                    cands.extend(self.scopes[self.cur_mod].keys().cloned());
                    cands.extend(["None", "Some", "Ok", "Err"].iter().map(|s| s.to_string()));
                    if let Some(s) = suggest(&segs[0].0, cands.iter().map(|s| s.as_str())) {
                        d = d.fix(segs[0].1, s.clone(), format!("did you mean `{}`?", s));
                    }
                }
                self.diags.push(d);
                (self.fresh(), None)
            }
        }
    }

    fn field_type(&mut self, t: &Ty, field: &Name) -> Ty {
        match self.resolve(t) {
            Ty::Adt(r, name, args) => {
                if let Some(info) = self.out.records.get(&r).cloned() {
                    let map: HashMap<String, Ty> = info.generics.iter().cloned().zip(args.into_iter()).collect();
                    if let Some((_, ft)) = info.fields.iter().find(|(n, _)| *n == field.0) {
                        return Self::subst_params(ft, &map);
                    }
                    let mut d = Diag::error("E0342", field.1, format!("record `{}` has no field `{}`", name, field.0))
                        .note(format!("fields of `{}`: {}", name, info.fields.iter().map(|f| f.0.as_str()).collect::<Vec<_>>().join(", ")));
                    if let Some(s) = suggest(&field.0, info.fields.iter().map(|f| f.0.as_str())) {
                        d = d.fix(field.1, s.clone(), format!("did you mean `{}`?", s));
                    }
                    self.diags.push(d);
                } else {
                    self.diags.push(
                        Diag::error("E0342", field.1, format!("`{}` is an enum; it has no field `{}`", name, field.0))
                            .note("use `match` to access the fields of a variant"),
                    );
                }
                self.fresh()
            }
            Ty::Var(_) => {
                self.diags.push(
                    Diag::error("E0350", field.1, format!("the type of this value must be known before accessing `.{}`", field.0))
                        .note("add a type annotation, e.g. `let p: Point = ...`"),
                );
                self.fresh()
            }
            Ty::Never => self.fresh(),
            other => {
                let shown = show_ty(&self.zonk(&other));
                let mut d = Diag::error("E0342", field.1, format!("type `{}` has no field `{}`", shown, field.0));
                if let Some(m) = builtin_module_for(&other) {
                    d = d.note(format!("AGL has no methods; functions on `{}` live in `std.{}`, e.g. `{}.{}(value, ...)`", shown, m, m, field.0));
                }
                self.diags.push(d);
                self.fresh()
            }
        }
    }

    // ------------------------------------------------------------------
    // Effects
    // ------------------------------------------------------------------

    fn require_effects(&mut self, cx: &mut FnCtx, eff: &Effects, span: Span, what: &str) {
        if self.opts.effects {
            return;
        }
        for e in eff.set.clone() {
            if cx.effects.open || cx.effects.set.contains(&e) {
                continue;
            }
            if cx.contract {
                self.diags.push(Diag::error("E0403", span, format!("contracts must be pure, but `{}` requires the `{}` effect", what, e)));
                continue;
            }
            let repl = if cx.has_with { format!(" + {}", e) } else { format!(" with {}", e) };
            self.diags.push(
                Diag::error("E0401", span, format!("`{}` requires the `{}` effect, which the enclosing function does not declare", what, e))
                    .note("effects are part of the signature so callers can see what a function does without reading its body")
                    .fix(cx.effect_insert, repl, format!("add `{}` to the enclosing signature", e)),
            );
            cx.effects.set.insert(e);
            cx.has_with = true;
        }
    }

    // ------------------------------------------------------------------
    // Bodies
    // ------------------------------------------------------------------

    fn check_fn(&mut self, r: ItemRef, f: &FnDecl) {
        let Some(sig) = self.out.fns.get(&r).cloned() else { return };
        let mut cx = FnCtx {
            scopes: vec![vec![]],
            ret: sig.ret.clone(),
            effects: sig.effects.clone(),
            loop_depth: 0,
            lambda_floor: 0,
            effect_insert: f.effects_insert,
            has_with: !f.effects.is_empty(),
            generics: sig.generics.clone(),
            contract: false,
        };
        for (p, (_, t)) in f.params.iter().zip(sig.params.iter()) {
            self.declare(&mut cx, &p.name, t.clone(), false, p.name.1, false);
        }
        cx.contract = true;
        let saved = std::mem::take(&mut cx.effects);
        for e in &f.requires {
            let t = self.check_expr(&mut cx, e);
            self.expect_ty(&Ty::Bool, &t, e.span, "a `requires` clause");
        }
        if !f.ensures.is_empty() {
            cx.scopes.push(vec![]);
            self.declare(&mut cx, &("result".to_string(), f.name.1), sig.ret.clone(), false, f.name.1, false);
            for e in &f.ensures {
                let t = self.check_expr(&mut cx, e);
                self.expect_ty(&Ty::Bool, &t, e.span, "an `ensures` clause");
            }
            cx.scopes.pop();
        }
        cx.effects = saved;
        cx.contract = false;
        let bt = self.check_block(&mut cx, &f.body);
        if !self.unify(&sig.ret, &bt) {
            let sp = f.body.tail.as_ref().map(|e| e.span).unwrap_or(f.body.span);
            let mut d = Diag::error(
                "E0311",
                sp,
                format!("`{}` is declared to return `{}` but its body produces `{}`", f.name.0, self.show(&sig.ret), self.show(&bt)),
            );
            if self.resolve(&bt) == Ty::Unit {
                d = d.note("the last expression of a block is its value; end the body with the value to return, or use `return`");
            } else if self.resolve(&sig.ret) == Ty::Unit {
                d = d.note("discard the final value with `let _ = ...` or declare the return type");
            }
            self.diags.push(d);
        }
    }

    fn declare(&mut self, cx: &mut FnCtx, name: &Name, ty: Ty, mutable: bool, decl: Span, is_let: bool) {
        if name.0 == "_" {
            return;
        }
        if name.0 != "result" || is_let {
            self.check_name_style(name, false, "variable");
        }
        if self.opts.shadowing {
        } else if cx.lookup(&name.0).is_some() {
            self.diags.push(
                Diag::error("E0502", name.1, format!("`{}` is already defined in this function", name.0))
                    .note("AGL forbids shadowing so every name has exactly one meaning within a function; choose a distinct, descriptive name"),
            );
        } else if self.scopes[self.cur_mod].contains_key(&name.0) {
            self.diags.push(
                Diag::error("E0502", name.1, format!("local `{}` would shadow the module-level name `{}`", name.0, name.0))
                    .note("choose a distinct, descriptive name"),
            );
        }
        cx.scopes.last_mut().unwrap().push(Local { name: name.0.clone(), ty, mutable, decl, is_let });
    }

    fn expect_ty(&mut self, want: &Ty, got: &Ty, span: Span, what: &str) -> bool {
        if self.unify(want, got) {
            return true;
        }
        let mut d = Diag::error("E0310", span, format!("{} must have type `{}`, found `{}`", what, self.show(want), self.show(got)));
        if let Some(n) = conversion_note(&self.resolve(want), &self.resolve(got)) {
            d = d.note(n);
        }
        self.diags.push(d);
        false
    }

    fn check_block(&mut self, cx: &mut FnCtx, b: &Block) -> Ty {
        cx.scopes.push(vec![]);
        for s in &b.stmts {
            self.check_stmt(cx, s);
        }
        let t = match &b.tail {
            Some(e) => self.check_expr(cx, e),
            None => Ty::Unit,
        };
        cx.scopes.pop();
        t
    }

    fn check_stmt(&mut self, cx: &mut FnCtx, s: &Stmt) {
        match s {
            Stmt::Let { name, mutable, ty, value, span } => {
                let vt = self.check_expr(cx, value);
                let t = match ty {
                    Some(te) => {
                        let gens = cx.generics.clone();
                        let at = self.resolve_type(te, &gens);
                        if !self.unify(&at, &vt) {
                            let mut d = Diag::error("E0310", value.span, format!("`{}` is declared as `{}` but initialized with `{}`", name.0, self.show(&at), self.show(&vt)));
                            if let Some(n) = conversion_note(&self.resolve(&at), &self.resolve(&vt)) {
                                d = d.note(n);
                            }
                            self.diags.push(d);
                        }
                        at
                    }
                    None => vt,
                };
                let kw = Span::new(span.file, span.start, span.start + 3);
                self.declare(cx, name, t, *mutable, kw, true);
            }
            Stmt::Assign { name, value, .. } => {
                let vt = self.check_expr(cx, value);
                let found = cx.lookup(&name.0).map(|(i, l)| (i, l.ty.clone(), l.mutable, l.decl, l.is_let));
                match found {
                    None => {
                        self.diags.push(Diag::error("E0333", name.1, format!("cannot assign to `{}`: it is not a local variable", name.0)));
                    }
                    Some((idx, ty, mutable, decl, is_let)) => {
                        if !mutable {
                            let mut d = Diag::error("E0331", name.1, format!("cannot assign to `{}`: it is immutable", name.0));
                            if is_let {
                                d = d.fix(decl, "var", "declare it with `var` to make it mutable");
                            } else {
                                d = d.note("parameters and pattern bindings are immutable; copy the value into a `var` first");
                            }
                            self.diags.push(d);
                        } else if idx < cx.lambda_floor {
                            self.diags.push(
                                Diag::error("E0332", name.1, format!("cannot assign to `{}` from inside a lambda", name.0))
                                    .note("lambdas capture variables by value; return the new value from the lambda instead"),
                            );
                        }
                        self.expect_ty(&ty, &vt, value.span, &format!("the value assigned to `{}`", name.0));
                    }
                }
            }
            Stmt::While { cond, body, .. } => {
                let ct = self.check_expr(cx, cond);
                self.expect_ty(&Ty::Bool, &ct, cond.span, "a `while` condition");
                cx.loop_depth += 1;
                let bt = self.check_block(cx, body);
                cx.loop_depth -= 1;
                let sp = body.tail.as_ref().map(|e| e.span).unwrap_or(body.span);
                self.expect_ty(&Ty::Unit, &bt, sp, "a loop body");
            }
            Stmt::For { var, iter, body, .. } => {
                let et = match iter {
                    ForIter::Range(a, b) => {
                        let at = self.check_expr(cx, a);
                        self.expect_ty(&Ty::Int, &at, a.span, "a range bound");
                        let bt = self.check_expr(cx, b);
                        self.expect_ty(&Ty::Int, &bt, b.span, "a range bound");
                        Ty::Int
                    }
                    ForIter::Each(x) => {
                        let t = self.check_expr(cx, x);
                        match self.resolve(&t) {
                            Ty::List(el) => *el,
                            Ty::Var(_) => {
                                self.diags.push(Diag::error("E0350", x.span, "the type of this collection must be known; add a type annotation"));
                                self.fresh()
                            }
                            other => {
                                let mut d = Diag::error("E0343", x.span, format!("cannot iterate over `{}`; `for` iterates over a List or a range `a..b`", self.show(&other)));
                                match other {
                                    Ty::Map(..) => d = d.note("iterate over `map.keys(m)` or `map.values(m)`"),
                                    Ty::Str => d = d.note("iterate over `str.chars(s)`"),
                                    _ => {}
                                }
                                self.diags.push(d);
                                self.fresh()
                            }
                        }
                    }
                };
                cx.scopes.push(vec![]);
                self.declare(cx, var, et, false, var.1, false);
                cx.loop_depth += 1;
                let bt = self.check_block(cx, body);
                cx.loop_depth -= 1;
                cx.scopes.pop();
                let sp = body.tail.as_ref().map(|e| e.span).unwrap_or(body.span);
                self.expect_ty(&Ty::Unit, &bt, sp, "a loop body");
            }
            Stmt::Expr(e) => {
                let t = self.check_expr(cx, e);
                match self.resolve(&t) {
                    Ty::Unit | Ty::Never | Ty::Var(_) => {}
                    other => {
                        let mut d = Diag::error("E0370", e.span, format!("the value of this expression (type `{}`) is unused", self.show(&other)))
                            .fix(e.span.at_start(), "let _ = ", "explicitly discard the value");
                        if matches!(other, Ty::List(_) | Ty::Map(..) | Ty::Adt(..)) {
                            d = d.note("values are immutable: functions like `list.push` return a new value; assign it, e.g. `xs = list.push(xs, item: x)`");
                        }
                        self.diags.push(d);
                    }
                }
            }
        }
    }

    fn join(&mut self, a: &Ty, b: &Ty, span: Span, what: &str) -> Ty {
        if self.resolve(a) == Ty::Never {
            return b.clone();
        }
        if self.resolve(b) == Ty::Never {
            return a.clone();
        }
        if !self.unify(a, b) {
            self.diags.push(Diag::error("E0317", span, format!("{} have different types: `{}` and `{}`", what, self.show(a), self.show(b))));
        }
        a.clone()
    }

    fn check_expr(&mut self, cx: &mut FnCtx, e: &Expr) -> Ty {
        match &e.kind {
            ExprKind::Int(_) => Ty::Int,
            ExprKind::Float(_) => Ty::Float,
            ExprKind::Bool(_) => Ty::Bool,
            ExprKind::Unit => Ty::Unit,
            ExprKind::Str(parts) => {
                for p in parts {
                    if let StrPart::Expr(x) = p {
                        let t = self.check_expr(cx, x);
                        if matches!(self.resolve(&t), Ty::Fn(..)) {
                            self.diags.push(Diag::error("E0315", x.span, "a function cannot be interpolated into a string"));
                        }
                    }
                }
                Ty::Str
            }
            ExprKind::Path(segs) => self.check_path(cx, segs, e.id, e.span).0,
            ExprKind::Field(base, name) => {
                let bt = self.check_expr(cx, base);
                self.field_type(&bt, name)
            }
            ExprKind::Call { callee, args } => self.check_call(cx, callee, args, e.span),
            ExprKind::Index(base, idx) => {
                let bt = self.check_expr(cx, base);
                let it = self.check_expr(cx, idx);
                self.expect_ty(&Ty::Int, &it, idx.span, "a list index");
                match self.resolve(&bt) {
                    Ty::List(t) => *t,
                    Ty::Var(_) => {
                        self.diags.push(Diag::error("E0350", base.span, "the type of this value must be known before indexing; add a type annotation"));
                        self.fresh()
                    }
                    other => {
                        let mut d = Diag::error("E0343", e.span, format!("cannot index into `{}`; only lists support `xs[i]`", self.show(&other)));
                        if let Ty::Map(..) = other {
                            d = d.note("use `map.get(m, key: k)`, which returns an Option");
                        }
                        self.diags.push(d);
                        self.fresh()
                    }
                }
            }
            ExprKind::Unary(op, x) => {
                let t = self.check_expr(cx, x);
                match op {
                    UnOp::Not => {
                        self.expect_ty(&Ty::Bool, &t, x.span, "the operand of `not`");
                        Ty::Bool
                    }
                    UnOp::Neg => match self.resolve(&t) {
                        Ty::Int | Ty::Float => t,
                        Ty::Var(_) => {
                            self.unify(&Ty::Int, &t);
                            Ty::Int
                        }
                        other => {
                            self.diags.push(Diag::error("E0313", e.span, format!("cannot negate a value of type `{}`", self.show(&other))));
                            self.fresh()
                        }
                    },
                }
            }
            ExprKind::Binary(op, l, r) => self.check_binary(cx, *op, l, r, e.span),
            ExprKind::If { cond, then, els } => {
                let ct = self.check_expr(cx, cond);
                self.expect_ty(&Ty::Bool, &ct, cond.span, "an `if` condition");
                let tt = self.check_block(cx, then);
                match els {
                    Some(x) => {
                        let et = self.check_expr(cx, x);
                        self.join(&tt, &et, e.span, "the branches of this `if`")
                    }
                    None => {
                        if !self.unify(&Ty::Unit, &tt) {
                            let sp = then.tail.as_ref().map(|t| t.span).unwrap_or(then.span);
                            self.diags.push(
                                Diag::error("E0316", sp, format!("an `if` without `else` must produce `Unit`, but this branch produces `{}`", self.show(&tt)))
                                    .note("add an `else` branch to use `if` as a value"),
                            );
                        }
                        Ty::Unit
                    }
                }
            }
            ExprKind::Match { scrut, arms } => {
                let st = self.check_expr(cx, scrut);
                let mut result = Ty::Never;
                for arm in arms {
                    cx.scopes.push(vec![]);
                    self.check_pattern(cx, &arm.pat, &st);
                    if let Some(g) = &arm.guard {
                        let gt = self.check_expr(cx, g);
                        self.expect_ty(&Ty::Bool, &gt, g.span, "a match guard");
                    }
                    let bt = self.check_expr(cx, &arm.body);
                    cx.scopes.pop();
                    result = self.join(&result, &bt, arm.body.span, "the arms of this `match`");
                }
                self.check_exhaustive(&st, arms, scrut.span);
                result
            }
            ExprKind::Block(b) => self.check_block(cx, b),
            ExprKind::Lambda(l) => self.check_lambda(cx, l),
            ExprKind::RecordLit { path, fields } => self.check_record_lit(cx, e, path, fields),
            ExprKind::With { base, fields } => {
                let bt = self.check_expr(cx, base);
                let rb = self.resolve(&bt);
                if !matches!(&rb, Ty::Adt(r, ..) if self.out.records.contains_key(r)) {
                    if !matches!(rb, Ty::Var(_)) {
                        self.diags.push(Diag::error("E0346", base.span, format!("`with` updates records, but this value has type `{}`", self.show(&rb))));
                    } else {
                        self.diags.push(Diag::error("E0350", base.span, "the type of this value must be known before `with`; add a type annotation"));
                    }
                    for f in fields {
                        self.check_expr(cx, &f.value);
                    }
                    return bt;
                }
                let mut seen = HashSet::new();
                for f in fields {
                    if !seen.insert(f.name.0.clone()) {
                        self.diags.push(Diag::error("E0203", f.name.1, format!("field `{}` is given twice", f.name.0)));
                    }
                    let ft = self.field_type(&bt, &f.name);
                    let vt = self.check_expr(cx, &f.value);
                    self.expect_ty(&ft, &vt, f.value.span, &format!("field `{}`", f.name.0));
                }
                bt
            }
            ExprKind::List(items) => {
                let el = self.fresh();
                for it in items {
                    let t = self.check_expr(cx, it);
                    self.expect_ty(&el, &t, it.span, "every list element");
                }
                Ty::List(Box::new(el))
            }
            ExprKind::Try(x) => {
                let t = self.check_expr(cx, x);
                match self.resolve(&t) {
                    Ty::Result(ok, err) => {
                        let v = self.fresh();
                        let want = Ty::Result(Box::new(v), err.clone());
                        if !self.unify(&cx.ret, &want) {
                            self.diags.push(
                                Diag::error("E0361", e.span, format!("`?` propagates `Err` of type `{}`, but the enclosing function returns `{}`", self.show(&err), self.show(&cx.ret)))
                                    .note(format!("the enclosing function must return `Result[_, {}]`; otherwise handle the error with `match`", self.show(&err))),
                            );
                        }
                        *ok
                    }
                    Ty::Option(v) => {
                        let fv = self.fresh();
                        if !self.unify(&cx.ret, &Ty::Option(Box::new(fv))) {
                            self.diags.push(
                                Diag::error("E0361", e.span, format!("`?` on an Option propagates `None`, but the enclosing function returns `{}`", self.show(&cx.ret)))
                                    .note("the enclosing function must return an `Option`; otherwise handle `None` with `match`"),
                            );
                        }
                        *v
                    }
                    Ty::Var(_) => {
                        self.diags.push(Diag::error("E0350", x.span, "the type of this value must be known before `?`"));
                        self.fresh()
                    }
                    other => {
                        self.diags.push(Diag::error("E0361", e.span, format!("`?` applies to `Result` or `Option`, found `{}`", self.show(&other))));
                        self.fresh()
                    }
                }
            }
            ExprKind::Return(v) => {
                let t = match v {
                    Some(x) => self.check_expr(cx, x),
                    None => Ty::Unit,
                };
                let ret = cx.ret.clone();
                if !self.unify(&ret, &t) {
                    self.diags.push(Diag::error("E0311", e.span, format!("`return` gives `{}`, but the enclosing function returns `{}`", self.show(&t), self.show(&ret))));
                }
                Ty::Never
            }
            ExprKind::Assert(cond) => {
                let t = self.check_expr(cx, cond);
                self.expect_ty(&Ty::Bool, &t, cond.span, "an `assert` condition");
                Ty::Unit
            }
            ExprKind::Break | ExprKind::Continue => {
                if cx.loop_depth == 0 {
                    self.diags.push(Diag::error("E0360", e.span, "`break` and `continue` are only allowed inside a loop"));
                }
                Ty::Never
            }
        }
    }

    fn check_binary(&mut self, cx: &mut FnCtx, op: BinOp, l: &Expr, r: &Expr, span: Span) -> Ty {
        let lt = self.check_expr(cx, l);
        let rt = self.check_expr(cx, r);
        if matches!(op, BinOp::And | BinOp::Or) {
            self.expect_ty(&Ty::Bool, &lt, l.span, &format!("the left operand of `{}`", op.text()));
            self.expect_ty(&Ty::Bool, &rt, r.span, &format!("the right operand of `{}`", op.text()));
            return Ty::Bool;
        }
        if !self.unify(&lt, &rt) {
            let mut d = Diag::error("E0312", span, format!("operands of `{}` have different types: `{}` and `{}`", op.text(), self.show(&lt), self.show(&rt)));
            match (self.resolve(&lt), self.resolve(&rt)) {
                (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => {
                    d = d.note("AGL never converts numbers implicitly; convert one side with `int.to_float(x)` or `float.to_int(x)`");
                }
                (Ty::Str, _) | (_, Ty::Str) => {
                    d = d.note("to build a string from other values use interpolation: `\"{a}{b}\"`");
                }
                _ => {}
            }
            self.diags.push(d);
            return if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem) { self.fresh() } else { Ty::Bool };
        }
        let t = self.resolve(&lt);
        let t = if let Ty::Var(_) = t {
            self.unify(&Ty::Int, &lt);
            Ty::Int
        } else {
            t
        };
        let ok = match op {
            BinOp::Eq | BinOp::Ne => !matches!(t, Ty::Fn(..)),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => matches!(t, Ty::Int | Ty::Float | Ty::Str | Ty::Never),
            BinOp::Add => matches!(t, Ty::Int | Ty::Float | Ty::Str | Ty::Never),
            _ => matches!(t, Ty::Int | Ty::Float | Ty::Never),
        };
        if !ok {
            let mut d = Diag::error("E0313", span, format!("operator `{}` is not defined for `{}`", op.text(), self.show(&t)));
            if op == BinOp::Add && matches!(t, Ty::List(_)) {
                d = d.note("use `list.concat(xs, other: ys)`");
            }
            self.diags.push(d);
        }
        match op {
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => Ty::Bool,
            _ => t,
        }
    }

    fn check_call(&mut self, cx: &mut FnCtx, callee: &Expr, args: &[Arg], span: Span) -> Ty {
        // `xs.len()` style method calls: AGL has none, but the intent is clear.
        if let ExprKind::Path(segs) = &callee.kind {
            if segs.len() >= 2 && cx.lookup(&segs[0].0).is_some() {
                let local_ty = cx.lookup(&segs[0].0).map(|(_, l)| l.ty.clone()).unwrap();
                let mut bt = local_ty;
                let mut ok = true;
                for seg in &segs[1..segs.len() - 1] {
                    match self.resolve(&bt) {
                        Ty::Adt(r, _, _) if self.out.records.contains_key(&r) => {
                            let n = self.diags.len();
                            bt = self.field_type(&bt, seg);
                            if self.diags.len() != n {
                                ok = false;
                            }
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    let method = segs.last().unwrap();
                    if let Some(m) = builtin_module_for(&self.resolve(&bt)) {
                        if let Some(i) = std_lib::find(m, &method.0) {
                            if self.opts.methods {
                                let name = format!("{}.{}", Self::path_display(&segs[..segs.len() - 1]), method.0);
                                let fields = segs[1..segs.len() - 1].iter().map(|n| n.0.clone()).collect();
                                let res = Res::Method(i, segs[0].0.clone(), fields);
                                return self.check_method_call(cx, callee, name, res, i, bt, args, span);
                            }
                            let base = Self::path_display(&segs[..segs.len() - 1]);
                            let sig = &self.out.builtin_sigs[i];
                            let mut parts = vec![base.clone()];
                            for (k, a) in args.iter().enumerate() {
                                let label = sig.params.get(k + 1).map(|p| p.0.clone()).unwrap_or_else(|| "arg".into());
                                parts.push(format!("{}: {}", label, self.prog.sm.snippet(a.value.span)));
                            }
                            let repl = format!("{}.{}({})", m, method.0, parts.join(", "));
                            let mut d = Diag::error("E0344", span, format!("AGL has no methods: `{}.{}(...)` is written `{}.{}({}, ...)`", base, method.0, m, method.0, base))
                                .fix(span, repl, "call the standard library function");
                            if !matches!(self.scopes[self.cur_mod].get(m), Some(Binding::Module(ModTarget::Std(_)))) {
                                d = d.note(format!("also add `use std.{}` at the top of the file", m));
                            }
                            self.diags.push(d);
                            for a in args {
                                self.check_expr(cx, &a.value);
                            }
                            return self.fresh();
                        }
                    }
                }
            }
        }

        if self.opts.methods {
            if let ExprKind::Field(recv, method) = &callee.kind {
                let n = self.diags.len();
                let rt = self.check_expr(cx, recv);
                let rt = self.resolve(&rt);
                if let Some(i) = builtin_module_for(&rt).and_then(|m| std_lib::find(m, &method.0)) {
                    let name = format!("{}.{}", builtin_module_for(&rt).unwrap(), method.0);
                    return self.check_method_call(cx, callee, name, Res::MethodOn(i), i, rt, args, span);
                }
                // Not a builtin method: fall through; drop the receiver's diagnostics, it is checked again.
                self.diags.truncate(n);
            }
        }
        let (fty, labels, name) = match &callee.kind {
            ExprKind::Path(segs) => {
                let (t, l) = self.check_path(cx, segs, callee.id, callee.span);
                (t, l, Self::path_display(segs))
            }
            _ => (self.check_expr(cx, callee), None, "this function".to_string()),
        };
        let (params, ret, eff) = match self.resolve(&fty) {
            Ty::Fn(p, r, e) => (p, *r, e),
            Ty::Var(_) => {
                for a in args {
                    self.check_expr(cx, &a.value);
                }
                return self.fresh();
            }
            other => {
                self.diags.push(Diag::error("E0302", callee.span, format!("`{}` is not a function; it has type `{}`", name, self.show(&other))));
                for a in args {
                    self.check_expr(cx, &a.value);
                }
                return self.fresh();
            }
        };
        if args.len() != params.len() {
            let mut d = Diag::error("E0303", span, format!("`{}` takes {} argument(s) but {} were given", name, params.len(), args.len()));
            if let Some(ls) = &labels {
                let sig: Vec<String> = ls.iter().zip(params.iter()).map(|(l, t)| format!("{}: {}", l, self.show(t))).collect();
                d = d.note(format!("signature: {}({}) -> {}", name, sig.join(", "), self.show(&ret)));
            }
            self.diags.push(d);
            for a in args {
                self.check_expr(cx, &a.value);
            }
            return ret;
        }
        for (i, a) in args.iter().enumerate() {
            match (&labels, &a.label) {
                (Some(ls), Some(l)) if l.0 != ls[i] => {
                    self.diags.push(
                        Diag::error("E0305", l.1, format!("argument {} of `{}` is labelled `{}`, but the parameter is named `{}`", i + 1, name, l.0, ls[i]))
                            .note("arguments are given in declaration order and labelled with the parameter name")
                            .fix(l.1, ls[i].clone(), "use the parameter name"),
                    );
                }
                (Some(ls), None) if i > 0 && !self.opts.labels => {
                    self.diags.push(
                        Diag::error("E0304", a.value.span, format!("argument {} of `{}` must be labelled `{}:`", i + 1, name, ls[i]))
                            .note("every argument after the first is labelled, so call sites stay correct when reviewed or edited")
                            .fix(a.value.span.at_start(), format!("{}: ", ls[i]), "add the label"),
                    );
                }
                (None, Some(l)) => {
                    self.diags.push(
                        Diag::error("E0306", l.1, "labels can only be used when calling a named function")
                            .fix(Span::new(l.1.file, l.1.start, a.value.span.start), "", "remove the label"),
                    );
                }
                _ => {}
            }
            let at = self.check_expr(cx, &a.value);
            let pt = params[i].clone();
            if !self.unify(&pt, &at) {
                let pname = labels.as_ref().map(|l| format!("`{}` ", l[i])).unwrap_or_default();
                let mut d = Diag::error("E0310", a.value.span, format!("argument {}of `{}` expects `{}`, found `{}`", pname, name, self.show(&pt), self.show(&at)));
                if let Some(n) = conversion_note(&self.resolve(&pt), &self.resolve(&at)) {
                    d = d.note(n);
                }
                if let (Ty::Fn(_, _, pe), Ty::Fn(_, _, ae)) = (self.resolve(&pt), self.resolve(&at)) {
                    if !pe.open && !ae.set.is_subset(&pe.set) {
                        d = d.note("the function passed has effects the parameter type does not allow");
                    }
                }
                self.diags.push(d);
            }
            if let Ty::Fn(_, _, pe) = self.resolve(&pt) {
                if pe.open {
                    if let Ty::Fn(_, _, ae) = self.resolve(&at) {
                        self.require_effects(cx, &ae, a.value.span, "the function passed here");
                    }
                }
            }
        }
        self.require_effects(cx, &eff, callee.span, &name);
        ret
    }

    /// `recv.f(args)` under `--relax=methods`: type-check it as the
    /// standard-library call `m.f(recv, args)`. Labels are optional.
    #[allow(clippy::too_many_arguments)]
    fn check_method_call(&mut self, cx: &mut FnCtx, callee: &Expr, name: String, res: Res, i: usize, recv: Ty, args: &[Arg], span: Span) -> Ty {
        self.dep(Dep::Builtin(i));
        let sig = self.out.builtin_sigs[i].clone();
        let Ty::Fn(params, ret, eff) = self.instantiate_sig(&sig) else { unreachable!() };
        self.unify(&params[0], &recv);
        if args.len() + 1 != params.len() {
            self.diags.push(Diag::error("E0303", span, format!("`{}` takes {} argument(s) but {} were given", name, params.len() - 1, args.len())));
            for a in args {
                self.check_expr(cx, &a.value);
            }
            return *ret;
        }
        for (k, a) in args.iter().enumerate() {
            if let Some(l) = &a.label {
                if l.0 != sig.params[k + 1].0 {
                    self.diags.push(Diag::error("E0305", l.1, format!("argument {} of `{}` is labelled `{}`, but the parameter is named `{}`", k + 1, name, l.0, sig.params[k + 1].0)));
                }
            }
            let at = self.check_expr(cx, &a.value);
            let pt = params[k + 1].clone();
            if !self.unify(&pt, &at) {
                self.diags.push(Diag::error("E0310", a.value.span, format!("argument {} of `{}` expects `{}`, found `{}`", k + 1, name, self.show(&pt), self.show(&at))));
            }
            if let (Ty::Fn(_, _, pe), Ty::Fn(_, _, ae)) = (self.resolve(&pt), self.resolve(&at)) {
                if pe.open {
                    self.require_effects(cx, &ae, a.value.span, "the function passed here");
                }
            }
        }
        self.require_effects(cx, &eff, callee.span, &name);
        self.out.res.insert(callee.id, res);
        *ret
    }

    fn check_lambda(&mut self, cx: &mut FnCtx, l: &Lambda) -> Ty {
        let gens = cx.generics.clone();
        let pts: Vec<Ty> = l.params.iter().map(|p| self.resolve_type(&p.ty, &gens)).collect();
        let ret = self.resolve_type(&l.ret, &gens);
        let eff = self.resolve_effects(&l.effects);
        let saved_ret = std::mem::replace(&mut cx.ret, ret.clone());
        let saved_eff = std::mem::replace(&mut cx.effects, eff.clone());
        let saved_loop = std::mem::replace(&mut cx.loop_depth, 0);
        let saved_floor = std::mem::replace(&mut cx.lambda_floor, cx.scopes.len());
        let saved_ins = std::mem::replace(&mut cx.effect_insert, l.effects_insert);
        let saved_with = std::mem::replace(&mut cx.has_with, !l.effects.is_empty());
        let saved_contract = std::mem::replace(&mut cx.contract, false);
        cx.scopes.push(vec![]);
        for (p, t) in l.params.iter().zip(pts.iter()) {
            self.declare(cx, &p.name, t.clone(), false, p.name.1, false);
        }
        let bt = self.check_block(cx, &l.body);
        if !self.unify(&ret, &bt) {
            let sp = l.body.tail.as_ref().map(|e| e.span).unwrap_or(l.body.span);
            self.diags.push(Diag::error("E0311", sp, format!("this lambda is declared to return `{}` but its body produces `{}`", self.show(&ret), self.show(&bt))));
        }
        cx.scopes.pop();
        cx.ret = saved_ret;
        cx.effects = saved_eff;
        cx.loop_depth = saved_loop;
        cx.lambda_floor = saved_floor;
        cx.effect_insert = saved_ins;
        cx.has_with = saved_with;
        cx.contract = saved_contract;
        Ty::Fn(pts, Box::new(ret), eff)
    }

    fn check_record_lit(&mut self, cx: &mut FnCtx, e: &Expr, path: &[Name], fields: &[FieldInit]) -> Ty {
        let gens = cx.generics.clone();
        let r = match self.resolve_type_item(path, &gens) {
            Ok(r) if self.out.records.contains_key(&r) => r,
            Ok(_) => {
                self.diags.push(
                    Diag::error("E0345", e.span, format!("`{}` is an enum, not a record", Self::path_display(path)))
                        .note("construct a variant with a call, e.g. `Shape.Circle(center: c, radius: r)`"),
                );
                for f in fields {
                    self.check_expr(cx, &f.value);
                }
                return self.fresh();
            }
            Err(d) => {
                self.diags.push(d);
                for f in fields {
                    self.check_expr(cx, &f.value);
                }
                return self.fresh();
            }
        };
        self.out.res.insert(e.id, Res::Record(r));
        let info = self.out.records[&r].clone();
        let (map, vars) = self.fresh_map(&info.generics);
        let mut seen = HashSet::new();
        for f in fields {
            let vt = self.check_expr(cx, &f.value);
            if !seen.insert(f.name.0.clone()) {
                self.diags.push(Diag::error("E0203", f.name.1, format!("field `{}` is given twice", f.name.0)));
                continue;
            }
            match info.fields.iter().find(|(n, _)| *n == f.name.0) {
                Some((_, ft)) => {
                    let ft = Self::subst_params(ft, &map);
                    self.expect_ty(&ft, &vt, f.value.span, &format!("field `{}` of `{}`", f.name.0, info.name));
                }
                None => {
                    let mut d = Diag::error("E0340", f.name.1, format!("record `{}` has no field `{}`", info.name, f.name.0))
                        .note(format!("fields of `{}`: {}", info.name, info.fields.iter().map(|f| f.0.as_str()).collect::<Vec<_>>().join(", ")));
                    if let Some(s) = suggest(&f.name.0, info.fields.iter().map(|f| f.0.as_str())) {
                        d = d.fix(f.name.1, s.clone(), format!("did you mean `{}`?", s));
                    }
                    self.diags.push(d);
                }
            }
        }
        let missing: Vec<String> = info.fields.iter().filter(|(n, _)| !seen.contains(n)).map(|(n, t)| format!("{}: {}", n, show_ty(t))).collect();
        if !missing.is_empty() {
            self.diags.push(
                Diag::error("E0341", e.span, format!("missing field(s) in `{}` literal: {}", info.name, missing.join(", ")))
                    .note("records have no default values; every field must be given"),
            );
        }
        Ty::Adt(r, info.name.clone(), vars)
    }

    fn check_pattern(&mut self, cx: &mut FnCtx, pat: &Pattern, ty: &Ty) {
        match pat {
            Pattern::Wild(_) => {}
            Pattern::Bind(n) => self.declare(cx, n, ty.clone(), false, n.1, false),
            Pattern::Int(_, sp) => {
                self.expect_ty(ty, &Ty::Int, *sp, "this pattern's value");
            }
            Pattern::Str(_, sp) => {
                self.expect_ty(ty, &Ty::Str, *sp, "this pattern's value");
            }
            Pattern::Bool(_, sp) => {
                self.expect_ty(ty, &Ty::Bool, *sp, "this pattern's value");
            }
            Pattern::Variant { path, args, span, id } => match self.resolve_value_path(path, *span) {
                Ok(Res::Variant(en, idx)) => {
                    self.out.res.insert(*id, Res::Variant(en, idx));
                    let (et, fields) = self.instantiate_variant(en, idx);
                    if !self.unify(ty, &et) {
                        self.diags.push(Diag::error(
                            "E0321",
                            *span,
                            format!("pattern `{}` has type `{}`, but the matched value has type `{}`", Self::path_display(path), self.show(&et), self.show(ty)),
                        ));
                    }
                    if args.len() != fields.len() {
                        let shape = if fields.is_empty() {
                            Self::path_display(path)
                        } else {
                            format!("{}({})", Self::path_display(path), fields.iter().map(|f| f.0.as_str()).collect::<Vec<_>>().join(", "))
                        };
                        self.diags.push(
                            Diag::error("E0323", *span, format!("variant `{}` has {} field(s), but the pattern has {}", Self::path_display(path), fields.len(), args.len()))
                                .note(format!("write the pattern as `{}` (use `_` to ignore a field)", shape)),
                        );
                        for a in args {
                            let t = self.fresh();
                            self.check_pattern(cx, a, &t);
                        }
                    } else {
                        for (a, (_, ft)) in args.iter().zip(fields.iter()) {
                            self.check_pattern(cx, a, ft);
                        }
                    }
                }
                Ok(_) => {
                    self.diags.push(Diag::error("E0322", *span, format!("`{}` is not an enum variant", Self::path_display(path))));
                }
                Err(mut d) => {
                    if d.code == "E0201" {
                        d = d.note("lower-case names in patterns bind variables; variants are written `Enum.Variant` (or `Some`, `None`, `Ok`, `Err`)");
                    }
                    self.diags.push(d);
                }
            },
        }
    }

    fn check_exhaustive(&mut self, st: &Ty, arms: &[Arm], span: Span) {
        if arms.iter().any(|a| a.guard.is_none() && a.pat.irrefutable()) {
            return;
        }
        let t = self.resolve(st);
        let names: Vec<String> = match &t {
            Ty::Bool => {
                let has = |b: bool| arms.iter().any(|a| a.guard.is_none() && matches!(a.pat, Pattern::Bool(x, _) if x == b));
                let mut missing = vec![];
                if !has(true) {
                    missing.push("true".to_string());
                }
                if !has(false) {
                    missing.push("false".to_string());
                }
                if !missing.is_empty() {
                    self.diags.push(Diag::error("E0320", span, format!("non-exhaustive match: missing {}", missing.join(", "))));
                }
                return;
            }
            Ty::Option(_) => vec!["None".into(), "Some(_)".into()],
            Ty::Result(..) => vec!["Ok(_)".into(), "Err(_)".into()],
            Ty::Adt(r, name, _) if self.out.enums.contains_key(r) => self.out.enums[r]
                .variants
                .iter()
                .map(|(v, fs)| {
                    if fs.is_empty() {
                        format!("{}.{}", name, v)
                    } else {
                        format!("{}.{}({})", name, v, vec!["_"; fs.len()].join(", "))
                    }
                })
                .collect(),
            Ty::Var(_) | Ty::Never => return,
            other => {
                self.diags.push(
                    Diag::error("E0320", span, format!("a match on `{}` needs a catch-all arm", self.show(other)))
                        .note("add `_ => ...` as the last arm"),
                );
                return;
            }
        };
        let mut covered = HashSet::new();
        for a in arms {
            if a.guard.is_some() {
                continue;
            }
            if let Pattern::Variant { id, args, .. } = &a.pat {
                if args.iter().all(|p| p.irrefutable()) {
                    if let Some(Res::Variant(_, idx)) = self.out.res.get(id) {
                        covered.insert(*idx);
                    }
                }
            }
        }
        let missing: Vec<String> = names.iter().enumerate().filter(|(i, _)| !covered.contains(i)).map(|(_, n)| format!("`{}`", n)).collect();
        if !missing.is_empty() {
            self.diags.push(
                Diag::error("E0320", span, format!("non-exhaustive match: missing {}", missing.join(", ")))
                    .note("add an arm for each missing case; prefer explicit arms over `_` so that adding a variant later is a compile error at every match"),
            );
        }
    }
}

// ----------------------------------------------------------------------
// Reference index for agent tooling (`agl users`, `agl rename`). Kept
// apart from the checking logic: recording never affects diagnostics.
// ----------------------------------------------------------------------

impl Checker<'_> {
    fn record_use(&mut self, span: Span, item: ItemRef, variant: Option<(usize, Span)>, kind: RefKind) {
        if !self.std_mode {
            self.out.refs.push(ItemUse { span, item, variant, from: self.cur_item, kind });
        }
    }
}

pub fn show_ty(t: &Ty) -> String {
    match t {
        Ty::Int => "Int".into(),
        Ty::Float => "Float".into(),
        Ty::Bool => "Bool".into(),
        Ty::Str => "Str".into(),
        Ty::Unit => "Unit".into(),
        Ty::Never => "Never".into(),
        Ty::List(a) => format!("List[{}]", show_ty(a)),
        Ty::Option(a) => format!("Option[{}]", show_ty(a)),
        Ty::Map(a, b) => format!("Map[{}, {}]", show_ty(a), show_ty(b)),
        Ty::Result(a, b) => format!("Result[{}, {}]", show_ty(a), show_ty(b)),
        Ty::Adt(_, n, args) => {
            if args.is_empty() {
                n.clone()
            } else {
                format!("{}[{}]", n, args.iter().map(show_ty).collect::<Vec<_>>().join(", "))
            }
        }
        Ty::Fn(ps, r, e) => {
            let mut s = format!("fn({}) -> {}", ps.iter().map(show_ty).collect::<Vec<_>>().join(", "), show_ty(r));
            let mut effs: Vec<String> = e.set.iter().cloned().collect();
            if e.open {
                effs.push("any".into());
            }
            if !effs.is_empty() {
                s.push_str(&format!(" with {}", effs.join(" + ")));
            }
            s
        }
        Ty::Param(n) => n.clone(),
        Ty::Var(_) => "_".into(),
    }
}

fn builtin_module_for(t: &Ty) -> Option<&'static str> {
    match t {
        Ty::List(_) => Some("list"),
        Ty::Str => Some("str"),
        Ty::Map(..) => Some("map"),
        Ty::Int => Some("int"),
        Ty::Float => Some("float"),
        _ => None,
    }
}

fn conversion_note(want: &Ty, got: &Ty) -> Option<String> {
    match (want, got) {
        (Ty::Float, Ty::Int) => Some("AGL never converts numbers implicitly; use `int.to_float(x)` (or write a float literal like `2.0`)".into()),
        (Ty::Int, Ty::Float) => Some("AGL never converts numbers implicitly; use `float.to_int(x)`".into()),
        (Ty::Str, Ty::Int) => Some("convert with `int.to_str(n)` or interpolate: `\"{n}\"`".into()),
        (Ty::Str, Ty::Float) => Some("convert with `float.to_str(x)` or interpolate: `\"{x}\"`".into()),
        (Ty::Option(_), t) if !matches!(t, Ty::Option(_)) => Some("wrap the value: `Some(value)`".into()),
        (t, Ty::Option(_)) if !matches!(t, Ty::Option(_)) => Some("this value is optional; handle `None` with `match` or propagate it with `?`".into()),
        (Ty::Result(..), t) if !matches!(t, Ty::Result(..)) => Some("wrap the value: `Ok(value)`".into()),
        _ => None,
    }
}
