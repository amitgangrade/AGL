//! Source spans, source files and structured diagnostics.
//!
//! Every diagnostic carries a stable code (e.g. `E0401`), a precise span and,
//! where possible, a machine-applicable fix. Diagnostics render either for
//! humans or as one JSON object per line (`--json`) for LLM agents.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub file: u32,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(file: u32, start: u32, end: u32) -> Span {
        Span { file, start, end }
    }
    pub fn to(self, other: Span) -> Span {
        Span { file: self.file, start: self.start.min(other.start), end: self.end.max(other.end) }
    }
    pub fn at_end(self) -> Span {
        Span { file: self.file, start: self.end, end: self.end }
    }
    pub fn at_start(self) -> Span {
        Span { file: self.file, start: self.start, end: self.start }
    }
    pub fn contains(self, other: Span) -> bool {
        self.file == other.file && self.start <= other.start && other.end <= self.end
    }
}

pub struct SourceFile {
    pub path: String,
    pub text: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    pub fn new(path: String, text: String) -> SourceFile {
        let mut line_starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i as u32 + 1);
            }
        }
        SourceFile { path, text, line_starts }
    }

    /// 1-based line and column (column counted in characters).
    pub fn line_col(&self, off: u32) -> (u32, u32) {
        let off = off.min(self.text.len() as u32);
        let line = match self.line_starts.binary_search(&off) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.line_starts[line] as usize;
        let col = self.text[start..off as usize].chars().count() as u32 + 1;
        (line as u32 + 1, col)
    }

    pub fn line_text(&self, line: u32) -> &str {
        let i = (line - 1) as usize;
        let s = self.line_starts[i] as usize;
        let e = self.line_starts.get(i + 1).map(|&x| x as usize).unwrap_or(self.text.len());
        self.text[s..e].trim_end_matches(['\n', '\r'])
    }
}

#[derive(Default)]
pub struct SourceMap {
    pub files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn add(&mut self, path: String, text: String) -> u32 {
        self.files.push(SourceFile::new(path, text));
        (self.files.len() - 1) as u32
    }
    pub fn file(&self, id: u32) -> &SourceFile {
        &self.files[id as usize]
    }
    pub fn snippet(&self, sp: Span) -> &str {
        let f = self.file(sp.file);
        let s = (sp.start as usize).min(f.text.len());
        let e = (sp.end as usize).min(f.text.len()).max(s);
        &f.text[s..e]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub span: Span,
    pub replacement: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub notes: Vec<String>,
    pub fix: Option<Fix>,
}

impl Diag {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Diag {
        Diag { code, severity: Severity::Error, message: message.into(), span, notes: vec![], fix: None }
    }
    pub fn note(mut self, n: impl Into<String>) -> Diag {
        self.notes.push(n.into());
        self
    }
    pub fn fix(mut self, span: Span, replacement: impl Into<String>, description: impl Into<String>) -> Diag {
        self.fix = Some(Fix { span, replacement: replacement.into(), description: description.into() });
        self
    }
}

pub fn render_human(d: &Diag, sm: &SourceMap) -> String {
    let sev = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let mut out = format!("{}[{}]: {}\n", sev, d.code, d.message);
    if (d.span.file as usize) < sm.files.len() {
        let f = sm.file(d.span.file);
        let (line, col) = f.line_col(d.span.start);
        let (eline, ecol) = f.line_col(d.span.end);
        let gutter = line.to_string().len();
        let pad = " ".repeat(gutter);
        out.push_str(&format!("{}--> {}:{}:{}\n", pad, f.path, line, col));
        out.push_str(&format!("{} |\n", pad));
        let text = f.line_text(line);
        out.push_str(&format!("{} | {}\n", line, text));
        let width = if eline == line { (ecol.saturating_sub(col)).max(1) } else { 1 };
        out.push_str(&format!(
            "{} | {}{}\n",
            pad,
            " ".repeat(col.saturating_sub(1) as usize),
            "^".repeat(width as usize)
        ));
        for n in &d.notes {
            out.push_str(&format!("{} = note: {}\n", pad, n));
        }
        if let Some(fx) = &d.fix {
            if fx.span.start == fx.span.end {
                out.push_str(&format!("{} = fix: {}: insert `{}`\n", pad, fx.description, fx.replacement));
            } else if fx.replacement.is_empty() {
                out.push_str(&format!("{} = fix: {}: delete `{}`\n", pad, fx.description, sm.snippet(fx.span)));
            } else {
                out.push_str(&format!("{} = fix: {}: replace `{}` with `{}`\n", pad, fx.description, sm.snippet(fx.span), fx.replacement));
            }
        }
    } else {
        for n in &d.notes {
            out.push_str(&format!("  = note: {}\n", n));
        }
    }
    out
}

pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn json_pos(sm: &SourceMap, sp: Span) -> String {
    if (sp.file as usize) >= sm.files.len() {
        return "null".into();
    }
    let f = sm.file(sp.file);
    let (l, c) = f.line_col(sp.start);
    let (el, ec) = f.line_col(sp.end);
    format!(
        "{{\"file\":{},\"line\":{},\"col\":{},\"end_line\":{},\"end_col\":{},\"start_offset\":{},\"end_offset\":{}}}",
        json_str(&f.path),
        l,
        c,
        el,
        ec,
        sp.start,
        sp.end
    )
}

pub fn render_json(d: &Diag, sm: &SourceMap) -> String {
    let sev = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let notes: Vec<String> = d.notes.iter().map(|n| json_str(n)).collect();
    let fix = match &d.fix {
        Some(f) => format!(
            "{{\"description\":{},\"location\":{},\"replacement\":{}}}",
            json_str(&f.description),
            json_pos(sm, f.span),
            json_str(&f.replacement)
        ),
        None => "null".into(),
    };
    format!(
        "{{\"kind\":\"diagnostic\",\"code\":{},\"severity\":\"{}\",\"message\":{},\"location\":{},\"notes\":[{}],\"fix\":{}}}",
        json_str(d.code),
        sev,
        json_str(&d.message),
        json_pos(sm, d.span),
        notes.join(","),
        fix
    )
}

/// Optimal-string-alignment distance (Levenshtein plus adjacent
/// transpositions), used for "did you mean" suggestions.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=m {
        d[0][j] = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[n][m]
}

pub fn suggest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let limit = (name.len() / 3).max(1);
    let mut best: Option<(usize, &str)> = None;
    for c in candidates {
        if c == name {
            continue;
        }
        let d = edit_distance(name, c);
        if d <= limit && best.map_or(true, |(bd, _)| d < bd) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c.to_string())
}
