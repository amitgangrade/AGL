//! Structural edits by definition name, and `agl fix`.
//!
//! Every edit follows the same protocol:
//! 1. load and check the program as it is;
//! 2. parse the new source and refuse it unless it is exactly the expected
//!    item(s); compute byte-range changes (text outside them is untouched);
//! 3. check the edited program in memory (`loader::load_with`);
//! 4. write the files, unless `atomic` is set and the edit introduces errors
//!    (then nothing is written: the original files stay as they were);
//! 5. report the diagnostics of the whole program after the edit.

use crate::agent::{diag_json, find_target, load, loc_json, loc_text, not_found, target_name, Loaded, Report, Target};
use crate::ast::{is_camel, is_snake, Item, Module};
use crate::checker::{ItemRef, RefKind};
use crate::diag::{render_human, Diag, SourceMap, Span};
use crate::index::{def_name_span, sites};
use crate::json::Json;
use crate::lexer::{keyword, lex, Tok};
use crate::loader::{ModId, Program};
use crate::parser::parse_file;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub enum Op {
    Replace { name: String, source: String },
    Add { source: String, after: Option<String>, module: Option<String> },
    Delete { name: String },
    Rename { name: String, new_name: String },
}

impl Op {
    fn name(&self) -> &'static str {
        match self {
            Op::Replace { .. } => "replace",
            Op::Add { .. } => "add",
            Op::Delete { .. } => "delete",
            Op::Rename { .. } => "rename",
        }
    }
}

pub struct Opts {
    /// Keep nothing if the edit introduces new errors.
    pub atomic: bool,
    /// Refuse to write files outside this (canonical) directory.
    pub root: Option<PathBuf>,
}

/// Byte ranges `[start, end)` of every item of a module, each including its
/// `///` doc comment (and the indentation before it).
pub fn module_extents(prog: &Program, mid: ModId) -> Vec<(usize, usize)> {
    let m = &prog.modules[mid];
    let text = &prog.sm.file(m.file).text;
    let (toks, _) = lex(text, m.file, 0);
    m.items
        .iter()
        .map(|it| {
            let sp = it.span();
            let mut start = sp.start as usize;
            if let Ok(k) = toks.binary_search_by_key(&sp.start, |t| t.span.start) {
                let mut j = k;
                while j > 0 {
                    match toks[j - 1].tok {
                        Tok::Doc(_) => start = toks[j - 1].span.start as usize,
                        Tok::Newline | Tok::Semi => {}
                        _ => break,
                    }
                    j -= 1;
                }
            }
            let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..start].chars().all(|c| c == ' ' || c == '\t') {
                start = line_start;
            }
            (start, (sp.end as usize).min(text.len()))
        })
        .collect()
}

pub fn item_extent(prog: &Program, r: ItemRef) -> (usize, usize) {
    module_extents(prog, r.module)[r.index]
}

/// Replace bytes `[start, end)` of `file` with `text`.
struct Change {
    file: u32,
    start: usize,
    end: usize,
    text: String,
}

/// Apply changes back to front in each file. Overlapping changes are refused.
fn apply(prog: &Program, mut changes: Vec<Change>) -> Result<BTreeMap<u32, String>, String> {
    changes.sort_by_key(|c| (c.file, std::cmp::Reverse(c.start), std::cmp::Reverse(c.end)));
    let mut out: BTreeMap<u32, String> = BTreeMap::new();
    let mut last: Option<(u32, usize)> = None;
    for c in changes {
        if let Some((f, s)) = last {
            if f == c.file && c.end > s {
                return Err("internal error: overlapping changes".into());
            }
        }
        last = Some((c.file, c.start));
        let text = out.entry(c.file).or_insert_with(|| prog.sm.file(c.file).text.clone());
        text.replace_range(c.start..c.end, &c.text);
    }
    Ok(out)
}

fn edit_json(op: &str, target: Option<&str>) -> Json {
    Json::obj(vec![("kind", Json::str("edit")), ("op", Json::str(op)), ("target", target.map(Json::str).into())])
}

/// The edit was not made: nothing was written.
fn refused(op: &str, target: Option<&str>, message: &str, diags: Option<(Json, String)>) -> Report {
    let mut j = edit_json(op, target);
    j.set("applied", false.into());
    j.set("rolled_back", false.into());
    j.set("error", Json::str(message));
    let mut human = format!("edit refused: {}\n", message);
    if let Some((dj, dh)) = diags {
        j.set("diagnostics", dj);
        human.push_str(&dh);
    }
    Report { json: j, human, code: 3 }
}

const PREFIX: &str = "module agl_edit\n";

/// Parse new source text as a list of items. Errors are reported against the
/// text as given (line 1 is its first line).
fn parse_items(op: &str, target: Option<&str>, source: &str) -> Result<Module, Report> {
    if source.trim_start().starts_with("module ") || source.trim_start().starts_with("module\t") {
        return Err(refused(op, target, "the new source must contain only definitions, not a `module` line", None));
    }
    let text = format!("{}{}", PREFIX, source);
    let mut ids = 0u32;
    let (m, diags) = parse_file(&text, 0, &mut ids);
    if !diags.is_empty() {
        let n = PREFIX.len() as u32;
        let shift = |sp: Span| Span::new(0, sp.start.saturating_sub(n), sp.end.saturating_sub(n));
        let mut sm = SourceMap::default();
        sm.add("<new source>".into(), source.to_string());
        let mut dj = vec![];
        let mut dh = String::new();
        for mut d in diags {
            d.span = shift(d.span);
            if let Some(f) = d.fix.as_mut() {
                f.span = shift(f.span);
            }
            dj.push(diag_json(&d, &sm));
            dh.push_str(&render_human(&d, &sm));
        }
        return Err(refused(op, target, "the new source does not parse", Some((Json::Arr(dj), dh))));
    }
    if !m.uses.is_empty() {
        return Err(refused(op, target, "the new source must contain only definitions; `use` lines belong at the top of the module", None));
    }
    if m.items.is_empty() {
        return Err(refused(op, target, "the new source contains no definition", None));
    }
    Ok(m)
}

/// Names visible at the top level of a module: its items, the names it
/// imports with `use a.b.{x}`, and the aliases of `use a.b` (here `b`).
fn module_names(prog: &Program, mid: ModId) -> HashSet<String> {
    let m = &prog.modules[mid];
    let mut names: HashSet<String> = m.items.iter().filter_map(|it| it.name().map(String::from)).collect();
    for u in &m.uses {
        match &u.items {
            Some(list) => names.extend(list.iter().map(|n| n.0.clone())),
            None => names.extend(u.path.last().map(|n| n.0.clone())),
        }
    }
    names
}

fn item_kind(it: &Item) -> &'static str {
    match it {
        Item::Fn(_) => "function",
        Item::Record(_) => "type",
        Item::Enum(_) => "enum",
        Item::Test(_) => "test",
    }
}

/// Run one structural edit on the program whose entry file is `path`.
pub fn run(path: &str, op: Op, opts: &Opts) -> Report {
    let opname = op.name();
    let before = match load(path, &HashMap::new()) {
        Ok(l) => l,
        Err(e) => return refused(opname, None, &e, None),
    };
    let prog = &before.prog;
    let mut extra: Vec<(&str, Json)> = vec![];
    let (target, changes) = match &op {
        Op::Replace { name, source } => {
            let Some(t) = find_target(prog, name) else { return refused(opname, None, &not_found(prog, name), None) };
            let tname = target_name(prog, t);
            if t.variant.is_some() {
                return refused(opname, Some(&tname), "a variant cannot be replaced on its own; replace its enum", None);
            }
            let m = match parse_items(opname, Some(&tname), source) {
                Ok(m) => m,
                Err(r) => return r,
            };
            let old = &prog.modules[t.item.module].items[t.item.index];
            if m.items.len() != 1 {
                return refused(opname, Some(&tname), &format!("the new source must be exactly one definition, found {}", m.items.len()), None);
            }
            if m.items[0].name() != old.name() {
                let msg = format!(
                    "the new source defines `{}`, not `{}`; use `agl rename` to rename, or `agl edit add` to add a definition",
                    m.items[0].name().unwrap_or("a test"),
                    old.name().unwrap_or("")
                );
                return refused(opname, Some(&tname), &msg, None);
            }
            let (s, e) = item_extent(prog, t.item);
            let file = prog.modules[t.item.module].file;
            (Some(tname), vec![Change { file, start: s, end: e, text: source.trim().to_string() }])
        }
        Op::Delete { name } => {
            let Some(t) = find_target(prog, name) else { return refused(opname, None, &not_found(prog, name), None) };
            let tname = target_name(prog, t);
            if t.variant.is_some() {
                return refused(opname, Some(&tname), "a variant cannot be deleted on its own; replace its enum", None);
            }
            let file = prog.modules[t.item.module].file;
            let text = &prog.sm.file(file).text;
            let (mut s, mut e) = item_extent(prog, t.item);
            // Also take the rest of the last line, and the blank lines that
            // separated the item from its neighbours (keeping one).
            let line_end = |i: usize| text[i..].find('\n').map_or(text.len(), |k| i + k + 1);
            if text[e..line_end(e)].trim().is_empty() {
                e = line_end(e);
            }
            let mut blank_end = e;
            while blank_end < text.len() && text[blank_end..line_end(blank_end)].trim().is_empty() {
                blank_end = line_end(blank_end);
            }
            if blank_end >= text.len() {
                // The last item: drop the blank lines before it too.
                e = blank_end;
                while s > 0 && text[..s].ends_with("\n\n") {
                    s -= 1;
                }
            } else if s == 0 || text[..s].ends_with("\n\n") {
                e = blank_end;
            }
            (Some(tname), vec![Change { file, start: s, end: e, text: String::new() }])
        }
        Op::Add { source, after, module } => {
            let mid = match module {
                Some(mname) => match prog.by_name.get(mname.as_str()) {
                    Some(&m) => m,
                    None => {
                        let msg = format!("module `{}` is not part of the program loaded from `{}` (it must be imported, directly or indirectly)", mname, path);
                        return refused(opname, None, &msg, None);
                    }
                },
                None => prog.entry,
            };
            let anchor = match after {
                Some(a) => match crate::tools::find_item(prog, mid, a) {
                    Some(r) if module.is_none() || r.module == mid => Some(r),
                    Some(_) => return refused(opname, None, &format!("`{}` is not in module `{}`", a, prog.modules[mid].dotted()), None),
                    None => return refused(opname, None, &not_found(prog, a), None),
                },
                None => None,
            };
            let mid = anchor.map_or(mid, |r| r.module);
            let m = match parse_items(opname, None, source) {
                Ok(m) => m,
                Err(r) => return r,
            };
            let mut taken = module_names(prog, mid);
            let mut added = vec![];
            for it in &m.items {
                if let Some(n) = it.name() {
                    if !taken.insert(n.to_string()) {
                        let msg = format!("`{}` is already defined or imported in module `{}`", n, prog.modules[mid].dotted());
                        return refused(opname, None, &msg, None);
                    }
                    added.push(n.to_string());
                }
            }
            let file = prog.modules[mid].file;
            let text = &prog.sm.file(file).text;
            let src = source.trim();
            let change = match anchor {
                Some(r) => {
                    let (_, e) = item_extent(prog, r);
                    Change { file, start: e, end: e, text: format!("\n\n{}", src) }
                }
                None if text.ends_with("\n\n") => Change { file, start: text.len(), end: text.len(), text: format!("{}\n", src) },
                None if text.ends_with('\n') => Change { file, start: text.len(), end: text.len(), text: format!("\n{}\n", src) },
                None => Change { file, start: text.len(), end: text.len(), text: format!("\n\n{}\n", src) },
            };
            extra.push(("module", Json::str(prog.modules[mid].dotted())));
            extra.push(("added", Json::strs(&added)));
            (None, vec![change])
        }
        Op::Rename { name, new_name } => {
            let Some(t) = find_target(prog, name) else { return refused(opname, None, &not_found(prog, name), None) };
            let tname = target_name(prog, t);
            if !before.checked {
                return refused(opname, Some(&tname), "the program has syntax or module errors; fix them before renaming", Some((before.diags_json(), before.diags_human())));
            }
            if let Err(msg) = check_new_name(&before, t, new_name) {
                return refused(opname, Some(&tname), &msg, None);
            }
            let old = prog.sm.snippet(def_name_span(&before, t)).to_string();
            let mut spans = vec![def_name_span(&before, t)];
            spans.extend(sites(&before, t).into_iter().map(|s| s.span));
            spans.sort_by_key(|s| (s.file, s.start));
            spans.dedup();
            let changes: Vec<Change> = spans
                .iter()
                .filter(|sp| prog.sm.snippet(**sp) == old)
                .map(|sp| Change { file: sp.file, start: sp.start as usize, end: sp.end as usize, text: new_name.clone() })
                .collect();
            extra.push(("new_name", Json::str(new_name.clone())));
            extra.push(("sites", changes.len().into()));
            if before.errors() > 0 {
                extra.push(("warning", Json::str(format!("the program had {} error(s) before the rename; references in code that failed to resolve were not renamed", before.errors()))));
            }
            (Some(tname), changes)
        }
    };
    let texts = match apply(prog, changes) {
        Ok(t) => t,
        Err(e) => return refused(opname, target.as_deref(), &e, None),
    };
    finish(path, opname, target.as_deref(), &before, texts, opts, extra)
}

/// Check that `new` is a legal, non-colliding name for target `t`.
fn check_new_name(l: &Loaded, t: Target, new: &str) -> Result<(), String> {
    let prog = &l.prog;
    let item = &prog.modules[t.item.module].items[t.item.index];
    let is_ident = new.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && new.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !is_ident || new == "_" || keyword(new).is_some() {
        return Err(format!("`{}` is not a valid identifier", new));
    }
    let what = if t.variant.is_some() { "variant" } else { item_kind(item) };
    match (item, t.variant) {
        (Item::Fn(_), _) => {
            if !is_snake(new) {
                return Err(format!("a {} name must be snake_case: `{}`", what, new));
            }
        }
        _ => {
            if !is_camel(new) {
                return Err(format!("a {} name must be UpperCamelCase: `{}`", what, new));
            }
            if t.variant.is_none() && ["Int", "Float", "Bool", "Str", "Unit", "Never", "List", "Map", "Option", "Result"].contains(&new) {
                return Err(format!("`{}` is a built-in type", new));
            }
        }
    }
    let old = prog.sm.snippet(def_name_span(l, t));
    if old == new {
        return Err(format!("the {} is already named `{}`", what, new));
    }
    if let (Item::Enum(e), Some(_)) = (item, t.variant) {
        if e.variants.iter().any(|v| v.name.0 == new) {
            return Err(format!("enum `{}` already has a variant `{}`", e.name.0, new));
        }
        return Ok(());
    }
    let home = t.item.module;
    if module_names(prog, home).contains(new) {
        return Err(format!("`{}` is already defined or imported in module `{}`", new, prog.modules[home].dotted()));
    }
    for u in sites(l, t).iter().filter(|s| s.kind == RefKind::Import) {
        if let Some(mid) = prog.modules.iter().position(|m| m.file == u.span.file) {
            if module_names(prog, mid).contains(new) {
                return Err(format!("module `{}` imports `{}` by name and already has a definition or import named `{}`", prog.modules[mid].dotted(), old, new));
            }
        }
    }
    Ok(())
}

/// Diagnostics after an edit that do not match one from before it (by
/// code, file and message; positions shift, so they are not compared).
fn introduced(before: &Loaded, after: &Loaded) -> usize {
    let key = |l: &Loaded, d: &Diag| {
        let file = if (d.span.file as usize) < l.prog.sm.files.len() { l.prog.sm.file(d.span.file).path.clone() } else { String::new() };
        (d.code, file, d.message.clone())
    };
    let mut pool: HashMap<(&str, String, String), usize> = HashMap::new();
    for d in &before.diags {
        *pool.entry(key(before, d)).or_default() += 1;
    }
    let mut n = 0;
    for d in &after.diags {
        match pool.get_mut(&key(after, d)) {
            Some(c) if *c > 0 => *c -= 1,
            _ => n += 1,
        }
    }
    n
}

/// Write `texts` (keyed by file path), refusing paths outside `root`. On a
/// failed write, files already written are restored.
fn write_files(texts: &BTreeMap<String, String>, root: &Option<PathBuf>) -> Result<(), String> {
    if let Some(root) = root {
        for p in texts.keys() {
            let c = Path::new(p).canonicalize().map_err(|e| format!("cannot resolve `{}`: {}", p, e))?;
            if !c.starts_with(root) {
                return Err(format!("refusing to write `{}`: it is outside the server root", p));
            }
        }
    }
    let mut done: Vec<(&String, String)> = vec![];
    for (p, t) in texts {
        let old = std::fs::read_to_string(p).unwrap_or_default();
        if let Err(e) = std::fs::write(p, t) {
            for (q, o) in done {
                let _ = std::fs::write(q, o);
            }
            return Err(format!("cannot write `{}`: {}", p, e));
        }
        done.push((p, old));
    }
    Ok(())
}

fn finish(path: &str, op: &str, target: Option<&str>, before: &Loaded, texts: BTreeMap<u32, String>, opts: &Opts, extra: Vec<(&str, Json)>) -> Report {
    let by_path: BTreeMap<String, String> = texts.into_iter().map(|(f, t)| (before.prog.sm.file(f).path.clone(), t)).collect();
    let overrides: HashMap<String, String> = by_path.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let after = match load(path, &overrides) {
        Ok(l) => l,
        Err(e) => return refused(op, target, &e, None),
    };
    let new = introduced(before, &after);
    let rolled_back = opts.atomic && new > 0;
    if !rolled_back {
        if let Err(e) = write_files(&by_path, &opts.root) {
            return refused(op, target, &e, None);
        }
    }
    let files: Vec<&String> = by_path.keys().collect();
    let mut j = edit_json(op, target);
    j.set("applied", (!rolled_back).into());
    j.set("rolled_back", rolled_back.into());
    j.set("files", Json::strs(&files));
    for (k, v) in extra {
        j.set(k, v);
    }
    j.set("errors", after.errors().into());
    j.set("introduced", new.into());
    j.set("diagnostics", after.diags_json());
    let what = match (op, target) {
        ("add", _) => format!("added {}", j.get("added").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default()),
        ("rename", Some(t)) => format!("renamed {} to {} ({} site(s))", t, j.get("new_name").and_then(|x| x.as_str()).unwrap_or(""), j.get("sites").and_then(|x| x.as_i64()).unwrap_or(0)),
        ("replace", Some(t)) => format!("replaced {}", t),
        ("delete", Some(t)) => format!("deleted {}", t),
        (op, _) => op.to_string(),
    };
    let files_txt = files.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
    let mut human = if rolled_back {
        format!("rolled back: {} would introduce {} new error(s); no file was changed\n", what, new)
    } else {
        format!("{} in {}\n", what, files_txt)
    };
    if let Some(w) = j.get("warning").and_then(|w| w.as_str()) {
        human.push_str(&format!("warning: {}\n", w));
    }
    if after.diags.is_empty() {
        human.push_str("ok: the program checks with no errors\n");
    } else {
        human.push_str(&format!("{} error(s) after the edit ({} new):\n{}", after.errors(), new, after.diags_human()));
    }
    let code = if rolled_back {
        3
    } else if after.errors() > 0 {
        1
    } else {
        0
    };
    Report { json: j, human, code }
}

/// `agl fix F`: apply every machine-applicable fix, re-check, repeat (at most
/// 10 rounds). Fixes are applied from the end of each file backwards; a fix
/// that overlaps (or inserts at the same point as) one already chosen waits
/// for the next round.
pub fn fix(path: &str, dry_run: bool, root: Option<PathBuf>) -> Report {
    const MAX_ROUNDS: usize = 10;
    let mut overrides: HashMap<String, String> = HashMap::new();
    let mut applied = vec![];
    let mut human = String::new();
    let mut rounds = 0;
    let mut original: BTreeMap<String, String> = BTreeMap::new();
    let last = loop {
        let l = match load(path, &overrides) {
            Ok(l) => l,
            Err(e) => return Report::error("fix", e),
        };
        if rounds == MAX_ROUNDS {
            break l;
        }
        let sm = &l.prog.sm;
        // file -> fixes (span, replacement, diag index)
        let mut by_file: BTreeMap<u32, Vec<(Span, &str, usize)>> = BTreeMap::new();
        for (i, d) in l.diags.iter().enumerate() {
            if let Some(f) = &d.fix {
                if (f.span.file as usize) < sm.files.len() && f.span.start <= f.span.end && (f.span.end as usize) <= sm.file(f.span.file).text.len() {
                    by_file.entry(f.span.file).or_default().push((f.span, f.replacement.as_str(), i));
                }
            }
        }
        let mut any = false;
        for (fid, mut fixes) in by_file {
            fixes.sort_by_key(|(sp, _, _)| (std::cmp::Reverse(sp.start), std::cmp::Reverse(sp.end)));
            fixes.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
            let file = sm.file(fid);
            let mut text = file.text.clone();
            let mut floor = u32::MAX;
            for (sp, repl, i) in fixes {
                if sp.end > floor || (sp.start == floor && floor != u32::MAX) || &text[sp.start as usize..sp.end as usize] == repl {
                    continue;
                }
                let d = &l.diags[i];
                let desc = d.fix.as_ref().map(|f| f.description.clone()).unwrap_or_default();
                human.push_str(&format!("round {}: {} {}: {} [{}]\n", rounds + 1, loc_text(sm, sp), d.code, desc, d.message));
                applied.push(Json::obj(vec![
                    ("round", (rounds + 1).into()),
                    ("code", Json::str(d.code)),
                    ("message", Json::str(d.message.clone())),
                    ("description", Json::str(desc)),
                    ("location", loc_json(sm, sp)),
                    ("replacement", Json::str(repl)),
                ]));
                text.replace_range(sp.start as usize..sp.end as usize, repl);
                floor = sp.start;
                any = true;
            }
            original.entry(file.path.clone()).or_insert_with(|| file.text.clone());
            overrides.insert(file.path.clone(), text);
        }
        if !any {
            break l;
        }
        rounds += 1;
    };
    let changed: BTreeMap<String, String> = overrides.into_iter().filter(|(p, t)| original.get(p) != Some(t)).collect();
    if !dry_run {
        if let Err(e) = write_files(&changed, &root) {
            return Report::error("fix", e);
        }
    }
    let files: Vec<&String> = changed.keys().collect();
    let fixable = last.diags.iter().filter(|d| d.fix.is_some()).count();
    let j = Json::obj(vec![
        ("kind", Json::str("fix")),
        ("dry_run", dry_run.into()),
        ("rounds", rounds.into()),
        ("applied", Json::Arr(applied.clone())),
        ("files", Json::strs(&files)),
        ("errors", last.errors().into()),
        ("fixable_remaining", fixable.into()),
        ("remaining", last.diags_json()),
    ]);
    let verb = if dry_run { "would apply" } else { "applied" };
    human.push_str(&format!("{} {} fix(es) in {} round(s)", verb, applied.len(), rounds));
    if !files.is_empty() {
        human.push_str(&format!(" to {}", files.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    human.push('\n');
    if last.diags.is_empty() {
        human.push_str("ok: no errors remain\n");
    } else {
        human.push_str(&format!("{} error(s) remain:\n{}", last.errors(), last.diags_human()));
    }
    Report { json: j, human, code: if last.errors() > 0 { 1 } else { 0 } }
}
