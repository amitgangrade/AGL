//! Reference interpreter (tree-walking). It defines the semantics that the
//! native and C backends must match. Values are immutable and reference
//! counted; there is no shared mutable state, so evaluation is deterministic
//! apart from declared effects.

use crate::ast::*;
use crate::checker::{Checked, EnumRef, ItemRef, Res};
use crate::diag::{Diag, Span};
use crate::loader::Program;
use crate::std_lib::BUILTINS;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;

const MAX_DEPTH: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Int(i64),
    Str(Rc<str>),
}

pub struct RecordRt {
    pub name: Rc<str>,
    pub fields: Vec<Rc<str>>,
}

pub struct VariantRt {
    pub en: EnumRef,
    pub tag: usize,
    pub enum_name: Rc<str>,
    pub name: Rc<str>,
    pub fields: Vec<Rc<str>>,
}

#[derive(Clone)]
pub enum FuncRef {
    User(ItemRef),
    Builtin(usize),
    Ctor(EnumRef, usize),
}

pub struct Closure {
    pub lambda: Rc<Lambda>,
    pub captured: Vec<(Rc<str>, Value)>,
}

#[derive(Clone)]
pub enum Value {
    Unit,
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Rc<str>),
    List(Rc<Vec<Value>>),
    Map(Rc<BTreeMap<Key, Value>>),
    Record(Rc<RecordRt>, Rc<Vec<Value>>),
    Variant(Rc<VariantRt>, Rc<Vec<Value>>),
    Closure(Rc<Closure>),
    Func(FuncRef),
}

pub struct Panic {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub notes: Vec<String>,
    pub trace: Vec<(String, Span)>,
}

impl Panic {
    pub fn to_diag(&self, prog: &Program) -> Diag {
        let mut d = Diag::error(self.code, self.span, self.message.clone());
        for n in &self.notes {
            d = d.note(n.clone());
        }
        for (name, sp) in self.trace.iter().rev() {
            if (sp.file as usize) < prog.sm.files.len() {
                let f = prog.sm.file(sp.file);
                let (l, c) = f.line_col(sp.start);
                d = d.note(format!("in `{}`, called at {}:{}:{}", name, f.path, l, c));
            } else {
                d = d.note(format!("in `{}`", name));
            }
        }
        d
    }
}

enum Flow {
    Return(Value),
    Break,
    Continue,
    Panic(Box<Panic>),
}

type R = Result<Value, Flow>;

pub struct Interp<'p> {
    prog: &'p Program,
    ck: &'p Checked,
    env: Vec<Vec<(Rc<str>, Value)>>,
    stack: Vec<(String, Span)>,
    records: HashMap<ItemRef, Rc<RecordRt>>,
    variants: HashMap<(EnumRef, usize), Rc<VariantRt>>,
    pub args: Vec<String>,
    rng: u64,
}

impl<'p> Interp<'p> {
    pub fn new(prog: &'p Program, ck: &'p Checked, args: Vec<String>) -> Self {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
        Interp { prog, ck, env: vec![], stack: vec![], records: HashMap::new(), variants: HashMap::new(), args, rng: seed }
    }

    pub fn run_fn(&mut self, r: ItemRef) -> Result<Value, Panic> {
        let span = self.prog.modules[r.module].items[r.index].span();
        match self.call_user(r, vec![], span) {
            Ok(v) => Ok(v),
            Err(Flow::Panic(p)) => Err(*p),
            Err(_) => Ok(Value::Unit),
        }
    }

    pub fn run_test(&mut self, t: &TestDecl) -> Result<(), Panic> {
        self.env = vec![vec![]];
        self.stack = vec![(format!("test \"{}\"", t.name), t.span)];
        let r = self.exec_block(&t.body);
        self.stack.clear();
        match r {
            Ok(_) | Err(Flow::Return(_)) => Ok(()),
            Err(Flow::Panic(p)) => Err(*p),
            Err(_) => Ok(()),
        }
    }

    fn panic(&self, code: &'static str, msg: impl Into<String>, span: Span) -> Flow {
        Flow::Panic(Box::new(Panic { code, message: msg.into(), span, notes: vec![], trace: self.stack.clone() }))
    }

    fn panic_notes(&self, code: &'static str, msg: impl Into<String>, span: Span, notes: Vec<String>) -> Flow {
        Flow::Panic(Box::new(Panic { code, message: msg.into(), span, notes, trace: self.stack.clone() }))
    }

    // ------------------------------------------------------------------
    // Values
    // ------------------------------------------------------------------

    fn variant_rt(&mut self, en: EnumRef, tag: usize) -> Rc<VariantRt> {
        if let Some(v) = self.variants.get(&(en, tag)) {
            return v.clone();
        }
        let rt = Rc::new(VariantRt {
            en,
            tag,
            enum_name: Rc::from(self.ck.enum_name(en).as_str()),
            name: Rc::from(self.ck.variant_name(en, tag).as_str()),
            fields: self.ck.variant_fields(en, tag).iter().map(|s| Rc::from(s.as_str())).collect(),
        });
        self.variants.insert((en, tag), rt.clone());
        rt
    }

    fn mk_variant(&mut self, en: EnumRef, tag: usize, fields: Vec<Value>) -> Value {
        Value::Variant(self.variant_rt(en, tag), Rc::new(fields))
    }
    fn some(&mut self, v: Value) -> Value {
        self.mk_variant(EnumRef::Option, 1, vec![v])
    }
    fn none(&mut self) -> Value {
        self.mk_variant(EnumRef::Option, 0, vec![])
    }
    fn ok(&mut self, v: Value) -> Value {
        self.mk_variant(EnumRef::Result, 0, vec![v])
    }
    fn err(&mut self, v: Value) -> Value {
        self.mk_variant(EnumRef::Result, 1, vec![v])
    }
    fn opt(&mut self, v: Option<Value>) -> Value {
        match v {
            Some(v) => self.some(v),
            None => self.none(),
        }
    }

    fn record_rt(&mut self, r: ItemRef) -> Rc<RecordRt> {
        if let Some(x) = self.records.get(&r) {
            return x.clone();
        }
        let info = &self.ck.records[&r];
        let rt = Rc::new(RecordRt { name: Rc::from(info.name.as_str()), fields: info.fields.iter().map(|f| Rc::from(f.0.as_str())).collect() });
        self.records.insert(r, rt.clone());
        rt
    }

    fn lookup(&self, name: &str) -> Value {
        for scope in self.env.iter().rev() {
            for (n, v) in scope.iter().rev() {
                if &**n == name {
                    return v.clone();
                }
            }
        }
        panic!("internal error: unbound variable `{}`", name)
    }

    fn assign(&mut self, name: &str, val: Value) {
        for scope in self.env.iter_mut().rev() {
            for (n, v) in scope.iter_mut().rev() {
                if &**n == name {
                    *v = val;
                    return;
                }
            }
        }
        panic!("internal error: assignment to unbound `{}`", name)
    }

    fn bind(&mut self, name: &str, v: Value) {
        if name != "_" {
            self.env.last_mut().unwrap().push((Rc::from(name), v));
        }
    }

    fn get_field(v: &Value, name: &str) -> Value {
        match v {
            Value::Record(rt, vals) => {
                let i = rt.fields.iter().position(|f| &**f == name).expect("field");
                vals[i].clone()
            }
            _ => panic!("internal error: field access on non-record"),
        }
    }

    // ------------------------------------------------------------------
    // Calls
    // ------------------------------------------------------------------

    fn call_value(&mut self, f: Value, args: Vec<Value>, span: Span) -> R {
        match f {
            Value::Func(FuncRef::User(r)) => self.call_user(r, args, span),
            Value::Func(FuncRef::Builtin(i)) => self.call_builtin(i, args, span),
            Value::Func(FuncRef::Ctor(en, tag)) => Ok(self.mk_variant(en, tag, args)),
            Value::Closure(c) => {
                if self.stack.len() > MAX_DEPTH {
                    return Err(self.panic("R0105", format!("stack overflow: recursion deeper than {} calls", MAX_DEPTH), span));
                }
                let mut scope = c.captured.clone();
                for (p, a) in c.lambda.params.iter().zip(args.into_iter()) {
                    scope.push((Rc::from(p.name.0.as_str()), a));
                }
                let saved = std::mem::replace(&mut self.env, vec![scope]);
                self.stack.push(("<lambda>".into(), span));
                let r = self.exec_block(&c.lambda.body);
                self.stack.pop();
                self.env = saved;
                match r {
                    Ok(v) | Err(Flow::Return(v)) => Ok(v),
                    Err(e) => Err(e),
                }
            }
            _ => Err(self.panic("R0199", "internal error: call of a non-function", span)),
        }
    }

    fn call_user(&mut self, r: ItemRef, args: Vec<Value>, span: Span) -> R {
        let prog = self.prog;
        let m = &prog.modules[r.module];
        let f = match &m.items[r.index] {
            Item::Fn(f) => f,
            _ => return Err(self.panic("R0199", "internal error: not a function", span)),
        };
        if self.stack.len() > MAX_DEPTH {
            return Err(self.panic("R0105", format!("stack overflow: recursion deeper than {} calls", MAX_DEPTH), span));
        }
        let name = format!("{}.{}", m.dotted(), f.name.0);
        let mut scope = Vec::with_capacity(args.len());
        for (p, a) in f.params.iter().zip(args.into_iter()) {
            scope.push((Rc::from(p.name.0.as_str()), a));
        }
        let saved = std::mem::replace(&mut self.env, vec![scope]);
        self.stack.push((name.clone(), span));
        let res = self.call_user_inner(f, &name, span);
        self.stack.pop();
        self.env = saved;
        res
    }

    fn call_user_inner(&mut self, f: &FnDecl, name: &str, span: Span) -> R {
        for req in &f.requires {
            if !self.eval_bool(req)? {
                let src = self.prog.sm.snippet(req.span).to_string();
                let notes = vec![format!("the caller passed arguments that violate the precondition `requires {}` of `{}`", src, name), self.describe_args(f)];
                return Err(self.panic_notes("R0201", format!("precondition of `{}` violated: `{}`", name, src), span, notes));
            }
        }
        let result = match self.exec_block(&f.body) {
            Ok(v) | Err(Flow::Return(v)) => v,
            Err(e) => return Err(e),
        };
        if !f.ensures.is_empty() {
            self.env.push(vec![(Rc::from("result"), result.clone())]);
            for ens in &f.ensures {
                let ok = self.eval_bool(ens);
                let ok = match ok {
                    Ok(b) => b,
                    Err(e) => {
                        self.env.pop();
                        return Err(e);
                    }
                };
                if !ok {
                    let src = self.prog.sm.snippet(ens.span).to_string();
                    let notes = vec![format!("`{}` returned {}, which violates its own postcondition: this is a bug in `{}`", name, display(&result, true), name), self.describe_args(f)];
                    self.env.pop();
                    return Err(self.panic_notes("R0202", format!("postcondition of `{}` violated: `{}`", name, src), ens.span, notes));
                }
            }
            self.env.pop();
        }
        Ok(result)
    }

    fn describe_args(&self, f: &FnDecl) -> String {
        let parts: Vec<String> = f.params.iter().map(|p| format!("{} = {}", p.name.0, display(&self.lookup(&p.name.0), true))).collect();
        format!("arguments: {}", if parts.is_empty() { "(none)".to_string() } else { parts.join(", ") })
    }

    // ------------------------------------------------------------------
    // Statements and blocks
    // ------------------------------------------------------------------

    fn exec_block(&mut self, b: &Block) -> R {
        self.env.push(vec![]);
        let r = self.exec_block_inner(b);
        self.env.pop();
        r
    }

    fn exec_block_inner(&mut self, b: &Block) -> R {
        for s in &b.stmts {
            self.exec_stmt(s)?;
        }
        match &b.tail {
            Some(e) => self.eval(e),
            None => Ok(Value::Unit),
        }
    }

    fn eval_bool(&mut self, e: &Expr) -> Result<bool, Flow> {
        match self.eval(e)? {
            Value::Bool(b) => Ok(b),
            _ => Err(self.panic("R0199", "internal error: expected Bool", e.span)),
        }
    }

    fn exec_stmt(&mut self, s: &Stmt) -> Result<(), Flow> {
        match s {
            Stmt::Let { name, value, .. } => {
                let v = self.eval(value)?;
                self.bind(&name.0, v);
            }
            Stmt::Assign { name, value, .. } => {
                let v = self.eval(value)?;
                self.assign(&name.0, v);
            }
            Stmt::While { cond, body, .. } => loop {
                if !self.eval_bool(cond)? {
                    break;
                }
                match self.exec_block(body) {
                    Ok(_) | Err(Flow::Continue) => {}
                    Err(Flow::Break) => break,
                    Err(e) => return Err(e),
                }
            },
            Stmt::For { var, iter, body, .. } => {
                let items: Box<dyn Iterator<Item = Value>> = match iter {
                    ForIter::Range(a, b) => {
                        let a = as_int(&self.eval(a)?);
                        let b = as_int(&self.eval(b)?);
                        Box::new((a..b).map(Value::Int))
                    }
                    ForIter::Each(x) => match self.eval(x)? {
                        Value::List(l) => Box::new((0..l.len()).map(move |i| l[i].clone())),
                        _ => return Err(self.panic("R0199", "internal error: for over non-list", x.span)),
                    },
                };
                for item in items {
                    self.env.push(vec![(Rc::from(var.0.as_str()), item)]);
                    let r = self.exec_block(body);
                    self.env.pop();
                    match r {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
            Stmt::Expr(e) => {
                self.eval(e)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    fn eval(&mut self, e: &Expr) -> R {
        match &e.kind {
            ExprKind::Int(v) => Ok(Value::Int(*v)),
            ExprKind::Float(v) => Ok(Value::Float(*v)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Unit => Ok(Value::Unit),
            ExprKind::Str(parts) => {
                let mut s = String::new();
                for p in parts {
                    match p {
                        StrPart::Lit(l) => s.push_str(l),
                        StrPart::Expr(x) => {
                            let v = self.eval(x)?;
                            s.push_str(&display(&v, false));
                        }
                    }
                }
                Ok(Value::Str(Rc::from(s.as_str())))
            }
            ExprKind::Path(_) => match self.ck.res.get(&e.id) {
                Some(Res::Local(n)) => Ok(self.lookup(n)),
                Some(Res::LocalField(n, fs)) => {
                    let mut v = self.lookup(n);
                    for f in fs {
                        v = Self::get_field(&v, f);
                    }
                    Ok(v)
                }
                Some(Res::Fn(r)) => Ok(Value::Func(FuncRef::User(*r))),
                Some(Res::Builtin(i)) => Ok(Value::Func(FuncRef::Builtin(*i))),
                Some(Res::Variant(en, tag)) => {
                    let (en, tag) = (*en, *tag);
                    if self.ck.variant_fields(en, tag).is_empty() {
                        Ok(self.mk_variant(en, tag, vec![]))
                    } else {
                        Ok(Value::Func(FuncRef::Ctor(en, tag)))
                    }
                }
                _ => Err(self.panic("R0199", "internal error: unresolved name", e.span)),
            },
            ExprKind::Field(b, name) => {
                let v = self.eval(b)?;
                Ok(Self::get_field(&v, &name.0))
            }
            ExprKind::Call { callee, args } => {
                let mut argv = Vec::with_capacity(args.len() + 1);
                let f = if let Some(Res::Method(i, local, fields)) = self.ck.res.get(&callee.id) {
                    // `--relax=methods`: the receiver is the first argument.
                    let mut v = self.lookup(local);
                    for f in fields {
                        v = Self::get_field(&v, f);
                    }
                    argv.push(v);
                    Value::Func(FuncRef::Builtin(*i))
                } else if let (Some(Res::MethodOn(i)), ExprKind::Field(recv, _)) = (self.ck.res.get(&callee.id), &callee.kind) {
                    let i = *i;
                    argv.push(self.eval(recv)?);
                    Value::Func(FuncRef::Builtin(i))
                } else {
                    self.eval(callee)?
                };
                for a in args {
                    argv.push(self.eval(&a.value)?);
                }
                self.call_value(f, argv, e.span)
            }
            ExprKind::Index(b, i) => {
                let l = self.eval(b)?;
                let idx = as_int(&self.eval(i)?);
                match l {
                    Value::List(xs) => {
                        if idx < 0 || idx as usize >= xs.len() {
                            return Err(self.panic_notes(
                                "R0103",
                                format!("index {} is out of bounds for a list of length {}", idx, xs.len()),
                                e.span,
                                vec!["use `list.get(xs, index: i)` to get an Option instead of panicking".into()],
                            ));
                        }
                        Ok(xs[idx as usize].clone())
                    }
                    _ => Err(self.panic("R0199", "internal error: index on non-list", e.span)),
                }
            }
            ExprKind::Unary(op, x) => {
                let v = self.eval(x)?;
                match (op, v) {
                    (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    (UnOp::Neg, Value::Int(i)) => i.checked_neg().map(Value::Int).ok_or_else(|| self.panic("R0101", "integer overflow in negation", e.span)),
                    (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
                    _ => Err(self.panic("R0199", "internal error: bad unary operand", e.span)),
                }
            }
            ExprKind::Binary(op, l, r) => self.eval_binary(*op, l, r, e.span),
            ExprKind::If { cond, then, els } => {
                if self.eval_bool(cond)? {
                    self.exec_block(then)
                } else if let Some(x) = els {
                    self.eval(x)
                } else {
                    Ok(Value::Unit)
                }
            }
            ExprKind::Match { scrut, arms } => {
                let v = self.eval(scrut)?;
                for arm in arms {
                    let mut binds = vec![];
                    if !self.match_pat(&arm.pat, &v, &mut binds) {
                        continue;
                    }
                    self.env.push(binds);
                    if let Some(g) = &arm.guard {
                        match self.eval_bool(g) {
                            Ok(true) => {}
                            Ok(false) => {
                                self.env.pop();
                                continue;
                            }
                            Err(err) => {
                                self.env.pop();
                                return Err(err);
                            }
                        }
                    }
                    let r = self.eval(&arm.body);
                    self.env.pop();
                    return r;
                }
                Err(self.panic("R0104", format!("no match arm matched the value {}", display(&v, true)), e.span))
            }
            ExprKind::Block(b) => self.exec_block(b),
            ExprKind::Lambda(l) => {
                let captured: Vec<(Rc<str>, Value)> = self.env.iter().flat_map(|s| s.iter().cloned()).collect();
                Ok(Value::Closure(Rc::new(Closure { lambda: l.clone(), captured })))
            }
            ExprKind::RecordLit { fields, .. } => {
                let r = match self.ck.res.get(&e.id) {
                    Some(Res::Record(r)) => *r,
                    _ => return Err(self.panic("R0199", "internal error: unresolved record", e.span)),
                };
                let rt = self.record_rt(r);
                let mut vals: Vec<Option<Value>> = vec![None; rt.fields.len()];
                for f in fields {
                    let v = self.eval(&f.value)?;
                    let i = rt.fields.iter().position(|n| **n == *f.name.0).expect("field");
                    vals[i] = Some(v);
                }
                Ok(Value::Record(rt, Rc::new(vals.into_iter().map(|v| v.unwrap_or(Value::Unit)).collect())))
            }
            ExprKind::With { base, fields } => {
                let b = self.eval(base)?;
                match b {
                    Value::Record(rt, vals) => {
                        let mut vals = (*vals).clone();
                        for f in fields {
                            let v = self.eval(&f.value)?;
                            let i = rt.fields.iter().position(|n| **n == *f.name.0).expect("field");
                            vals[i] = v;
                        }
                        Ok(Value::Record(rt, Rc::new(vals)))
                    }
                    _ => Err(self.panic("R0199", "internal error: with on non-record", e.span)),
                }
            }
            ExprKind::List(items) => {
                let mut v = Vec::with_capacity(items.len());
                for it in items {
                    v.push(self.eval(it)?);
                }
                Ok(Value::List(Rc::new(v)))
            }
            ExprKind::Try(x) => {
                let v = self.eval(x)?;
                match &v {
                    Value::Variant(rt, fields) => match (rt.en, rt.tag) {
                        (EnumRef::Option, 1) | (EnumRef::Result, 0) => Ok(fields[0].clone()),
                        _ => Err(Flow::Return(v.clone())),
                    },
                    _ => Err(self.panic("R0199", "internal error: `?` on non-variant", e.span)),
                }
            }
            ExprKind::Return(v) => {
                let val = match v {
                    Some(x) => self.eval(x)?,
                    None => Value::Unit,
                };
                Err(Flow::Return(val))
            }
            ExprKind::Assert(cond) => {
                let span = &e.span;
                if let ExprKind::Binary(op, l, r) = &cond.kind {
                    if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
                        let lv = self.eval(l)?;
                        let rv = self.eval(r)?;
                        let ok = match op {
                            BinOp::Eq => values_eq(&lv, &rv),
                            BinOp::Ne => !values_eq(&lv, &rv),
                            _ => {
                                let o = compare(&lv, &rv);
                                match op {
                                    BinOp::Lt => o == Ordering::Less,
                                    BinOp::Le => o != Ordering::Greater,
                                    BinOp::Gt => o == Ordering::Greater,
                                    _ => o != Ordering::Less,
                                }
                            }
                        };
                        if !ok {
                            let src = self.prog.sm.snippet(cond.span).to_string();
                            let notes = vec![format!("left:  {}", display(&lv, true)), format!("right: {}", display(&rv, true))];
                            return Err(self.panic_notes("R0204", format!("assertion failed: `{}`", src), *span, notes));
                        }
                        return Ok(Value::Unit);
                    }
                }
                if !self.eval_bool(cond)? {
                    let src = self.prog.sm.snippet(cond.span).to_string();
                    return Err(self.panic("R0204", format!("assertion failed: `{}`", src), *span));
                }
                Ok(Value::Unit)
            }
            ExprKind::Break => Err(Flow::Break),
            ExprKind::Continue => Err(Flow::Continue),
        }
    }

    fn eval_binary(&mut self, op: BinOp, l: &Expr, r: &Expr, span: Span) -> R {
        if op == BinOp::And {
            return Ok(Value::Bool(self.eval_bool(l)? && self.eval_bool(r)?));
        }
        if op == BinOp::Or {
            return Ok(Value::Bool(self.eval_bool(l)? || self.eval_bool(r)?));
        }
        let a = self.eval(l)?;
        let b = self.eval(r)?;
        let overflow = |s: &Self| s.panic("R0101", format!("integer overflow in `{}`", op.text()), span);
        Ok(match (op, &a, &b) {
            (BinOp::Eq, _, _) => Value::Bool(values_eq(&a, &b)),
            (BinOp::Ne, _, _) => Value::Bool(!values_eq(&a, &b)),
            (BinOp::Lt, _, _) => Value::Bool(compare(&a, &b) == Ordering::Less),
            (BinOp::Le, _, _) => Value::Bool(compare(&a, &b) != Ordering::Greater),
            (BinOp::Gt, _, _) => Value::Bool(compare(&a, &b) == Ordering::Greater),
            (BinOp::Ge, _, _) => Value::Bool(compare(&a, &b) != Ordering::Less),
            (BinOp::Add, Value::Int(x), Value::Int(y)) => Value::Int(x.checked_add(*y).ok_or_else(|| overflow(self))?),
            (BinOp::Sub, Value::Int(x), Value::Int(y)) => Value::Int(x.checked_sub(*y).ok_or_else(|| overflow(self))?),
            (BinOp::Mul, Value::Int(x), Value::Int(y)) => Value::Int(x.checked_mul(*y).ok_or_else(|| overflow(self))?),
            (BinOp::Div | BinOp::Rem, Value::Int(_), Value::Int(0)) => return Err(self.panic("R0102", "division by zero", span)),
            (BinOp::Div, Value::Int(x), Value::Int(y)) => Value::Int(x.checked_div(*y).ok_or_else(|| overflow(self))?),
            (BinOp::Rem, Value::Int(x), Value::Int(y)) => Value::Int(x.checked_rem(*y).ok_or_else(|| overflow(self))?),
            (BinOp::Add, Value::Float(x), Value::Float(y)) => Value::Float(x + y),
            (BinOp::Sub, Value::Float(x), Value::Float(y)) => Value::Float(x - y),
            (BinOp::Mul, Value::Float(x), Value::Float(y)) => Value::Float(x * y),
            (BinOp::Div, Value::Float(x), Value::Float(y)) => Value::Float(x / y),
            (BinOp::Rem, Value::Float(x), Value::Float(y)) => Value::Float(x % y),
            (BinOp::Add, Value::Str(x), Value::Str(y)) => {
                let mut s = String::with_capacity(x.len() + y.len());
                s.push_str(x);
                s.push_str(y);
                Value::Str(Rc::from(s.as_str()))
            }
            _ => return Err(self.panic("R0199", "internal error: bad operands", span)),
        })
    }

    fn match_pat(&self, p: &Pattern, v: &Value, binds: &mut Vec<(Rc<str>, Value)>) -> bool {
        match p {
            Pattern::Wild(_) => true,
            Pattern::Bind(n) => {
                if n.0 != "_" {
                    binds.push((Rc::from(n.0.as_str()), v.clone()));
                }
                true
            }
            Pattern::Int(i, _) => matches!(v, Value::Int(x) if x == i),
            Pattern::Str(s, _) => matches!(v, Value::Str(x) if **x == **s),
            Pattern::Bool(b, _) => matches!(v, Value::Bool(x) if x == b),
            Pattern::Variant { args, id, .. } => {
                let (en, tag) = match self.ck.res.get(id) {
                    Some(Res::Variant(en, tag)) => (*en, *tag),
                    _ => return false,
                };
                match v {
                    Value::Variant(rt, fields) if rt.en == en && rt.tag == tag => args.iter().zip(fields.iter()).all(|(a, f)| self.match_pat(a, f, binds)),
                    _ => false,
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Built-ins
    // ------------------------------------------------------------------

    fn key(&self, v: &Value, span: Span) -> Result<Key, Flow> {
        match v {
            Value::Int(i) => Ok(Key::Int(*i)),
            Value::Str(s) => Ok(Key::Str(s.clone())),
            _ => Err(self.panic("R0106", "map keys must be Int or Str", span)),
        }
    }

    fn call_builtin(&mut self, i: usize, args: Vec<Value>, span: Span) -> R {
        let b = &BUILTINS[i];
        let a = &args;
        macro_rules! s {
            ($s:expr) => {
                Value::Str(Rc::from(AsRef::<str>::as_ref(&$s)))
            };
        }
        Ok(match (b.module, b.name) {
            ("io", "print") => {
                if !crate::sink::out_line(as_str(&a[0])) {
                    let out = std::io::stdout();
                    let mut lock = out.lock();
                    let _ = writeln!(lock, "{}", as_str(&a[0]));
                }
                Value::Unit
            }
            ("io", "eprint") => {
                if !crate::sink::err_line(as_str(&a[0])) {
                    eprintln!("{}", as_str(&a[0]));
                }
                Value::Unit
            }
            ("io", "read_line") => {
                let mut line = String::new();
                let got = if crate::sink::capturing() { Ok(0) } else { std::io::stdin().read_line(&mut line) };
                match got {
                    Ok(0) | Err(_) => self.none(),
                    Ok(_) => {
                        let t = line.trim_end_matches(['\n', '\r']).to_string();
                        self.some(s!(t))
                    }
                }
            }
            ("list", "len") => Value::Int(as_list(&a[0]).len() as i64),
            ("list", "is_empty") => Value::Bool(as_list(&a[0]).is_empty()),
            ("list", "push") => {
                let mut v = (**as_list(&a[0])).clone();
                v.push(a[1].clone());
                Value::List(Rc::new(v))
            }
            ("list", "get") => {
                let xs = as_list(&a[0]);
                let i = as_int(&a[1]);
                let r = if i >= 0 && (i as usize) < xs.len() { Some(xs[i as usize].clone()) } else { None };
                self.opt(r)
            }
            ("list", "set") => {
                let xs = as_list(&a[0]);
                let i = as_int(&a[1]);
                if i < 0 || i as usize >= xs.len() {
                    return Err(self.panic("R0103", format!("list.set: index {} is out of bounds for a list of length {}", i, xs.len()), span));
                }
                let mut v = (**xs).clone();
                v[i as usize] = a[2].clone();
                Value::List(Rc::new(v))
            }
            ("list", "first") => {
                let r = as_list(&a[0]).first().cloned();
                self.opt(r)
            }
            ("list", "last") => {
                let r = as_list(&a[0]).last().cloned();
                self.opt(r)
            }
            ("list", "concat") => {
                let mut v = (**as_list(&a[0])).clone();
                v.extend(as_list(&a[1]).iter().cloned());
                Value::List(Rc::new(v))
            }
            ("list", "reverse") => {
                let mut v = (**as_list(&a[0])).clone();
                v.reverse();
                Value::List(Rc::new(v))
            }
            ("list", "slice") => {
                let xs = as_list(&a[0]);
                let n = xs.len() as i64;
                let from = as_int(&a[1]).clamp(0, n) as usize;
                let to = as_int(&a[2]).clamp(0, n) as usize;
                Value::List(Rc::new(if from < to { xs[from..to].to_vec() } else { vec![] }))
            }
            ("list", "contains") => Value::Bool(as_list(&a[0]).iter().any(|x| values_eq(x, &a[1]))),
            ("list", "map") => {
                let xs = as_list(&a[0]).clone();
                let mut out = Vec::with_capacity(xs.len());
                for x in xs.iter() {
                    out.push(self.call_value(a[1].clone(), vec![x.clone()], span)?);
                }
                Value::List(Rc::new(out))
            }
            ("list", "filter") => {
                let xs = as_list(&a[0]).clone();
                let mut out = vec![];
                for x in xs.iter() {
                    if as_bool(&self.call_value(a[1].clone(), vec![x.clone()], span)?) {
                        out.push(x.clone());
                    }
                }
                Value::List(Rc::new(out))
            }
            ("list", "fold") => {
                let xs = as_list(&a[0]).clone();
                let mut acc = a[1].clone();
                for x in xs.iter() {
                    acc = self.call_value(a[2].clone(), vec![acc, x.clone()], span)?;
                }
                acc
            }
            ("list", "any") | ("list", "all") | ("list", "find") => {
                let xs = as_list(&a[0]).clone();
                let mut found = None;
                for x in xs.iter() {
                    let hit = as_bool(&self.call_value(a[1].clone(), vec![x.clone()], span)?);
                    if b.name == "all" && !hit {
                        return Ok(Value::Bool(false));
                    }
                    if b.name != "all" && hit {
                        found = Some(x.clone());
                        break;
                    }
                }
                match b.name {
                    "all" => Value::Bool(true),
                    "any" => Value::Bool(found.is_some()),
                    _ => self.opt(found),
                }
            }
            ("list", "sort") => {
                let mut v = (**as_list(&a[0])).clone();
                v.sort_by(compare);
                Value::List(Rc::new(v))
            }
            ("list", "sort_by") => {
                let xs = as_list(&a[0]).clone();
                let mut keyed = Vec::with_capacity(xs.len());
                for x in xs.iter() {
                    let k = as_int(&self.call_value(a[1].clone(), vec![x.clone()], span)?);
                    keyed.push((k, x.clone()));
                }
                keyed.sort_by_key(|p| p.0);
                Value::List(Rc::new(keyed.into_iter().map(|p| p.1).collect()))
            }
            ("list", "range") => {
                let (f, t) = (as_int(&a[0]), as_int(&a[1]));
                if t - f > 100_000_000 {
                    return Err(self.panic("R0107", "list.range: range too large", span));
                }
                Value::List(Rc::new((f..t).map(Value::Int).collect()))
            }
            ("list", "sum") => {
                let mut t: i64 = 0;
                for x in as_list(&a[0]).iter() {
                    t = t.checked_add(as_int(x)).ok_or_else(|| self.panic("R0101", "integer overflow in list.sum", span))?;
                }
                Value::Int(t)
            }
            ("str", "len") => Value::Int(as_str(&a[0]).chars().count() as i64),
            ("str", "is_empty") => Value::Bool(as_str(&a[0]).is_empty()),
            ("str", "split") => {
                let sep = as_str(&a[1]);
                let parts: Vec<Value> = if sep.is_empty() {
                    as_str(&a[0]).chars().map(|c| s!(c.to_string())).collect()
                } else {
                    as_str(&a[0]).split(sep).map(|p| s!(p)).collect()
                };
                Value::List(Rc::new(parts))
            }
            ("str", "join") => {
                let parts: Vec<String> = as_list(&a[0]).iter().map(|v| as_str(v).to_string()).collect();
                s!(parts.join(as_str(&a[1])))
            }
            ("str", "contains") => Value::Bool(as_str(&a[0]).contains(as_str(&a[1]))),
            ("str", "starts_with") => Value::Bool(as_str(&a[0]).starts_with(as_str(&a[1]))),
            ("str", "ends_with") => Value::Bool(as_str(&a[0]).ends_with(as_str(&a[1]))),
            ("str", "index_of") => {
                let h = as_str(&a[0]);
                let r = h.find(as_str(&a[1])).map(|bi| Value::Int(h[..bi].chars().count() as i64));
                self.opt(r)
            }
            ("str", "slice") => {
                let chars: Vec<char> = as_str(&a[0]).chars().collect();
                let n = chars.len() as i64;
                let from = as_int(&a[1]).clamp(0, n) as usize;
                let to = as_int(&a[2]).clamp(0, n) as usize;
                let out: String = if from < to { chars[from..to].iter().collect() } else { String::new() };
                s!(out)
            }
            ("str", "trim") => s!(as_str(&a[0]).trim()),
            ("str", "to_upper") => s!(as_str(&a[0]).to_uppercase()),
            ("str", "to_lower") => s!(as_str(&a[0]).to_lowercase()),
            ("str", "chars") => Value::List(Rc::new(as_str(&a[0]).chars().map(|c| s!(c.to_string())).collect())),
            ("str", "replace") => {
                let from = as_str(&a[1]);
                if from.is_empty() {
                    a[0].clone()
                } else {
                    s!(as_str(&a[0]).replace(from, as_str(&a[2])))
                }
            }
            ("str", "repeat") => {
                let n = as_int(&a[1]);
                if n < 0 {
                    return Err(self.panic("R0107", "str.repeat: negative count", span));
                }
                s!(as_str(&a[0]).repeat(n as usize))
            }
            ("str", "char_code") => match as_str(&a[0]).chars().next() {
                Some(c) => Value::Int(c as i64),
                None => return Err(self.panic("R0107", "str.char_code: empty string", span)),
            },
            ("str", "from_char_code") => match u32::try_from(as_int(&a[0])).ok().and_then(char::from_u32) {
                Some(c) => s!(c.to_string()),
                None => return Err(self.panic("R0107", format!("str.from_char_code: invalid code point {}", as_int(&a[0])), span)),
            },
            ("str", "is_digit") => {
                let t = as_str(&a[0]);
                Value::Bool(!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
            }
            ("str", "is_alpha") => {
                let t = as_str(&a[0]);
                Value::Bool(!t.is_empty() && t.chars().all(|c| c.is_alphabetic()))
            }
            ("str", "is_upper") => {
                let t = as_str(&a[0]);
                Value::Bool(t.chars().any(|c| c.is_uppercase()) && !t.chars().any(|c| c.is_lowercase()))
            }
            ("str", "is_lower") => {
                let t = as_str(&a[0]);
                Value::Bool(t.chars().any(|c| c.is_lowercase()) && !t.chars().any(|c| c.is_uppercase()))
            }
            ("int", "div_floor") | ("int", "mod_floor") => {
                let (x, y) = (as_int(&a[0]), as_int(&a[1]));
                if y == 0 {
                    return Err(self.panic("R0102", "division by zero", span));
                }
                let (q, r) = match (x.checked_div(y), x.checked_rem(y)) {
                    (Some(q), Some(r)) => (q, r),
                    _ => return Err(self.panic("R0101", format!("integer overflow in int.{}", b.name), span)),
                };
                let adjust = r != 0 && ((r < 0) != (y < 0));
                if b.name == "div_floor" {
                    Value::Int(if adjust { q - 1 } else { q })
                } else {
                    Value::Int(if adjust { r + y } else { r })
                }
            }
            ("int", "to_str") => s!(as_int(&a[0]).to_string()),
            ("int", "parse") => {
                let r = as_str(&a[0]).trim().parse::<i64>().ok().map(Value::Int);
                self.opt(r)
            }
            ("int", "to_float") => Value::Float(as_int(&a[0]) as f64),
            ("int", "abs") => Value::Int(as_int(&a[0]).checked_abs().ok_or_else(|| self.panic("R0101", "integer overflow in int.abs", span))?),
            ("int", "min") => Value::Int(as_int(&a[0]).min(as_int(&a[1]))),
            ("int", "max") => Value::Int(as_int(&a[0]).max(as_int(&a[1]))),
            ("int", "pow") => {
                let e = as_int(&a[1]);
                if e < 0 || e > u32::MAX as i64 {
                    return Err(self.panic("R0107", "int.pow: exponent must be >= 0", span));
                }
                Value::Int(as_int(&a[0]).checked_pow(e as u32).ok_or_else(|| self.panic("R0101", "integer overflow in int.pow", span))?)
            }
            ("float", "to_str") => s!(fmt_float(as_float(&a[0]))),
            ("float", "parse") => {
                let r = as_str(&a[0]).trim().parse::<f64>().ok().map(Value::Float);
                self.opt(r)
            }
            ("float", "to_int") => {
                let f = as_float(&a[0]);
                if !f.is_finite() || f >= 9.223372036854775807e18 || f < -9.223372036854775808e18 {
                    return Err(self.panic("R0101", format!("float.to_int: {} does not fit in Int", f), span));
                }
                Value::Int(f.trunc() as i64)
            }
            ("float", "sqrt") => Value::Float(as_float(&a[0]).sqrt()),
            ("float", "abs") => Value::Float(as_float(&a[0]).abs()),
            ("float", "floor") => Value::Float(as_float(&a[0]).floor()),
            ("float", "ceil") => Value::Float(as_float(&a[0]).ceil()),
            ("float", "round") => Value::Float(as_float(&a[0]).round()),
            ("float", "pow") => Value::Float(as_float(&a[0]).powf(as_float(&a[1]))),
            ("float", "min") => Value::Float(as_float(&a[0]).min(as_float(&a[1]))),
            ("float", "max") => Value::Float(as_float(&a[0]).max(as_float(&a[1]))),
            ("map", "new") => Value::Map(Rc::new(BTreeMap::new())),
            ("map", "set") => {
                let k = self.key(&a[1], span)?;
                let mut m = (**as_map(&a[0])).clone();
                m.insert(k, a[2].clone());
                Value::Map(Rc::new(m))
            }
            ("map", "get") => {
                let k = self.key(&a[1], span)?;
                let r = as_map(&a[0]).get(&k).cloned();
                self.opt(r)
            }
            ("map", "has") => {
                let k = self.key(&a[1], span)?;
                Value::Bool(as_map(&a[0]).contains_key(&k))
            }
            ("map", "remove") => {
                let k = self.key(&a[1], span)?;
                let mut m = (**as_map(&a[0])).clone();
                m.remove(&k);
                Value::Map(Rc::new(m))
            }
            ("map", "keys") => Value::List(Rc::new(
                as_map(&a[0])
                    .keys()
                    .map(|k| match k {
                        Key::Int(i) => Value::Int(*i),
                        Key::Str(s) => Value::Str(s.clone()),
                    })
                    .collect(),
            )),
            ("map", "values") => Value::List(Rc::new(as_map(&a[0]).values().cloned().collect())),
            ("map", "len") => Value::Int(as_map(&a[0]).len() as i64),
            ("fs", "read") => match std::fs::read_to_string(as_str(&a[0])) {
                Ok(t) => {
                    let v = s!(t);
                    self.ok(v)
                }
                Err(e) => {
                    let v = s!(e.to_string());
                    self.err(v)
                }
            },
            ("fs", "write") => match std::fs::write(as_str(&a[0]), as_str(&a[1])) {
                Ok(_) => self.ok(Value::Unit),
                Err(e) => {
                    let v = s!(e.to_string());
                    self.err(v)
                }
            },
            ("time", "now_ms") => Value::Int(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)),
            ("rand", "int") => {
                let (f, t) = (as_int(&a[0]), as_int(&a[1]));
                if t <= f {
                    return Err(self.panic("R0107", format!("rand.int: empty range [{}, {})", f, t), span));
                }
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 7;
                self.rng ^= self.rng << 17;
                let width = (t as i128 - f as i128) as u128;
                Value::Int((f as i128 + (self.rng as u128 % width) as i128) as i64)
            }
            ("env", "args") => Value::List(Rc::new(self.args.iter().map(|x| s!(x)).collect())),
            ("debug", "panic") => return Err(self.panic("R0100", format!("panic: {}", as_str(&a[0])), span)),
            (m, n) => return Err(self.panic("R0199", format!("internal error: builtin {}.{} not implemented", m, n), span)),
        })
    }
}

fn as_int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        _ => panic!("internal error: expected Int"),
    }
}
fn as_float(v: &Value) -> f64 {
    match v {
        Value::Float(f) => *f,
        _ => panic!("internal error: expected Float"),
    }
}
fn as_bool(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        _ => panic!("internal error: expected Bool"),
    }
}
fn as_str(v: &Value) -> &str {
    match v {
        Value::Str(s) => s,
        _ => panic!("internal error: expected Str"),
    }
}
fn as_list(v: &Value) -> &Rc<Vec<Value>> {
    match v {
        Value::List(l) => l,
        _ => panic!("internal error: expected List"),
    }
}
fn as_map(v: &Value) -> &Rc<BTreeMap<Key, Value>> {
    match v {
        Value::Map(m) => m,
        _ => panic!("internal error: expected Map"),
    }
}

pub fn values_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Unit, Value::Unit) => true,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::List(x), Value::List(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| values_eq(p, q)),
        (Value::Map(x), Value::Map(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|((k1, v1), (k2, v2))| k1 == k2 && values_eq(v1, v2)),
        (Value::Record(r1, v1), Value::Record(r2, v2)) => r1.name == r2.name && v1.iter().zip(v2.iter()).all(|(p, q)| values_eq(p, q)),
        (Value::Variant(r1, v1), Value::Variant(r2, v2)) => r1.en == r2.en && r1.tag == r2.tag && v1.iter().zip(v2.iter()).all(|(p, q)| values_eq(p, q)),
        _ => false,
    }
}

pub fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::Str(x), Value::Str(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => Ordering::Equal,
    }
}

pub fn fmt_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{:.1}", f)
    } else {
        format!("{}", f)
    }
}

pub fn display(v: &Value, quoted: bool) -> String {
    match v {
        Value::Unit => "()".into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => fmt_float(*f),
        Value::Bool(b) => b.to_string(),
        Value::Str(s) => {
            if quoted {
                crate::diag::json_str(s)
            } else {
                s.to_string()
            }
        }
        Value::List(xs) => format!("[{}]", xs.iter().map(|x| display(x, true)).collect::<Vec<_>>().join(", ")),
        Value::Map(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| {
                    let ks = match k {
                        Key::Int(i) => i.to_string(),
                        Key::Str(s) => crate::diag::json_str(s),
                    };
                    format!("{}: {}", ks, display(v, true))
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Record(rt, vals) => format!(
            "{} {{ {} }}",
            rt.name,
            rt.fields.iter().zip(vals.iter()).map(|(n, v)| format!("{}: {}", n, display(v, true))).collect::<Vec<_>>().join(", ")
        ),
        Value::Variant(rt, vals) => {
            let builtin = matches!(rt.en, EnumRef::Option | EnumRef::Result);
            let head = if builtin { rt.name.to_string() } else { format!("{}.{}", rt.enum_name, rt.name) };
            if vals.is_empty() {
                head
            } else if builtin {
                format!("{}({})", head, display(&vals[0], true))
            } else {
                format!("{}({})", head, rt.fields.iter().zip(vals.iter()).map(|(n, v)| format!("{}: {}", n, display(v, true))).collect::<Vec<_>>().join(", "))
            }
        }
        Value::Closure(_) => "<fn>".into(),
        Value::Func(_) => "<fn>".into(),
    }
}
