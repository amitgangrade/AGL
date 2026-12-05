//! Abstract syntax tree. Every expression and variant pattern carries a
//! `NodeId` so later phases can attach resolution results without mutation.

use crate::diag::Span;
use std::rc::Rc;

pub type NodeId = u32;
pub type Name = (String, Span);

#[derive(Debug, Clone)]
pub struct Module {
    pub name: Vec<Name>,
    pub file: u32,
    pub doc: Option<String>,
    pub uses: Vec<Use>,
    pub items: Vec<Item>,
}

impl Module {
    pub fn dotted(&self) -> String {
        self.name.iter().map(|n| n.0.as_str()).collect::<Vec<_>>().join(".")
    }
}

#[derive(Debug, Clone)]
pub struct Use {
    pub path: Vec<Name>,
    /// `use a.b.{x, y}` imports items; `use a.b` imports the module as `b`.
    pub items: Option<Vec<Name>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Item {
    Fn(FnDecl),
    Record(RecordDecl),
    Enum(EnumDecl),
    Test(TestDecl),
}

impl Item {
    pub fn name(&self) -> Option<&str> {
        match self {
            Item::Fn(f) => Some(&f.name.0),
            Item::Record(r) => Some(&r.name.0),
            Item::Enum(e) => Some(&e.name.0),
            Item::Test(_) => None,
        }
    }
    pub fn is_pub(&self) -> bool {
        match self {
            Item::Fn(f) => f.public,
            Item::Record(r) => r.public,
            Item::Enum(e) => e.public,
            Item::Test(_) => false,
        }
    }
    pub fn span(&self) -> Span {
        match self {
            Item::Fn(f) => f.span,
            Item::Record(r) => r.span,
            Item::Enum(e) => e.span,
            Item::Test(t) => t.span,
        }
    }
    pub fn doc(&self) -> Option<&str> {
        match self {
            Item::Fn(f) => f.doc.as_deref(),
            Item::Record(r) => r.doc.as_deref(),
            Item::Enum(e) => e.doc.as_deref(),
            Item::Test(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub name: Name,
    pub public: bool,
    pub doc: Option<String>,
    pub generics: Vec<Name>,
    pub params: Vec<Param>,
    pub ret: TypeExpr,
    pub effects: Vec<Name>,
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    pub body: Block,
    /// Whole item, from `pub`/`fn` to closing brace.
    pub span: Span,
    /// Signature and contracts: from `pub`/`fn` up to (not including) the body.
    pub header_span: Span,
    /// Where `with ...` effects end (or where they would be inserted).
    pub effects_insert: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: Name,
    pub ty: TypeExpr,
}

#[derive(Debug, Clone)]
pub struct FieldDecl {
    pub name: Name,
    pub ty: TypeExpr,
    pub doc: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordDecl {
    pub name: Name,
    pub public: bool,
    pub doc: Option<String>,
    pub generics: Vec<Name>,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct VariantDecl {
    pub name: Name,
    pub fields: Vec<FieldDecl>,
    pub doc: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: Name,
    pub public: bool,
    pub doc: Option<String>,
    pub generics: Vec<Name>,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TestDecl {
    pub name: String,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypeExpr {
    Named { path: Vec<Name>, args: Vec<TypeExpr>, span: Span },
    Func { params: Vec<TypeExpr>, ret: Box<TypeExpr>, effects: Vec<Name>, span: Span },
}

impl TypeExpr {
    pub fn span(&self) -> Span {
        match self {
            TypeExpr::Named { span, .. } | TypeExpr::Func { span, .. } => *span,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let { name: Name, mutable: bool, ty: Option<TypeExpr>, value: Expr, span: Span },
    Assign { name: Name, value: Expr, span: Span },
    While { cond: Expr, body: Block, span: Span },
    For { var: Name, iter: ForIter, body: Block, span: Span },
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ForIter {
    Range(Expr, Expr),
    Each(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn text(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub id: NodeId,
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum StrPart {
    Lit(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub label: Option<Name>,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub struct FieldInit {
    pub name: Name,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Lambda {
    pub params: Vec<Param>,
    pub ret: TypeExpr,
    pub effects: Vec<Name>,
    pub body: Block,
    pub effects_insert: Span,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Vec<StrPart>),
    Unit,
    Path(Vec<Name>),
    Field(Box<Expr>, Name),
    Call { callee: Box<Expr>, args: Vec<Arg> },
    Index(Box<Expr>, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    If { cond: Box<Expr>, then: Block, els: Option<Box<Expr>> },
    Match { scrut: Box<Expr>, arms: Vec<Arm> },
    Block(Block),
    Lambda(Rc<Lambda>),
    RecordLit { path: Vec<Name>, fields: Vec<FieldInit> },
    With { base: Box<Expr>, fields: Vec<FieldInit> },
    List(Vec<Expr>),
    Try(Box<Expr>),
    Assert(Box<Expr>),
    Return(Option<Box<Expr>>),
    Break,
    Continue,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Wild(Span),
    Bind(Name),
    Int(i64, Span),
    Str(String, Span),
    Bool(bool, Span),
    Variant { path: Vec<Name>, args: Vec<Pattern>, span: Span, id: NodeId },
}

impl Pattern {
    pub fn span(&self) -> Span {
        match self {
            Pattern::Wild(s) | Pattern::Int(_, s) | Pattern::Str(_, s) | Pattern::Bool(_, s) => *s,
            Pattern::Bind((_, s)) => *s,
            Pattern::Variant { span, .. } => *span,
        }
    }
    pub fn irrefutable(&self) -> bool {
        matches!(self, Pattern::Wild(_) | Pattern::Bind(_))
    }
}

pub fn is_upper(s: &str) -> bool {
    s.chars().next().map_or(false, |c| c.is_ascii_uppercase())
}

pub fn is_snake(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => {}
        _ => return false,
    }
    s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn is_camel(s: &str) -> bool {
    is_upper(s) && s.chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn to_snake(s: &str) -> String {
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                o.push('_');
            }
            o.push(c.to_ascii_lowercase());
        } else {
            o.push(c);
        }
    }
    o
}

pub fn to_camel(s: &str) -> String {
    let mut o = String::new();
    let mut up = true;
    for c in s.chars() {
        if c == '_' {
            up = true;
        } else if up {
            o.push(c.to_ascii_uppercase());
            up = false;
        } else {
            o.push(c);
        }
    }
    o
}
