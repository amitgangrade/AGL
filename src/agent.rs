//! Shared plumbing for the agent-facing commands (`users`, `effects`, `edit`,
//! `rename`, `fix`, `hash`, `mcp`): loading and checking a program in
//! process, rendering reports as one JSON object or as text, and the CLI
//! front end for those commands.

use crate::ast::Item;
use crate::checker::{self, Checked, ItemRef};
use crate::diag::{json_str, render_human, render_json, Diag, Severity, SourceMap, Span};
use crate::json::Json;
use crate::loader::{self, Program};
use crate::{edit, index, interp, mcp, sink};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// A loaded (and, when it parsed, checked) program.
pub struct Loaded {
    pub prog: Program,
    pub ck: Checked,
    /// False when syntax or module errors stopped the checker from running.
    pub checked: bool,
    /// Every diagnostic, sorted by position and de-duplicated.
    pub diags: Vec<Diag>,
}

impl Loaded {
    pub fn errors(&self) -> usize {
        self.diags.iter().filter(|d| d.severity == Severity::Error).count()
    }

    pub fn diags_json(&self) -> Json {
        Json::Arr(self.diags.iter().map(|d| diag_json(d, &self.prog.sm)).collect())
    }

    pub fn diags_human(&self) -> String {
        self.diags.iter().map(|d| render_human(d, &self.prog.sm)).collect::<Vec<_>>().join("\n")
    }
}

/// Load `path` (files named in `overrides` are read from the map), then run
/// the checker if everything parsed. Fails only when the entry is unreadable.
pub fn load(path: &str, overrides: &HashMap<String, String>) -> Result<Loaded, String> {
    let (prog, mut diags) = loader::load_with(Path::new(path), overrides)?;
    let checked = diags.is_empty();
    let ck = if checked {
        let (ck, d) = checker::check(&prog);
        diags.extend(d);
        ck
    } else {
        Checked::default()
    };
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
    Ok(Loaded { prog, ck, checked, diags })
}

/// A diagnostic as a JSON value (the same shape as `agl check --json`).
pub fn diag_json(d: &Diag, sm: &SourceMap) -> Json {
    Json::parse(&render_json(d, sm)).unwrap_or(Json::Null)
}

/// A span as `{file, line, col, end_line, end_col, start_offset, end_offset}`.
pub fn loc_json(sm: &SourceMap, sp: Span) -> Json {
    if sp.file as usize >= sm.files.len() {
        return Json::Null;
    }
    let f = sm.file(sp.file);
    let (l, c) = f.line_col(sp.start);
    let (el, ec) = f.line_col(sp.end);
    Json::obj(vec![
        ("file", Json::str(f.path.clone())),
        ("line", l.into()),
        ("col", c.into()),
        ("end_line", el.into()),
        ("end_col", ec.into()),
        ("start_offset", sp.start.into()),
        ("end_offset", sp.end.into()),
    ])
}

/// `path:line:col` for humans.
pub fn loc_text(sm: &SourceMap, sp: Span) -> String {
    if sp.file as usize >= sm.files.len() {
        return "<builtin>".into();
    }
    let f = sm.file(sp.file);
    let (l, c) = f.line_col(sp.start);
    format!("{}:{}:{}", f.path, l, c)
}

/// The result of an agent-facing command: one JSON object (printed with
/// `--json` and returned by the MCP server), a human rendering, and the
/// process exit code.
pub struct Report {
    pub json: Json,
    pub human: String,
    pub code: i32,
}

impl Report {
    /// A failure that happened before anything was done.
    pub fn error(kind: &str, message: impl Into<String>) -> Report {
        let message = message.into();
        Report {
            json: Json::obj(vec![("kind", Json::str(kind)), ("error", Json::str(message.clone()))]),
            human: format!("error: {}\n", message),
            code: 1,
        }
    }

    /// Program could not be analysed because of earlier errors.
    pub fn blocked(kind: &str, l: &Loaded, message: &str) -> Report {
        Report {
            json: Json::obj(vec![
                ("kind", Json::str(kind)),
                ("error", Json::str(message)),
                ("errors", l.errors().into()),
                ("diagnostics", l.diags_json()),
            ]),
            human: format!("error: {}\n{}", message, l.diags_human()),
            code: 1,
        }
    }
}

/// A top-level item, or one variant of an enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub item: ItemRef,
    pub variant: Option<usize>,
}

/// An item of the entry module, an item it imports with `use a.b.{name}`,
/// or a qualified `a.b.name`.
fn find_item(prog: &Program, name: &str) -> Option<ItemRef> {
    if let Some(r) = crate::tools::find_item(prog, prog.entry, name) {
        return Some(r);
    }
    prog.modules[prog.entry].uses.iter().find_map(|u| {
        u.items.as_ref()?.iter().find(|n| n.0 == name)?;
        let m = u.path.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(".");
        crate::tools::find_item(prog, *prog.by_name.get(&m)?, name)
    })
}

/// Resolve `name`, `a.b.name`, `Enum.Variant` or `a.b.Enum.Variant`.
pub fn find_target(prog: &Program, name: &str) -> Option<Target> {
    if let Some(r) = find_item(prog, name) {
        return Some(Target { item: r, variant: None });
    }
    let (prefix, last) = name.rsplit_once('.')?;
    let r = find_item(prog, prefix)?;
    match &prog.modules[r.module].items[r.index] {
        Item::Enum(e) => e.variants.iter().position(|v| v.name.0 == last).map(|i| Target { item: r, variant: Some(i) }),
        _ => None,
    }
}

/// Explain why `name` did not resolve, with a suggestion when one is close.
pub fn not_found(prog: &Program, name: &str) -> String {
    let (mid, short) = match name.rsplit_once('.') {
        Some((m, n)) if prog.by_name.contains_key(m) => (prog.by_name[m], n),
        Some(_) => {
            let mods: Vec<String> = prog.modules.iter().map(|m| m.dotted()).collect();
            return format!("no definition `{}` in the program (loaded modules: {})", name, mods.join(", "));
        }
        None => (prog.entry, name),
    };
    let m = &prog.modules[mid];
    let mut msg = format!("no definition `{}` in module `{}`", short, m.dotted());
    if let Some(s) = crate::diag::suggest(short, m.items.iter().filter_map(|it| it.name())) {
        msg.push_str(&format!("; did you mean `{}`?", s));
    }
    msg
}

/// Qualified display name of a target: `mod.item` or `mod.Enum.Variant`.
pub fn target_name(prog: &Program, t: Target) -> String {
    let q = crate::tools::qualified(prog, t.item);
    match (t.variant, &prog.modules[t.item.module].items[t.item.index]) {
        (Some(i), Item::Enum(e)) => format!("{}.{}", q, e.variants[i].name.0),
        _ => q,
    }
}

// ----------------------------------------------------------------------
// In-process check / test / run (for the MCP server). Output matches the
// CLI's `--json` mode; program output is captured instead of printed.
// ----------------------------------------------------------------------

fn diag_lines(l: &Loaded) -> Vec<String> {
    let mut lines: Vec<String> = l.diags.iter().map(|d| render_json(d, &l.prog.sm)).collect();
    lines.push(format!("{{\"kind\":\"summary\",\"errors\":{}}}", l.diags.len()));
    lines
}

fn load_error_line(e: &str) -> String {
    format!("{{\"kind\":\"error\",\"message\":{}}}", json_str(e))
}

/// `agl check --json`, as lines. Returns the lines and the exit code.
pub fn check_lines(path: &str) -> (Vec<String>, i32) {
    match load(path, &HashMap::new()) {
        Err(e) => (vec![load_error_line(&e)], 1),
        Ok(l) => (diag_lines(&l), if l.diags.is_empty() { 0 } else { 1 }),
    }
}

/// `agl test --json`, as lines, with each test's output captured into a
/// `stdout` / `stderr` field (present only when non-empty).
pub fn test_lines(path: &str) -> (Vec<String>, i32) {
    let l = match load(path, &HashMap::new()) {
        Err(e) => return (vec![load_error_line(&e)], 1),
        Ok(l) if !l.diags.is_empty() => return (diag_lines(&l), 1),
        Ok(l) => l,
    };
    let (prog, ck) = (&l.prog, &l.ck);
    let mut it = interp::Interp::new(prog, ck, vec![]);
    let mut lines = vec![];
    let (mut pass, mut fail) = (0, 0);
    for m in &prog.modules {
        for item in &m.items {
            if let Item::Test(t) = item {
                sink::begin();
                let res = it.run_test(t);
                let out = sink::end();
                let mut obj = Json::obj(vec![
                    ("kind", Json::str("test")),
                    ("module", Json::str(m.dotted())),
                    ("name", Json::str(t.name.clone())),
                    ("status", Json::str(if res.is_ok() { "pass" } else { "fail" })),
                ]);
                match res {
                    Ok(()) => pass += 1,
                    Err(p) => {
                        fail += 1;
                        obj.set("failure", diag_json(&p.to_diag(prog), &prog.sm));
                    }
                }
                if !out.stdout.is_empty() {
                    obj.set("stdout", Json::str(out.stdout));
                }
                if !out.stderr.is_empty() {
                    obj.set("stderr", Json::str(out.stderr));
                }
                lines.push(obj.to_string());
            }
        }
    }
    lines.push(format!("{{\"kind\":\"summary\",\"passed\":{},\"failed\":{}}}", pass, fail));
    (lines, if fail > 0 { 2 } else { 0 })
}

/// Check, then run `main` with output captured. Returns one JSON object:
/// `{"kind":"run","status":"ok"|"panic"|"compile_error","exit_code",...}`.
pub fn run_captured(path: &str, args: Vec<String>) -> (Json, i32) {
    let l = match load(path, &HashMap::new()) {
        Ok(l) => l,
        Err(e) => return (Json::obj(vec![("kind", Json::str("run")), ("status", Json::str("error")), ("exit_code", 1i64.into()), ("error", Json::str(e))]), 1),
    };
    if !l.diags.is_empty() {
        let j = Json::obj(vec![
            ("kind", Json::str("run")),
            ("status", Json::str("compile_error")),
            ("exit_code", 1i64.into()),
            ("errors", l.errors().into()),
            ("diagnostics", l.diags_json()),
        ]);
        return (j, 1);
    }
    let (prog, ck) = (&l.prog, &l.ck);
    let entry = prog.entry;
    let main = prog.modules[entry].items.iter().position(|it| matches!(it, Item::Fn(f) if f.name.0 == "main" && f.params.is_empty()));
    let Some(ii) = main else {
        let sp = prog.modules[entry].name.first().map(|n| n.1).unwrap_or_default();
        let d = Diag::error("E0601", sp, "the entry module has no `fn main() -> Unit`");
        let j = Json::obj(vec![
            ("kind", Json::str("run")),
            ("status", Json::str("compile_error")),
            ("exit_code", 1i64.into()),
            ("errors", 1i64.into()),
            ("diagnostics", Json::Arr(vec![diag_json(&d, &prog.sm)])),
        ]);
        return (j, 1);
    };
    let mut it = interp::Interp::new(prog, ck, args);
    sink::begin();
    let res = it.run_fn(ItemRef { module: entry, index: ii });
    let out = sink::end();
    let (status, code, panic) = match res {
        Ok(_) => ("ok", 0, Json::Null),
        Err(p) => {
            let mut d = diag_json(&p.to_diag(prog), &prog.sm);
            d.set("kind", Json::str("panic"));
            ("panic", 2, d)
        }
    };
    let j = Json::obj(vec![
        ("kind", Json::str("run")),
        ("status", Json::str(status)),
        ("exit_code", (code as i64).into()),
        ("stdout", Json::str(out.stdout)),
        ("stderr", Json::str(out.stderr)),
        ("truncated", out.truncated.into()),
        ("panic", panic),
    ]);
    (j, code)
}

// ----------------------------------------------------------------------
// CLI front end for the agent-facing commands.
// ----------------------------------------------------------------------

const VALUE_OPTS: &[&str] = &["with", "after", "module", "root"];

struct Args {
    pos: Vec<String>,
    flags: HashSet<String>,
    opts: HashMap<String, String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args { pos: vec![], flags: HashSet::new(), opts: HashMap::new() };
    let mut i = 0;
    while i < args.len() {
        let s = &args[i];
        if let Some(name) = s.strip_prefix("--") {
            if let Some((k, v)) = name.split_once('=') {
                a.opts.insert(k.to_string(), v.to_string());
            } else if VALUE_OPTS.contains(&name) {
                let v = args.get(i + 1).ok_or_else(|| format!("`--{}` needs a value", name))?;
                a.opts.insert(name.to_string(), v.clone());
                i += 1;
            } else {
                a.flags.insert(name.to_string());
            }
        } else {
            a.pos.push(s.clone());
        }
        i += 1;
    }
    Ok(a)
}

fn read_source(spec: Option<&String>) -> Result<String, String> {
    match spec.map(|s| s.as_str()) {
        None => Err("missing `--with FILE` (use `--with -` to read the source from stdin)".into()),
        Some("-") => {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| format!("cannot read stdin: {}", e))?;
            Ok(s)
        }
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("cannot read `{}`: {}", p, e)),
    }
}

pub const USAGE: &str = "agent commands:
  agl users   <file.agl> <name> [--json]         every reference to a definition
  agl effects <file.agl> <fn> [--json]           declared and transitive effects of a function
  agl edit replace <file.agl> <name> --with SRC  replace a definition (and its docs)
  agl edit add <file.agl> --with SRC [--after NAME] [--module a.b]
  agl edit delete <file.agl> <name>              delete a definition (and its docs)
  agl rename  <file.agl> <name> <new_name>       rename a definition and every reference
  agl fix     <file.agl> [--dry-run] [--json]    apply machine-applicable fixes until none remain
  agl hash    <file.agl> [--json]                interface and definition hashes
  agl mcp     [--root DIR]                       Model Context Protocol server on stdio
Edits take --atomic (keep nothing if the edit adds errors) and --json.
SRC is a file, or `-` for stdin. NAME is `name`, `a.b.name` or `Enum.Variant`.
Edit exit codes: 0 applied and clean, 1 applied with errors, 3 refused or rolled back.";

/// Entry point for the agent-facing subcommands. `args` is the full
/// argument list (the subcommand first).
pub fn cli(args: &[String]) -> i32 {
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}\n\n{}", e, USAGE);
            return 1;
        }
    };
    let json = a.flags.contains("json");
    let atomic = a.flags.contains("atomic");
    let p = |i: usize| a.pos.get(i).map(|s| s.as_str());
    let report = match (p(0), p(1)) {
        (Some("users"), Some(f)) => match p(2) {
            Some(n) => index::users(f, n),
            None => return usage("agl users <file.agl> <name>"),
        },
        (Some("effects"), Some(f)) => match p(2) {
            Some(n) => index::effects(f, n),
            None => return usage("agl effects <file.agl> <function>"),
        },
        (Some("hash"), Some(f)) => index::hash(f),
        (Some("fix"), Some(f)) => edit::fix(f, a.flags.contains("dry-run"), None),
        (Some("rename"), Some(f)) => match (p(2), p(3)) {
            (Some(n), Some(new)) => edit::run(f, edit::Op::Rename { name: n.into(), new_name: new.into() }, &edit::Opts { atomic, root: None }),
            _ => return usage("agl rename <file.agl> <name> <new_name>"),
        },
        (Some("edit"), Some(sub)) => {
            let Some(f) = p(2) else { return usage("agl edit replace|add|delete <file.agl> ...") };
            let op = match sub {
                "replace" => {
                    let Some(n) = p(3) else { return usage("agl edit replace <file.agl> <name> --with FILE") };
                    match read_source(a.opts.get("with")) {
                        Ok(source) => edit::Op::Replace { name: n.into(), source },
                        Err(e) => return usage(&e),
                    }
                }
                "add" => match read_source(a.opts.get("with")) {
                    Ok(source) => edit::Op::Add { source, after: a.opts.get("after").cloned(), module: a.opts.get("module").cloned() },
                    Err(e) => return usage(&e),
                },
                "delete" => {
                    let Some(n) = p(3) else { return usage("agl edit delete <file.agl> <name>") };
                    edit::Op::Delete { name: n.into() }
                }
                _ => return usage("agl edit replace|add|delete <file.agl> ..."),
            };
            edit::run(f, op, &edit::Opts { atomic, root: None })
        }
        (Some("mcp"), _) => return mcp::serve(a.opts.get("root").map(|s| s.as_str())),
        _ => return usage("missing or unknown arguments"),
    };
    if json {
        println!("{}", report.json);
    } else {
        print!("{}", report.human);
        if !report.human.ends_with('\n') && !report.human.is_empty() {
            println!();
        }
    }
    report.code
}

fn usage(msg: &str) -> i32 {
    eprintln!("usage: {}\n\n{}", msg, USAGE);
    1
}
