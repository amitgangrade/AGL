//! Recursive-descent parser. The grammar is LL(2) except for record literals
//! (`Name { field: ...`), which need three tokens of lookahead. It is small on
//! purpose: it fits in a grammar-constrained decoder.

use crate::ast::*;
use crate::diag::{Diag, Span};
use crate::lexer::{describe, lex, StrPiece, Tok, Token};
use std::rc::Rc;

type PR<T> = Result<T, ()>;

pub struct Parser<'a> {
    toks: Vec<Token>,
    pos: usize,
    file: u32,
    pub diags: Vec<Diag>,
    next_id: &'a mut u32,
}

pub fn parse_file(src: &str, file: u32, next_id: &mut u32) -> (Module, Vec<Diag>) {
    let (toks, mut diags) = lex(src, file, 0);
    let mut p = Parser { toks, pos: 0, file, diags: vec![], next_id };
    let m = p.parse_module();
    diags.extend(p.diags);
    (m, diags)
}

/// Parse a bodiless signature such as `fn len[T](xs: List[T]) -> Int`.
/// Used for the built-in standard library.
pub fn parse_signature(src: &str, file: u32, next_id: &mut u32) -> Result<FnDecl, Vec<Diag>> {
    let (toks, diags) = lex(src, file, 0);
    if !diags.is_empty() {
        return Err(diags);
    }
    let mut p = Parser { toks, pos: 0, file, diags: vec![], next_id };
    match p.parse_fn(None, false, false) {
        Ok(f) => Ok(f),
        Err(_) => Err(p.diags),
    }
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }
    fn span(&self) -> Span {
        self.toks[self.pos].span
    }
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn at(&self, t: &Tok) -> bool {
        self.peek() == t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: &Tok, what: &str) -> PR<Span> {
        if self.at(t) {
            Ok(self.bump().span)
        } else {
            self.err_expected(what)
        }
    }
    fn err_expected<T>(&mut self, what: &str) -> PR<T> {
        let found = describe(self.peek());
        self.diags.push(Diag::error("E0110", self.span(), format!("expected {}, found {}", what, found)));
        Err(())
    }
    fn skip_nl(&mut self) {
        while matches!(self.peek(), Tok::Newline | Tok::Semi) {
            self.bump();
        }
    }
    fn ident(&mut self, what: &str) -> PR<Name> {
        if let Tok::Ident(s) = self.peek().clone() {
            let sp = self.bump().span;
            Ok((s, sp))
        } else {
            self.err_expected(what)
        }
    }
    fn new_id(&mut self) -> NodeId {
        let i = *self.next_id;
        *self.next_id += 1;
        i
    }
    fn mk(&mut self, kind: ExprKind, span: Span) -> Expr {
        Expr { id: self.new_id(), kind, span }
    }
    fn docs(&mut self) -> Option<String> {
        let mut lines = Vec::new();
        loop {
            match self.peek().clone() {
                Tok::Doc(d) => {
                    self.bump();
                    lines.push(d);
                }
                Tok::Newline | Tok::Semi if !lines.is_empty() => {
                    self.bump();
                }
                _ => break,
            }
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }
    fn end_of_line(&mut self) -> PR<()> {
        if matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::Eof) {
            self.skip_nl();
            Ok(())
        } else {
            self.err_expected("end of line")
        }
    }

    /// Skip to the next plausible top-level item after an error.
    fn sync_top(&mut self) {
        loop {
            let prev_ok = self.pos == 0
                || matches!(self.toks[self.pos - 1].tok, Tok::Newline | Tok::RBrace | Tok::Doc(_) | Tok::Semi);
            match self.peek() {
                Tok::Eof => return,
                Tok::KwType | Tok::KwEnum | Tok::KwTest | Tok::KwPub | Tok::KwUse | Tok::Doc(_) if prev_ok => return,
                Tok::KwFn if prev_ok && matches!(self.peek_at(1), Tok::Ident(_)) => return,
                _ => {
                    self.bump();
                }
            }
        }
    }

    pub fn parse_module(&mut self) -> Module {
        self.skip_nl();
        let doc = self.docs();
        self.skip_nl();
        let mut name = vec![];
        if self.at(&Tok::KwModule) {
            self.bump();
            match self.path_segments() {
                Ok(segs) => name = segs,
                Err(_) => self.sync_top(),
            }
            let _ = self.end_of_line();
        } else {
            self.diags.push(
                Diag::error("E0111", self.span().at_start(), "every file must start with `module <path>`")
                    .note("the module path must match the file location, e.g. `module app.billing` lives in `app/billing.agl`"),
            );
        }
        let mut uses = vec![];
        let mut items = vec![];
        loop {
            self.skip_nl();
            let docs = self.docs();
            self.skip_nl();
            match self.peek() {
                Tok::Eof => break,
                Tok::KwUse => {
                    if !items.is_empty() {
                        self.diags.push(Diag::error(
                            "E0112",
                            self.span(),
                            "`use` declarations must come before all items in a module",
                        ));
                    }
                    match self.parse_use() {
                        Ok(u) => uses.push(u),
                        Err(_) => self.sync_top(),
                    }
                }
                _ => match self.parse_item(docs) {
                    Ok(it) => items.push(it),
                    Err(_) => self.sync_top(),
                },
            }
        }
        Module { name, file: self.file, doc, uses, items }
    }

    fn path_segments(&mut self) -> PR<Vec<Name>> {
        let mut segs = vec![self.ident("a module path")?];
        while self.at(&Tok::Dot) {
            self.bump();
            segs.push(self.ident("a path segment")?);
        }
        Ok(segs)
    }

    fn parse_use(&mut self) -> PR<Use> {
        let start = self.expect(&Tok::KwUse, "`use`")?;
        let mut path = vec![self.ident("a module path")?];
        let mut items = None;
        while self.eat(&Tok::Dot) {
            if self.at(&Tok::LBrace) {
                self.bump();
                let mut list = vec![];
                loop {
                    if self.at(&Tok::RBrace) {
                        break;
                    }
                    list.push(self.ident("an item name")?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.expect(&Tok::RBrace, "`}`")?;
                items = Some(list);
                break;
            }
            path.push(self.ident("a path segment")?);
        }
        let span = start.to(self.prev_span());
        self.end_of_line()?;
        Ok(Use { path, items, span })
    }

    fn parse_item(&mut self, docs: Option<String>) -> PR<Item> {
        let start = self.span();
        let public = self.eat(&Tok::KwPub);
        match self.peek() {
            Tok::KwFn => Ok(Item::Fn(self.parse_fn(docs, public, true).map(|mut f| {
                f.span = start.to(f.span);
                f.header_span = start.to(f.header_span);
                f
            })?)),
            Tok::KwType => Ok(Item::Record(self.parse_record(docs, public, start)?)),
            Tok::KwEnum => Ok(Item::Enum(self.parse_enum(docs, public, start)?)),
            Tok::KwTest if !public => Ok(Item::Test(self.parse_test()?)),
            _ => self.err_expected("an item (`fn`, `type`, `enum` or `test`)"),
        }
    }

    fn parse_generics(&mut self) -> PR<Vec<Name>> {
        let mut gs = vec![];
        if self.eat(&Tok::LBracket) {
            loop {
                gs.push(self.ident("a type parameter")?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(&Tok::RBracket, "`]`")?;
        }
        Ok(gs)
    }

    fn parse_effects(&mut self) -> PR<Vec<Name>> {
        let mut effs = vec![];
        if self.eat(&Tok::KwWith) {
            loop {
                effs.push(self.ident("an effect name (e.g. `io`)")?);
                if !self.eat(&Tok::Plus) {
                    break;
                }
            }
        }
        Ok(effs)
    }

    fn parse_params(&mut self) -> PR<Vec<Param>> {
        self.expect(&Tok::LParen, "`(`")?;
        let mut params = vec![];
        loop {
            if self.at(&Tok::RParen) {
                break;
            }
            let name = self.ident("a parameter name")?;
            if !self.at(&Tok::Colon) {
                self.diags.push(
                    Diag::error("E0115", name.1, format!("parameter `{}` needs a type annotation", name.0))
                        .note("all parameters of functions and lambdas are explicitly typed"),
                );
                return Err(());
            }
            self.bump();
            let ty = self.parse_type()?;
            params.push(Param { name, ty });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RParen, "`)`")?;
        Ok(params)
    }

    pub fn parse_fn(&mut self, doc: Option<String>, public: bool, with_body: bool) -> PR<FnDecl> {
        let start = self.expect(&Tok::KwFn, "`fn`")?;
        let name = self.ident("a function name")?;
        let generics = self.parse_generics()?;
        let params = self.parse_params()?;
        let ret = if self.eat(&Tok::Arrow) {
            self.parse_type()?
        } else {
            TypeExpr::Named { path: vec![("Unit".into(), self.prev_span().at_end())], args: vec![], span: self.prev_span().at_end() }
        };
        let effects = self.parse_effects()?;
        let effects_insert = self.prev_span().at_end();
        let mut requires = vec![];
        let mut ensures = vec![];
        loop {
            let save = self.pos;
            self.skip_nl();
            if self.eat(&Tok::KwRequires) {
                requires.push(self.expr()?);
            } else if self.eat(&Tok::KwEnsures) {
                ensures.push(self.expr()?);
            } else {
                self.pos = save;
                break;
            }
        }
        let header_span = start.to(self.prev_span());
        let body = if with_body {
            self.skip_nl();
            if !self.at(&Tok::LBrace) {
                return self.err_expected("`{` to start the function body");
            }
            self.parse_block()?
        } else {
            Block { stmts: vec![], tail: None, span: header_span.at_end() }
        };
        let span = start.to(body.span);
        Ok(FnDecl { name, public, doc, generics, params, ret, effects, requires, ensures, body, span, header_span, effects_insert })
    }

    fn parse_fields(&mut self, close: &Tok) -> PR<Vec<FieldDecl>> {
        let mut fields = vec![];
        loop {
            self.skip_nl();
            let doc = self.docs();
            self.skip_nl();
            if self.at(close) {
                break;
            }
            let name = self.ident("a field name")?;
            self.expect(&Tok::Colon, "`:` and a field type")?;
            let ty = self.parse_type()?;
            fields.push(FieldDecl { name, ty, doc });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::Semi) && !self.at(close) {
                return self.err_expected("`,` or a new line between fields");
            }
        }
        Ok(fields)
    }

    fn parse_record(&mut self, doc: Option<String>, public: bool, start: Span) -> PR<RecordDecl> {
        self.expect(&Tok::KwType, "`type`")?;
        let name = self.ident("a type name")?;
        let generics = self.parse_generics()?;
        self.expect(&Tok::Assign, "`=`")?;
        self.expect(&Tok::LBrace, "`{` (records are the only kind of `type`; use `enum` for sum types)")?;
        let fields = self.parse_fields(&Tok::RBrace)?;
        let end = self.expect(&Tok::RBrace, "`}`")?;
        Ok(RecordDecl { name, public, doc, generics, fields, span: start.to(end) })
    }

    fn parse_enum(&mut self, doc: Option<String>, public: bool, start: Span) -> PR<EnumDecl> {
        self.expect(&Tok::KwEnum, "`enum`")?;
        let name = self.ident("an enum name")?;
        let generics = self.parse_generics()?;
        self.expect(&Tok::LBrace, "`{`")?;
        let mut variants = vec![];
        loop {
            self.skip_nl();
            let vdoc = self.docs();
            self.skip_nl();
            if self.at(&Tok::RBrace) {
                break;
            }
            let vname = self.ident("a variant name")?;
            let fields = if self.eat(&Tok::LParen) {
                let f = self.parse_fields(&Tok::RParen)?;
                self.expect(&Tok::RParen, "`)`")?;
                f
            } else {
                vec![]
            };
            variants.push(VariantDecl { name: vname, fields, doc: vdoc });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::Semi) && !self.at(&Tok::RBrace) {
                return self.err_expected("`,` or a new line between variants");
            }
        }
        let end = self.expect(&Tok::RBrace, "`}`")?;
        Ok(EnumDecl { name, public, doc, generics, variants, span: start.to(end) })
    }

    fn parse_test(&mut self) -> PR<TestDecl> {
        let start = self.expect(&Tok::KwTest, "`test`")?;
        let name = match self.peek().clone() {
            Tok::Str(pieces) => {
                self.bump();
                pieces
                    .into_iter()
                    .map(|p| match p {
                        StrPiece::Lit(s) => s,
                        StrPiece::Code(c, _) => format!("{{{}}}", c),
                    })
                    .collect::<String>()
            }
            _ => return self.err_expected("a test name string"),
        };
        let body = self.parse_block()?;
        Ok(TestDecl { name, span: start.to(body.span), body })
    }

    pub fn parse_type(&mut self) -> PR<TypeExpr> {
        let start = self.span();
        if self.eat(&Tok::KwFn) {
            self.expect(&Tok::LParen, "`(`")?;
            let mut params = vec![];
            loop {
                if self.at(&Tok::RParen) {
                    break;
                }
                params.push(self.parse_type()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(&Tok::RParen, "`)`")?;
            self.expect(&Tok::Arrow, "`->` (function types always state their return type)")?;
            let ret = self.parse_type()?;
            let effects = self.parse_effects()?;
            return Ok(TypeExpr::Func { params, ret: Box::new(ret), effects, span: start.to(self.prev_span()) });
        }
        let path = self.path_segments()?;
        let mut args = vec![];
        if self.eat(&Tok::LBracket) {
            loop {
                args.push(self.parse_type()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(&Tok::RBracket, "`]`")?;
        }
        Ok(TypeExpr::Named { path, args, span: start.to(self.prev_span()) })
    }

    pub fn parse_block(&mut self) -> PR<Block> {
        let start = self.expect(&Tok::LBrace, "`{`")?;
        let mut stmts = vec![];
        loop {
            self.skip_nl();
            while matches!(self.peek(), Tok::Doc(_)) {
                self.bump();
                self.skip_nl();
            }
            if self.at(&Tok::RBrace) {
                break;
            }
            if self.at(&Tok::Eof) {
                return self.err_expected("`}` to close the block");
            }
            let s = self.parse_stmt()?;
            stmts.push(s);
            if !matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::RBrace) {
                if self.at(&Tok::Assign) {
                    self.diags.push(
                        Diag::error("E0113", self.span(), "only local variables can be assigned")
                            .note("values are immutable; to change a field write `p = p with { field: value }`"),
                    );
                    return Err(());
                }
                return self.err_expected("a new line or `;` after the statement");
            }
        }
        let end = self.expect(&Tok::RBrace, "`}`")?;
        let tail = if matches!(stmts.last(), Some(Stmt::Expr(_))) {
            match stmts.pop() {
                Some(Stmt::Expr(e)) => Some(Box::new(e)),
                _ => None,
            }
        } else {
            None
        };
        Ok(Block { stmts, tail, span: start.to(end) })
    }

    fn parse_stmt(&mut self) -> PR<Stmt> {
        let start = self.span();
        match self.peek() {
            Tok::KwLet | Tok::KwVar => {
                let mutable = self.at(&Tok::KwVar);
                self.bump();
                let name = self.ident("a variable name")?;
                let ty = if self.eat(&Tok::Colon) { Some(self.parse_type()?) } else { None };
                self.expect(&Tok::Assign, "`=`")?;
                let value = self.expr()?;
                Ok(Stmt::Let { name, mutable, ty, span: start.to(value.span), value })
            }
            Tok::KwWhile => {
                self.bump();
                let cond = self.expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While { cond, span: start.to(body.span), body })
            }
            Tok::KwFor => {
                self.bump();
                let var = self.ident("a loop variable")?;
                self.expect(&Tok::KwIn, "`in`")?;
                let first = self.expr()?;
                let iter = if self.eat(&Tok::DotDot) { ForIter::Range(first, self.expr()?) } else { ForIter::Each(first) };
                let body = self.parse_block()?;
                Ok(Stmt::For { var, iter, span: start.to(body.span), body })
            }
            Tok::Ident(_) if self.peek_at(1) == &Tok::Assign => {
                let name = self.ident("a variable")?;
                self.bump();
                let value = self.expr()?;
                Ok(Stmt::Assign { name, span: start.to(value.span), value })
            }
            _ => Ok(Stmt::Expr(self.expr()?)),
        }
    }

    pub fn expr(&mut self) -> PR<Expr> {
        self.or_expr()
    }

    fn or_expr(&mut self) -> PR<Expr> {
        let mut l = self.and_expr()?;
        while self.eat(&Tok::KwOr) {
            let r = self.and_expr()?;
            let sp = l.span.to(r.span);
            l = self.mk(ExprKind::Binary(BinOp::Or, Box::new(l), Box::new(r)), sp);
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> PR<Expr> {
        let mut l = self.cmp_expr()?;
        while self.eat(&Tok::KwAnd) {
            let r = self.cmp_expr()?;
            let sp = l.span.to(r.span);
            l = self.mk(ExprKind::Binary(BinOp::And, Box::new(l), Box::new(r)), sp);
        }
        Ok(l)
    }

    fn cmp_op(&self) -> Option<BinOp> {
        Some(match self.peek() {
            Tok::EqEq => BinOp::Eq,
            Tok::NotEq => BinOp::Ne,
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            _ => return None,
        })
    }

    fn cmp_expr(&mut self) -> PR<Expr> {
        let l = self.add_expr()?;
        if let Some(op) = self.cmp_op() {
            self.bump();
            let r = self.add_expr()?;
            let sp = l.span.to(r.span);
            if self.cmp_op().is_some() {
                self.diags.push(
                    Diag::error("E0114", self.span(), "comparison operators cannot be chained")
                        .note("write `a < b and b < c` instead of `a < b < c`"),
                );
                return Err(());
            }
            return Ok(self.mk(ExprKind::Binary(op, Box::new(l), Box::new(r)), sp));
        }
        Ok(l)
    }

    fn add_expr(&mut self) -> PR<Expr> {
        let mut l = self.mul_expr()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let r = self.mul_expr()?;
            let sp = l.span.to(r.span);
            l = self.mk(ExprKind::Binary(op, Box::new(l), Box::new(r)), sp);
        }
        Ok(l)
    }

    fn mul_expr(&mut self) -> PR<Expr> {
        let mut l = self.unary_expr()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Rem,
                _ => break,
            };
            self.bump();
            let r = self.unary_expr()?;
            let sp = l.span.to(r.span);
            l = self.mk(ExprKind::Binary(op, Box::new(l), Box::new(r)), sp);
        }
        Ok(l)
    }

    fn unary_expr(&mut self) -> PR<Expr> {
        let start = self.span();
        if self.eat(&Tok::Minus) {
            let e = self.unary_expr()?;
            let sp = start.to(e.span);
            if let ExprKind::Int(v) = e.kind {
                return Ok(self.mk(ExprKind::Int(-v), sp));
            }
            if let ExprKind::Float(v) = e.kind {
                return Ok(self.mk(ExprKind::Float(-v), sp));
            }
            return Ok(self.mk(ExprKind::Unary(UnOp::Neg, Box::new(e)), sp));
        }
        if self.eat(&Tok::KwNot) {
            let e = self.unary_expr()?;
            let sp = start.to(e.span);
            return Ok(self.mk(ExprKind::Unary(UnOp::Not, Box::new(e)), sp));
        }
        self.postfix_expr()
    }

    fn field_inits(&mut self) -> PR<Vec<FieldInit>> {
        self.expect(&Tok::LBrace, "`{`")?;
        let mut fields = vec![];
        loop {
            self.skip_nl();
            if self.at(&Tok::RBrace) {
                break;
            }
            let name = self.ident("a field name")?;
            self.expect(&Tok::Colon, "`:`")?;
            let value = self.expr()?;
            fields.push(FieldInit { name, value });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::Semi) && !self.at(&Tok::RBrace) {
                return self.err_expected("`,` or a new line between fields");
            }
        }
        self.expect(&Tok::RBrace, "`}`")?;
        Ok(fields)
    }

    fn looks_like_fields(&self) -> bool {
        self.at(&Tok::LBrace) && matches!(self.peek_at(1), Tok::Ident(_)) && self.peek_at(2) == &Tok::Colon
    }

    fn postfix_expr(&mut self) -> PR<Expr> {
        let mut e = self.primary()?;
        loop {
            match self.peek() {
                Tok::LParen => {
                    self.bump();
                    let mut args = vec![];
                    loop {
                        if self.at(&Tok::RParen) {
                            break;
                        }
                        let label = if matches!(self.peek(), Tok::Ident(_)) && self.peek_at(1) == &Tok::Colon {
                            let l = self.ident("a label")?;
                            self.bump();
                            Some(l)
                        } else {
                            None
                        };
                        let value = self.expr()?;
                        args.push(Arg { label, value });
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&Tok::RParen, "`)` or `,`")?;
                    let sp = e.span.to(end);
                    e = self.mk(ExprKind::Call { callee: Box::new(e), args }, sp);
                }
                Tok::Dot => {
                    self.bump();
                    let name = self.ident("a field name")?;
                    let sp = e.span.to(name.1);
                    e = self.mk(ExprKind::Field(Box::new(e), name), sp);
                }
                Tok::LBracket => {
                    self.bump();
                    let idx = self.expr()?;
                    let end = self.expect(&Tok::RBracket, "`]`")?;
                    let sp = e.span.to(end);
                    e = self.mk(ExprKind::Index(Box::new(e), Box::new(idx)), sp);
                }
                Tok::Question => {
                    let end = self.bump().span;
                    let sp = e.span.to(end);
                    e = self.mk(ExprKind::Try(Box::new(e)), sp);
                }
                Tok::KwWith if self.peek_at(1) == &Tok::LBrace => {
                    self.bump();
                    let fields = self.field_inits()?;
                    let sp = e.span.to(self.prev_span());
                    e = self.mk(ExprKind::With { base: Box::new(e), fields }, sp);
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> PR<Expr> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(self.mk(ExprKind::Int(v), start))
            }
            Tok::Float(v) => {
                self.bump();
                Ok(self.mk(ExprKind::Float(v), start))
            }
            Tok::KwTrue => {
                self.bump();
                Ok(self.mk(ExprKind::Bool(true), start))
            }
            Tok::KwFalse => {
                self.bump();
                Ok(self.mk(ExprKind::Bool(false), start))
            }
            Tok::Str(pieces) => {
                self.bump();
                let mut parts = vec![];
                for p in pieces {
                    match p {
                        StrPiece::Lit(s) => parts.push(StrPart::Lit(s)),
                        StrPiece::Code(src, off) => {
                            let (toks, d) = lex(&src, self.file, off);
                            self.diags.extend(d);
                            let mut sub = Parser { toks, pos: 0, file: self.file, diags: vec![], next_id: &mut *self.next_id };
                            let r = sub.expr();
                            let ok = r.is_ok() && matches!(sub.peek(), Tok::Eof | Tok::Newline);
                            let sub_diags = std::mem::take(&mut sub.diags);
                            self.diags.extend(sub_diags);
                            match r {
                                Ok(e) if ok => parts.push(StrPart::Expr(e)),
                                _ => {
                                    self.diags.push(Diag::error("E0116", start, "invalid expression inside string interpolation `{...}`").note("write `\\{` for a literal brace"));
                                    return Err(());
                                }
                            }
                        }
                    }
                }
                Ok(self.mk(ExprKind::Str(parts), start))
            }
            Tok::LParen => {
                self.bump();
                if self.eat(&Tok::RParen) {
                    return Ok(self.mk(ExprKind::Unit, start.to(self.prev_span())));
                }
                let mut e = self.expr()?;
                if self.at(&Tok::Comma) {
                    self.diags.push(
                        Diag::error("E0117", self.span(), "AGL has no tuples")
                            .note("declare a record type (`type Pair = { a: Int, b: Int }`) to group values"),
                    );
                    return Err(());
                }
                let end = self.expect(&Tok::RParen, "`)`")?;
                e.span = start.to(end);
                Ok(e)
            }
            Tok::LBracket => {
                self.bump();
                let mut items = vec![];
                loop {
                    if self.at(&Tok::RBracket) {
                        break;
                    }
                    items.push(self.expr()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let end = self.expect(&Tok::RBracket, "`]` or `,`")?;
                Ok(self.mk(ExprKind::List(items), start.to(end)))
            }
            Tok::Ident(_) => {
                let mut segs = vec![self.ident("a name")?];
                while self.at(&Tok::Dot) && matches!(self.peek_at(1), Tok::Ident(_)) {
                    self.bump();
                    segs.push(self.ident("a name")?);
                }
                let sp = segs[0].1.to(segs.last().unwrap().1);
                if is_upper(&segs.last().unwrap().0) && self.looks_like_fields() {
                    let fields = self.field_inits()?;
                    let sp = sp.to(self.prev_span());
                    return Ok(self.mk(ExprKind::RecordLit { path: segs, fields }, sp));
                }
                Ok(self.mk(ExprKind::Path(segs), sp))
            }
            Tok::KwIf => self.parse_if(),
            Tok::KwMatch => self.parse_match(),
            Tok::LBrace => {
                let b = self.parse_block()?;
                let sp = b.span;
                Ok(self.mk(ExprKind::Block(b), sp))
            }
            Tok::KwFn => {
                self.bump();
                let params = self.parse_params()?;
                if !self.at(&Tok::Arrow) {
                    self.diags.push(
                        Diag::error("E0118", self.span(), "lambdas must declare their return type")
                            .note("write `fn(x: Int) -> Int { x + 1 }`"),
                    );
                    return Err(());
                }
                self.bump();
                let ret = self.parse_type()?;
                let effects = self.parse_effects()?;
                let effects_insert = self.prev_span().at_end();
                let body = self.parse_block()?;
                let sp = start.to(body.span);
                Ok(self.mk(ExprKind::Lambda(Rc::new(Lambda { params, ret, effects, body, effects_insert })), sp))
            }
            Tok::KwReturn => {
                self.bump();
                let value = if matches!(self.peek(), Tok::Newline | Tok::Semi | Tok::RBrace | Tok::Comma | Tok::RParen | Tok::Eof) {
                    None
                } else {
                    Some(Box::new(self.expr()?))
                };
                let sp = start.to(self.prev_span());
                Ok(self.mk(ExprKind::Return(value), sp))
            }
            Tok::KwAssert => {
                self.bump();
                let cond = self.expr()?;
                let sp = start.to(cond.span);
                Ok(self.mk(ExprKind::Assert(Box::new(cond)), sp))
            }
            Tok::KwBreak => {
                self.bump();
                Ok(self.mk(ExprKind::Break, start))
            }
            Tok::KwContinue => {
                self.bump();
                Ok(self.mk(ExprKind::Continue, start))
            }
            _ => self.err_expected("an expression"),
        }
    }

    fn parse_if(&mut self) -> PR<Expr> {
        let start = self.expect(&Tok::KwIf, "`if`")?;
        let cond = self.expr()?;
        let then = self.parse_block()?;
        let save = self.pos;
        self.skip_nl();
        let els = if self.eat(&Tok::KwElse) {
            if self.at(&Tok::KwIf) {
                Some(Box::new(self.parse_if()?))
            } else {
                let b = self.parse_block()?;
                let sp = b.span;
                Some(Box::new(self.mk(ExprKind::Block(b), sp)))
            }
        } else {
            self.pos = save;
            None
        };
        let end = els.as_ref().map(|e| e.span).unwrap_or(then.span);
        Ok(self.mk(ExprKind::If { cond: Box::new(cond), then, els }, start.to(end)))
    }

    fn parse_match(&mut self) -> PR<Expr> {
        let start = self.expect(&Tok::KwMatch, "`match`")?;
        let scrut = self.expr()?;
        self.expect(&Tok::LBrace, "`{`")?;
        let mut arms = vec![];
        loop {
            self.skip_nl();
            if self.at(&Tok::RBrace) {
                break;
            }
            let pat = self.parse_pattern()?;
            let guard = if self.eat(&Tok::KwIf) { Some(self.expr()?) } else { None };
            self.expect(&Tok::FatArrow, "`=>`")?;
            let body = self.expr()?;
            let span = pat.span().to(body.span);
            arms.push(Arm { pat, guard, body, span });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::Semi) && !self.at(&Tok::RBrace) {
                return self.err_expected("`,` or a new line between match arms");
            }
        }
        let end = self.expect(&Tok::RBrace, "`}`")?;
        Ok(self.mk(ExprKind::Match { scrut: Box::new(scrut), arms }, start.to(end)))
    }

    fn parse_pattern(&mut self) -> PR<Pattern> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Ident(s) if s == "_" => {
                self.bump();
                Ok(Pattern::Wild(start))
            }
            Tok::Ident(s) if !is_upper(&s) && self.peek_at(1) != &Tok::Dot => {
                let n = self.ident("a binding")?;
                Ok(Pattern::Bind(n))
            }
            Tok::Ident(_) => {
                let path = self.path_segments()?;
                let mut args = vec![];
                if self.eat(&Tok::LParen) {
                    loop {
                        if self.at(&Tok::RParen) {
                            break;
                        }
                        args.push(self.parse_pattern()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(&Tok::RParen, "`)`")?;
                }
                let id = self.new_id();
                Ok(Pattern::Variant { path, args, span: start.to(self.prev_span()), id })
            }
            Tok::Int(v) => {
                self.bump();
                Ok(Pattern::Int(v, start))
            }
            Tok::Minus => {
                self.bump();
                match self.peek().clone() {
                    Tok::Int(v) => {
                        self.bump();
                        Ok(Pattern::Int(-v, start.to(self.prev_span())))
                    }
                    _ => self.err_expected("an integer"),
                }
            }
            Tok::Str(pieces) => {
                self.bump();
                let mut s = String::new();
                for p in pieces {
                    match p {
                        StrPiece::Lit(l) => s.push_str(&l),
                        StrPiece::Code(..) => {
                            self.diags.push(Diag::error("E0119", start, "string patterns cannot contain interpolation"));
                            return Err(());
                        }
                    }
                }
                Ok(Pattern::Str(s, start))
            }
            Tok::KwTrue => {
                self.bump();
                Ok(Pattern::Bool(true, start))
            }
            Tok::KwFalse => {
                self.bump();
                Ok(Pattern::Bool(false, start))
            }
            _ => self.err_expected("a pattern"),
        }
    }
}
