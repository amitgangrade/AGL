//! Lexer. Whitespace-insensitive except for newlines, which end statements
//! (Go-style): a newline becomes a `Newline` token only when the previous token
//! can end an expression and we are not inside `(...)` or `[...]`.

use crate::diag::{Diag, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum StrPiece {
    Lit(String),
    /// Source of an interpolated `{expr}` and its absolute byte offset.
    Code(String, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(Vec<StrPiece>),
    Doc(String),
    KwModule,
    KwUse,
    KwPub,
    KwFn,
    KwType,
    KwEnum,
    KwLet,
    KwVar,
    KwIf,
    KwElse,
    KwMatch,
    KwFor,
    KwIn,
    KwWhile,
    KwBreak,
    KwContinue,
    KwReturn,
    KwTrue,
    KwFalse,
    KwTest,
    KwAssert,
    KwRequires,
    KwEnsures,
    KwWith,
    KwAnd,
    KwOr,
    KwNot,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semi,
    Dot,
    DotDot,
    Arrow,
    FatArrow,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Assign,
    Newline,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub fn keyword(s: &str) -> Option<Tok> {
    Some(match s {
        "module" => Tok::KwModule,
        "use" => Tok::KwUse,
        "pub" => Tok::KwPub,
        "fn" => Tok::KwFn,
        "type" => Tok::KwType,
        "enum" => Tok::KwEnum,
        "let" => Tok::KwLet,
        "var" => Tok::KwVar,
        "if" => Tok::KwIf,
        "else" => Tok::KwElse,
        "match" => Tok::KwMatch,
        "for" => Tok::KwFor,
        "in" => Tok::KwIn,
        "while" => Tok::KwWhile,
        "break" => Tok::KwBreak,
        "continue" => Tok::KwContinue,
        "return" => Tok::KwReturn,
        "true" => Tok::KwTrue,
        "false" => Tok::KwFalse,
        "test" => Tok::KwTest,
        "assert" => Tok::KwAssert,
        "requires" => Tok::KwRequires,
        "ensures" => Tok::KwEnsures,
        "with" => Tok::KwWith,
        "and" => Tok::KwAnd,
        "or" => Tok::KwOr,
        "not" => Tok::KwNot,
        _ => return None,
    })
}

pub fn describe(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => format!("identifier `{}`", s),
        Tok::Int(i) => format!("integer `{}`", i),
        Tok::Float(f) => format!("float `{}`", f),
        Tok::Str(_) => "string literal".into(),
        Tok::Doc(_) => "doc comment".into(),
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of file".into(),
        other => format!("`{}`", tok_text(other)),
    }
}

pub fn tok_text(t: &Tok) -> &'static str {
    match t {
        Tok::KwModule => "module",
        Tok::KwUse => "use",
        Tok::KwPub => "pub",
        Tok::KwFn => "fn",
        Tok::KwType => "type",
        Tok::KwEnum => "enum",
        Tok::KwLet => "let",
        Tok::KwVar => "var",
        Tok::KwIf => "if",
        Tok::KwElse => "else",
        Tok::KwMatch => "match",
        Tok::KwFor => "for",
        Tok::KwIn => "in",
        Tok::KwWhile => "while",
        Tok::KwBreak => "break",
        Tok::KwContinue => "continue",
        Tok::KwReturn => "return",
        Tok::KwTrue => "true",
        Tok::KwFalse => "false",
        Tok::KwTest => "test",
        Tok::KwAssert => "assert",
        Tok::KwRequires => "requires",
        Tok::KwEnsures => "ensures",
        Tok::KwWith => "with",
        Tok::KwAnd => "and",
        Tok::KwOr => "or",
        Tok::KwNot => "not",
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::Semi => ";",
        Tok::Dot => ".",
        Tok::DotDot => "..",
        Tok::Arrow => "->",
        Tok::FatArrow => "=>",
        Tok::Question => "?",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::EqEq => "==",
        Tok::NotEq => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::Assign => "=",
        _ => "?",
    }
}

fn ends_stmt(t: &Tok) -> bool {
    matches!(
        t,
        Tok::Ident(_)
            | Tok::Int(_)
            | Tok::Float(_)
            | Tok::Str(_)
            | Tok::KwTrue
            | Tok::KwFalse
            | Tok::KwBreak
            | Tok::KwContinue
            | Tok::KwReturn
            | Tok::RParen
            | Tok::RBracket
            | Tok::RBrace
            | Tok::Question
    )
}

/// Lex `src`. `base` is the absolute offset of `src` inside its file
/// (non-zero when lexing an interpolated expression inside a string).
pub fn lex(src: &str, file: u32, base: u32) -> (Vec<Token>, Vec<Diag>) {
    let b = src.as_bytes();
    let mut toks: Vec<Token> = Vec::new();
    let mut diags = Vec::new();
    let mut depth: Vec<u8> = Vec::new();
    let mut i = 0usize;
    let sp = |s: usize, e: usize| Span::new(file, base + s as u32, base + e as u32);

    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            let allow = matches!(depth.last(), None | Some(b'{'));
            if allow && toks.last().map_or(false, |t| ends_stmt(&t.tok)) {
                toks.push(Token { tok: Tok::Newline, span: sp(i, i + 1) });
            }
            i += 1;
            continue;
        }
        if c == b' ' || c == b'\t' || c == b'\r' {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let start = i;
            let mut j = i;
            while j < b.len() && b[j] != b'\n' {
                j += 1;
            }
            if b.get(i + 2) == Some(&b'/') && b.get(i + 3) != Some(&b'/') {
                let text = src[i + 3..j].trim().to_string();
                toks.push(Token { tok: Tok::Doc(text), span: sp(start, j) });
            }
            i = j;
            continue;
        }
        let start = i;
        if c.is_ascii_digit() {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'_') {
                j += 1;
            }
            let mut is_float = false;
            if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                is_float = true;
                j += 1;
                while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'_') {
                    j += 1;
                }
            }
            let text: String = src[i..j].chars().filter(|&c| c != '_').collect();
            let tok = if is_float {
                match text.parse::<f64>() {
                    Ok(f) => Tok::Float(f),
                    Err(_) => {
                        diags.push(Diag::error("E0103", sp(i, j), format!("invalid float literal `{}`", text)));
                        Tok::Float(0.0)
                    }
                }
            } else {
                match text.parse::<i64>() {
                    Ok(v) => Tok::Int(v),
                    Err(_) => {
                        diags.push(Diag::error("E0103", sp(i, j), format!("integer literal `{}` does not fit in Int (64-bit)", text)));
                        Tok::Int(0)
                    }
                }
            };
            toks.push(Token { tok, span: sp(i, j) });
            i = j;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                j += 1;
            }
            let word = &src[i..j];
            let tok = keyword(word).unwrap_or_else(|| Tok::Ident(word.to_string()));
            toks.push(Token { tok, span: sp(i, j) });
            i = j;
            continue;
        }
        if c == b'"' {
            let (pieces, end, err) = lex_string(src, i, base);
            if let Some(e) = err {
                diags.push(Diag::error("E0102", sp(i, end), e));
            }
            toks.push(Token { tok: Tok::Str(pieces), span: sp(i, end) });
            i = end;
            continue;
        }
        let two = if i + 1 < b.len() { Some((c, b[i + 1])) } else { None };
        let two_tok = match two {
            Some((b'-', b'>')) => Some(Tok::Arrow),
            Some((b'=', b'>')) => Some(Tok::FatArrow),
            Some((b'=', b'=')) => Some(Tok::EqEq),
            Some((b'!', b'=')) => Some(Tok::NotEq),
            Some((b'<', b'=')) => Some(Tok::Le),
            Some((b'>', b'=')) => Some(Tok::Ge),
            Some((b'.', b'.')) => Some(Tok::DotDot),
            Some((b'&', b'&')) => {
                diags.push(
                    Diag::error("E0101", sp(i, i + 2), "`&&` is not an AGL operator")
                        .fix(sp(i, i + 2), "and", "use the keyword `and`"),
                );
                Some(Tok::KwAnd)
            }
            Some((b'|', b'|')) => {
                diags.push(
                    Diag::error("E0101", sp(i, i + 2), "`||` is not an AGL operator")
                        .fix(sp(i, i + 2), "or", "use the keyword `or`"),
                );
                Some(Tok::KwOr)
            }
            _ => None,
        };
        if let Some(t) = two_tok {
            toks.push(Token { tok: t, span: sp(i, i + 2) });
            i += 2;
            continue;
        }
        let one = match c {
            b'(' => Some(Tok::LParen),
            b')' => Some(Tok::RParen),
            b'[' => Some(Tok::LBracket),
            b']' => Some(Tok::RBracket),
            b'{' => Some(Tok::LBrace),
            b'}' => Some(Tok::RBrace),
            b',' => Some(Tok::Comma),
            b':' => Some(Tok::Colon),
            b';' => Some(Tok::Semi),
            b'.' => Some(Tok::Dot),
            b'?' => Some(Tok::Question),
            b'+' => Some(Tok::Plus),
            b'-' => Some(Tok::Minus),
            b'*' => Some(Tok::Star),
            b'/' => Some(Tok::Slash),
            b'%' => Some(Tok::Percent),
            b'<' => Some(Tok::Lt),
            b'>' => Some(Tok::Gt),
            b'=' => Some(Tok::Assign),
            b'!' => {
                diags.push(
                    Diag::error("E0101", sp(i, i + 1), "`!` is not an AGL operator")
                        .fix(sp(i, i + 1), "not ", "use the keyword `not`"),
                );
                Some(Tok::KwNot)
            }
            _ => None,
        };
        match one {
            Some(t) => {
                match t {
                    Tok::LParen => depth.push(b'('),
                    Tok::LBracket => depth.push(b'['),
                    Tok::LBrace => depth.push(b'{'),
                    Tok::RParen | Tok::RBracket | Tok::RBrace => {
                        depth.pop();
                    }
                    _ => {}
                }
                toks.push(Token { tok: t, span: sp(i, i + 1) });
                i += 1;
            }
            None => {
                let ch = src[start..].chars().next().unwrap();
                diags.push(Diag::error("E0101", sp(i, i + ch.len_utf8()), format!("unexpected character `{}`", ch)));
                i += ch.len_utf8();
            }
        }
    }
    if toks.last().map_or(false, |t| ends_stmt(&t.tok)) {
        toks.push(Token { tok: Tok::Newline, span: sp(b.len(), b.len()) });
    }
    toks.push(Token { tok: Tok::Eof, span: sp(b.len(), b.len()) });
    (toks, diags)
}

/// Returns pieces, end offset (exclusive, relative to src), optional error.
fn lex_string(src: &str, start: usize, base: u32) -> (Vec<StrPiece>, usize, Option<String>) {
    let mut pieces = Vec::new();
    let mut cur = String::new();
    let mut it = src[start + 1..].char_indices().peekable();
    let off0 = start + 1;
    while let Some((k, ch)) = it.next() {
        let pos = off0 + k;
        match ch {
            '"' => {
                if !cur.is_empty() || pieces.is_empty() {
                    pieces.push(StrPiece::Lit(cur));
                }
                return (pieces, pos + 1, None);
            }
            '\\' => match it.next() {
                Some((_, 'n')) => cur.push('\n'),
                Some((_, 't')) => cur.push('\t'),
                Some((_, 'r')) => cur.push('\r'),
                Some((_, '0')) => cur.push('\0'),
                Some((_, '\\')) => cur.push('\\'),
                Some((_, '"')) => cur.push('"'),
                Some((_, '{')) => cur.push('{'),
                Some((_, '}')) => cur.push('}'),
                Some((_, other)) => {
                    return (pieces, pos + 1 + other.len_utf8(), Some(format!("unknown escape `\\{}`", other)));
                }
                None => return (pieces, src.len(), Some("unterminated string literal".into())),
            },
            '{' => {
                if !cur.is_empty() {
                    pieces.push(StrPiece::Lit(std::mem::take(&mut cur)));
                }
                let code_start = pos + 1;
                let mut depth = 1;
                let mut in_str = false;
                let mut end = None;
                while let Some((k2, c2)) = it.next() {
                    let p2 = off0 + k2;
                    if in_str {
                        if c2 == '\\' {
                            it.next();
                        } else if c2 == '"' {
                            in_str = false;
                        }
                        continue;
                    }
                    match c2 {
                        '"' => in_str = true,
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(p2);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                match end {
                    Some(e) => pieces.push(StrPiece::Code(src[code_start..e].to_string(), base + code_start as u32)),
                    None => return (pieces, src.len(), Some("unterminated `{` interpolation in string".into())),
                }
            }
            _ => cur.push(ch),
        }
    }
    (pieces, src.len(), Some("unterminated string literal".into()))
}
