//! `agl mcp`: a Model Context Protocol server on stdio, so coding agents can
//! use the AGL toolchain directly.
//!
//! Transport: JSON-RPC 2.0, one message per line on stdin/stdout. Only
//! protocol messages go to stdout; logs go to stderr. Tools run in process
//! (programs run by `agl_run` / `agl_test` have their output captured).
//! Every path argument is relative to the server root and may not escape it.

use crate::agent;
use crate::edit::{self, Op, Opts};
use crate::index;
use crate::json::Json;
use crate::tools;
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const CARD: &str = include_str!("../docs/LANGUAGE_CARD.md");
/// `agl_run` and `agl_test` give up waiting after this long.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

const INSTRUCTIONS: &str = "Tools for AGL, a statically typed language designed for LLM agents. \
Call agl_card once to learn the language. After every change, call agl_check (or read the \
diagnostics that edit tools return): each diagnostic has a stable code, an exact location and \
often a machine-applicable fix (agl_fix applies them all). Edit by definition name with \
agl_replace_definition / agl_add_definition / agl_delete_definition / agl_rename rather than \
rewriting files. Use agl_sig to read a module's interface and agl_context before editing a \
definition. Paths are relative to the server root.";

struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// Arguments: name, JSON Schema (as JSON text), required.
    args: &'static [(&'static str, &'static str, bool)],
    read_only: bool,
    destructive: bool,
}

const PATH: (&str, &str, bool) = (
    "path",
    r#"{"type":"string","description":"Entry .agl file of the program, relative to the server root (e.g. \"app/main.agl\"). The modules it imports are loaded too."}"#,
    true,
);
const ATOMIC: (&str, &str, bool) = ("atomic", r#"{"type":"boolean","description":"Keep nothing (write no file) if the edit introduces errors. Default false."}"#, false);

const TOOLS: &[Tool] = &[
    Tool {
        name: "agl_check",
        title: "Check an AGL program",
        description: "Parse, resolve and type-check an AGL program: the entry file and every module it imports. Returns the output of `agl check --json`: one JSON object per line, first each diagnostic (stable `code`, `message`, exact `location` with file/line/col and byte offsets, `notes`, and a machine-applicable `fix` or null), then `{\"kind\":\"summary\",\"errors\":N}`. isError is true when the program has errors.",
        args: &[PATH],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_test",
        title: "Run AGL tests",
        description: "Check the program, then run every `test` block in every loaded module. Returns JSON lines like `agl test --json`: one `{\"kind\":\"test\",\"module\",\"name\",\"status\":\"pass\"|\"fail\"}` per test (failures carry a structured `failure` diagnostic; output printed by the test is in `stdout`/`stderr`), then `{\"kind\":\"summary\",\"passed\",\"failed\"}`. On compile errors, returns the diagnostics instead. isError is true on compile errors or failing tests. Stops waiting after 60 s.",
        args: &[PATH],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_run",
        title: "Run an AGL program",
        description: "Check the program, then run `fn main()` of the entry module. Output is captured and returned as one JSON object: `{\"kind\":\"run\",\"status\":\"ok\"|\"panic\"|\"compile_error\"|\"timeout\",\"exit_code\",\"stdout\",\"stderr\",\"truncated\",\"panic\"}`; a runtime failure (failed contract, assert, overflow...) is a structured diagnostic in `panic`, compile errors are in `diagnostics`. Standard input is empty. The program's declared effects really happen (files are written relative to the server root). isError is true unless status is ok. Stops waiting after 60 s.",
        args: &[PATH, ("args", r#"{"type":"array","items":{"type":"string"},"description":"Command-line arguments, returned by env.args()."}"#, false)],
        read_only: false,
        destructive: false,
    },
    Tool {
        name: "agl_sig",
        title: "Module interface",
        description: "Print the interface of a module: module docs, `use` lines, and the docs, signatures (types, effects, contracts) and type definitions of its public items, without function bodies. Much smaller than the source: read this to use a module. `target` is an .agl file relative to the root, or a standard module such as `std.list` (std modules: io, list, str, int, float, map, fs, time, rand, env, debug).",
        args: &[
            ("target", r#"{"type":"string","description":"An .agl file relative to the server root, or `std.NAME`."}"#, true),
            ("all", r#"{"type":"boolean","description":"Include private items too. Default false."}"#, false),
        ],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_context",
        title: "Context pack for one definition",
        description: "A minimal, self-contained context pack for editing one definition: its full source with docs, the signatures of everything it references (user definitions and std functions), and the definitions that use it. `name` is a definition of the entry module, or qualified as `a.b.name`. The program must check without errors.",
        args: &[PATH, ("name", r#"{"type":"string","description":"Definition name: `name` in the entry module, or `a.b.name`."}"#, true)],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_users",
        title: "Find references",
        description: "Every reference to a definition across the whole program: calls and uses as values, qualified `mod.item` uses, type names in signatures and bodies, record literals, variant constructors and patterns, and `use a.b.{x}` lists. Returns `{\"kind\":\"users\",\"target\",\"definition\",\"count\",\"references\":[{\"location\":{file,line,col,...},\"kind\":\"import\"|\"type\"|\"value\"|\"variant\",\"module\",\"in\"}]}` where `in` is the enclosing definition (null in `use` lists). `name` may also be `Enum.Variant` (or `a.b.Enum.Variant`) to find the uses of one variant.",
        args: &[PATH, ("name", r#"{"type":"string","description":"`name`, `a.b.name`, `Enum.Variant` or `a.b.Enum.Variant`."}"#, true)],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_effects",
        title: "Effects of a function",
        description: "The effects a function declares (`with io + fs`) and the transitive set declared by everything it can reach: functions it calls or uses as values, followed through the whole program, and the standard library functions they use. Returns `{\"kind\":\"effects\",\"function\",\"declared\",\"transitive\",\"undeclared\",\"pure\",\"sources\":[{\"effect\",\"from\":[definitions that declare it]}]}`. `pure: true` confirms that neither the function nor anything it reaches has an effect.",
        args: &[PATH, ("name", r#"{"type":"string","description":"Function name: `name` in the entry module, or `a.b.name`."}"#, true)],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_explain",
        title: "Explain a diagnostic code",
        description: "Explain a diagnostic code such as E0401 or R0201: what it means, an example, and how to fix it.",
        args: &[("code", r#"{"type":"string","description":"A diagnostic code, e.g. \"E0401\"."}"#, true)],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_card",
        title: "AGL language card",
        description: "The AGL language card: the whole language (syntax, types, effects, contracts, rules the checker enforces, standard library) in about 1,500 tokens. Read it before writing or editing AGL.",
        args: &[],
        read_only: true,
        destructive: false,
    },
    Tool {
        name: "agl_fix",
        title: "Apply machine-applicable fixes",
        description: "Apply every machine-applicable `fix` from the program's diagnostics, re-check, and repeat until no fixable diagnostic remains (at most 10 rounds). Fixes are applied from the end of each file backwards; conflicting fixes wait for the next round. Returns `{\"kind\":\"fix\",\"dry_run\",\"rounds\",\"applied\":[{round,code,message,description,location,replacement}],\"files\",\"errors\",\"remaining\":[diagnostics]}`. With dry_run=true nothing is written. isError is true only if the program could not be loaded or written.",
        args: &[PATH, ("dry_run", r#"{"type":"boolean","description":"Report what would be applied without writing any file. Default false."}"#, false)],
        read_only: false,
        destructive: true,
    },
    Tool {
        name: "agl_replace_definition",
        title: "Replace a definition",
        description: "Replace one top-level definition (function, record type or enum), including its `///` doc comment, with new source. `source` must parse as exactly one definition with the same name (to rename, use agl_rename); it may start with `///` docs. All text outside the definition is preserved byte for byte. The whole program is then re-checked. Returns `{\"kind\":\"edit\",\"op\",\"target\",\"applied\",\"rolled_back\",\"files\",\"errors\",\"introduced\",\"diagnostics\"}` (`introduced` counts errors the edit added). With atomic=true the edit is not kept if it introduces errors. isError is true when the edit was refused or rolled back; an applied edit that leaves errors is not an error (read `diagnostics`).",
        args: &[
            PATH,
            ("name", r#"{"type":"string","description":"Definition to replace: `name` in the entry module, or `a.b.name`."}"#, true),
            ("source", r#"{"type":"string","description":"The complete new definition, optionally preceded by `///` doc lines. No `module` or `use` lines."}"#, true),
            ATOMIC,
        ],
        read_only: false,
        destructive: true,
    },
    Tool {
        name: "agl_add_definition",
        title: "Add definitions",
        description: "Add one or more top-level definitions (functions, types, enums, tests) to a module: right after the definition named `after`, or at the end of `module` (default: the entry module). `source` may include `///` docs and must not contain `module` or `use` lines; new names must not collide with existing definitions or imports. Text elsewhere is preserved byte for byte. The program is re-checked; returns the same report as agl_replace_definition, plus `module` and `added`. isError is true when the edit was refused or rolled back.",
        args: &[
            PATH,
            ("source", r#"{"type":"string","description":"One or more complete definitions, each optionally preceded by `///` doc lines."}"#, true),
            ("after", r#"{"type":"string","description":"Insert right after this definition (`name` or `a.b.name`)."}"#, false),
            ("module", r#"{"type":"string","description":"Dotted path of the module to add to (e.g. `app.billing`); it must be part of the loaded program. Default: the entry module, or the module of `after`."}"#, false),
            ATOMIC,
        ],
        read_only: false,
        destructive: false,
    },
    Tool {
        name: "agl_delete_definition",
        title: "Delete a definition",
        description: "Delete a top-level definition and its `///` doc comment (and the blank line that separated it). The program is re-checked: references that remain show up as diagnostics (find them first with agl_users). Returns the same report as agl_replace_definition. isError is true when the edit was refused or rolled back.",
        args: &[PATH, ("name", r#"{"type":"string","description":"Definition to delete: `name` or `a.b.name`."}"#, true), ATOMIC],
        read_only: false,
        destructive: true,
    },
    Tool {
        name: "agl_rename",
        title: "Rename a definition everywhere",
        description: "Rename a function, record type, enum or enum variant, and update every reference across the program: calls, qualified `mod.item` uses, `use a.b.{x}` lists, type names, record literals, variant constructors and patterns. Refuses a new name that breaks the naming rules (snake_case functions, UpperCamelCase types and variants), is a keyword or built-in type, or collides with an existing definition or import. Only the name tokens change; everything else is preserved byte for byte. Returns the edit report with `new_name` and `sites`. isError is true when the rename was refused or rolled back.",
        args: &[
            PATH,
            ("name", r#"{"type":"string","description":"Current name: `name`, `a.b.name`, `Enum.Variant` or `a.b.Enum.Variant`."}"#, true),
            ("new_name", r#"{"type":"string","description":"The new bare name (not qualified)."}"#, true),
            ATOMIC,
        ],
        read_only: false,
        destructive: true,
    },
];

fn tool_json(t: &Tool) -> Json {
    let props = t.args.iter().map(|(n, sch, _)| (n.to_string(), Json::parse(sch).unwrap_or_else(|e| panic!("bad schema for {}.{}: {}", t.name, n, e)))).collect();
    let required = Json::strs(t.args.iter().filter(|a| a.2).map(|a| a.0));
    let schema = Json::obj(vec![
        ("type", Json::str("object")),
        ("properties", Json::Obj(props)),
        ("required", required),
        ("additionalProperties", false.into()),
    ]);
    Json::obj(vec![
        ("name", Json::str(t.name)),
        ("title", Json::str(t.title)),
        ("description", Json::str(t.description)),
        ("inputSchema", schema),
        (
            "annotations",
            Json::obj(vec![
                ("title", Json::str(t.title)),
                ("readOnlyHint", t.read_only.into()),
                ("destructiveHint", t.destructive.into()),
                ("idempotentHint", (t.read_only || t.name == "agl_fix").into()),
                ("openWorldHint", (t.name == "agl_run").into()),
            ]),
        ),
    ])
}

pub fn tools_list() -> Json {
    Json::obj(vec![("tools", Json::Arr(TOOLS.iter().map(tool_json).collect()))])
}

pub struct Server {
    /// Canonical root directory; also the process working directory.
    root: PathBuf,
}

type RpcError = (i64, String);

fn response(id: Json, result: Result<Json, RpcError>) -> Json {
    match result {
        Ok(r) => Json::obj(vec![("jsonrpc", Json::str("2.0")), ("id", id), ("result", r)]),
        Err((code, message)) => Json::obj(vec![
            ("jsonrpc", Json::str("2.0")),
            ("id", id),
            ("error", Json::obj(vec![("code", code.into()), ("message", Json::str(message))])),
        ]),
    }
}

/// Run `f` on a fresh thread with a large stack (the interpreter recurses),
/// waiting at most `RUN_TIMEOUT`. A program that never finishes keeps its
/// thread, but the server stays responsive.
fn isolated<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| format!("cannot start the interpreter thread: {}", e))?;
    match rx.recv_timeout(RUN_TIMEOUT) {
        Ok(v) => Ok(v),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!("timed out after {} s (the program may not terminate)", RUN_TIMEOUT.as_secs())),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("internal error: the interpreter crashed".into()),
    }
}

fn arg_str(args: &Json, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(_) => Err(format!("argument `{}` must be a string", key)),
        None => Err(format!("missing required argument `{}`", key)),
    }
}

fn opt_str(args: &Json, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("argument `{}` must be a string", key)),
    }
}

fn opt_bool(args: &Json, key: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("argument `{}` must be a boolean", key)),
    }
}

fn opt_strs(args: &Json, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Json::Null) => Ok(vec![]),
        Some(Json::Arr(a)) => a.iter().map(|x| x.as_str().map(String::from).ok_or_else(|| format!("argument `{}` must be an array of strings", key))).collect(),
        Some(_) => Err(format!("argument `{}` must be an array of strings", key)),
    }
}

fn report(r: agent::Report) -> (String, bool) {
    let failed = r.code != 0;
    (r.json.to_string(), failed)
}

fn edit_report(r: agent::Report) -> (String, bool) {
    let applied = r.json.get("applied").and_then(|a| a.as_bool()).unwrap_or(false);
    (r.json.to_string(), !applied)
}

impl Server {
    pub fn new(root: PathBuf) -> Server {
        Server { root }
    }

    /// Resolve a client path: relative to the root (absolute paths must lie
    /// inside it), existing, and not escaping the root through `..` or
    /// symlinks. Returns the path relative to the root (the working dir).
    fn path(&self, p: &str) -> Result<String, String> {
        let given = Path::new(p);
        let joined = if given.is_absolute() { given.to_path_buf() } else { self.root.join(given) };
        let canon = joined.canonicalize().map_err(|e| format!("cannot open `{}`: {}", p, e))?;
        let rel = canon.strip_prefix(&self.root).map_err(|_| format!("path `{}` is outside the server root `{}`", p, self.root.display()))?;
        if rel.as_os_str().is_empty() {
            return Err(format!("`{}` is a directory; give an .agl file", p));
        }
        Ok(rel.to_string_lossy().into_owned())
    }

    fn opts(&self, args: &Json) -> Result<Opts, String> {
        Ok(Opts { atomic: opt_bool(args, "atomic")?, root: Some(self.root.clone()) })
    }

    /// Run one tool. `Err` is a usage error reported as a tool error.
    fn dispatch(&self, name: &str, args: &Json) -> Result<(String, bool), String> {
        let path = || self.path(&arg_str(args, "path")?);
        Ok(match name {
            "agl_check" => {
                let (lines, code) = agent::check_lines(&path()?);
                (lines.join("\n"), code != 0)
            }
            "agl_test" => {
                let p = path()?;
                let (lines, code) = isolated(move || agent::test_lines(&p))?;
                (lines.join("\n"), code != 0)
            }
            "agl_run" => {
                let p = path()?;
                let argv = opt_strs(args, "args")?;
                match isolated(move || {
                    let (j, code) = agent::run_captured(&p, argv);
                    (j.to_string(), code)
                }) {
                    Ok((text, code)) => (text, code != 0),
                    Err(e) => {
                        let j = Json::obj(vec![("kind", Json::str("run")), ("status", Json::str("timeout")), ("exit_code", Json::Null), ("error", Json::str(e))]);
                        (j.to_string(), true)
                    }
                }
            }
            "agl_sig" => {
                let target = arg_str(args, "target")?;
                let all = opt_bool(args, "all")?;
                if let Some(m) = target.strip_prefix("std.") {
                    match tools::sig_std(m) {
                        Some(s) => (s, false),
                        None => return Err(format!("unknown standard module `{}`", target)),
                    }
                } else {
                    let p = self.path(&target)?;
                    match agent::load(&p, &Default::default()) {
                        Err(e) => return Err(e),
                        Ok(l) if !l.diags.is_empty() => (agent::check_lines(&p).0.join("\n"), true),
                        Ok(l) => (tools::sig_module(&l.prog, l.prog.entry, all), false),
                    }
                }
            }
            "agl_context" => {
                let p = path()?;
                let n = arg_str(args, "name")?;
                match agent::load(&p, &Default::default()) {
                    Err(e) => return Err(e),
                    Ok(l) if !l.diags.is_empty() => (agent::check_lines(&p).0.join("\n"), true),
                    Ok(l) => match tools::find_item(&l.prog, l.prog.entry, &n) {
                        Some(r) => (tools::context(&l.prog, &l.ck, r), false),
                        None => return Err(agent::not_found(&l.prog, &n)),
                    },
                }
            }
            "agl_users" => report(index::users(&path()?, &arg_str(args, "name")?)),
            "agl_effects" => report(index::effects(&path()?, &arg_str(args, "name")?)),
            "agl_explain" => {
                let code = arg_str(args, "code")?;
                match crate::errors::explain(code.trim()) {
                    Some(t) => (t.to_string(), false),
                    None => return Err(format!("unknown diagnostic code `{}`", code)),
                }
            }
            "agl_card" => (CARD.to_string(), false),
            "agl_fix" => {
                let r = edit::fix(&path()?, opt_bool(args, "dry_run")?, Some(self.root.clone()));
                let failed = r.json.get("error").is_some();
                (r.json.to_string(), failed)
            }
            "agl_replace_definition" => {
                let op = Op::Replace { name: arg_str(args, "name")?, source: arg_str(args, "source")? };
                edit_report(edit::run(&path()?, op, &self.opts(args)?))
            }
            "agl_add_definition" => {
                let op = Op::Add { source: arg_str(args, "source")?, after: opt_str(args, "after")?, module: opt_str(args, "module")? };
                edit_report(edit::run(&path()?, op, &self.opts(args)?))
            }
            "agl_delete_definition" => {
                let op = Op::Delete { name: arg_str(args, "name")? };
                edit_report(edit::run(&path()?, op, &self.opts(args)?))
            }
            "agl_rename" => {
                let op = Op::Rename { name: arg_str(args, "name")?, new_name: arg_str(args, "new_name")? };
                edit_report(edit::run(&path()?, op, &self.opts(args)?))
            }
            _ => return Err(format!("unknown tool `{}`", name)),
        })
    }

    fn call_tool(&self, params: &Json) -> Result<Json, RpcError> {
        let name = params.get("name").and_then(|n| n.as_str()).ok_or((-32602, "invalid params: missing tool `name`".to_string()))?;
        if !TOOLS.iter().any(|t| t.name == name) {
            return Err((-32602, format!("unknown tool: {}", name)));
        }
        let args = match params.get("arguments") {
            None | Some(Json::Null) => Json::Obj(vec![]),
            Some(a @ Json::Obj(_)) => a.clone(),
            Some(_) => return Err((-32602, "invalid params: `arguments` must be an object".into())),
        };
        eprintln!("agl mcp: tools/call {}", name);
        let (text, is_error) = match catch_unwind(AssertUnwindSafe(|| self.dispatch(name, &args))) {
            Ok(Ok(r)) => r,
            Ok(Err(msg)) => (format!("error: {}", msg), true),
            Err(_) => ("internal error: the tool panicked (see the server's stderr)".to_string(), true),
        };
        Ok(Json::obj(vec![
            ("content", Json::Arr(vec![Json::obj(vec![("type", Json::str("text")), ("text", Json::str(text))])])),
            ("isError", is_error.into()),
        ]))
    }

    fn initialize(&self, _params: &Json) -> Json {
        Json::obj(vec![
            ("protocolVersion", Json::str(PROTOCOL_VERSION)),
            ("capabilities", Json::obj(vec![("tools", Json::obj::<&str>(vec![]))])),
            (
                "serverInfo",
                Json::obj(vec![("name", Json::str("agl")), ("title", Json::str("AGL toolchain")), ("version", Json::str(env!("CARGO_PKG_VERSION")))]),
            ),
            ("instructions", Json::str(INSTRUCTIONS)),
        ])
    }

    /// Handle one incoming message; `None` for notifications and responses.
    pub fn handle(&self, msg: &Json) -> Option<Json> {
        if !matches!(msg, Json::Obj(_)) {
            return Some(response(Json::Null, Err((-32600, "invalid request: expected a JSON-RPC object (batches are not supported)".into()))));
        }
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(|m| m.as_str()) else {
            if msg.get("result").is_some() || msg.get("error").is_some() {
                return None; // a response to a request we never sent
            }
            return Some(response(id.unwrap_or(Json::Null), Err((-32600, "invalid request: missing `method`".into()))));
        };
        let Some(id) = id else {
            // Notifications (`notifications/initialized`, `notifications/cancelled`, ...) need no answer.
            return None;
        };
        let params = msg.get("params").cloned().unwrap_or(Json::Obj(vec![]));
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(Json::Obj(vec![])),
            "tools/list" => Ok(tools_list()),
            "tools/call" => self.call_tool(&params),
            _ => Err((-32601, format!("method not found: {}", method))),
        };
        Some(response(id, result))
    }

    pub fn handle_line(&self, line: &str) -> Option<Json> {
        match Json::parse(line) {
            Ok(msg) => self.handle(&msg),
            Err(e) => Some(response(Json::Null, Err((-32700, format!("parse error: {}", e))))),
        }
    }
}

/// `agl mcp [--root DIR]`: serve until stdin closes.
pub fn serve(root: Option<&str>) -> i32 {
    if let Some(r) = root {
        if let Err(e) = std::env::set_current_dir(r) {
            eprintln!("agl mcp: cannot use root `{}`: {}", r, e);
            return 1;
        }
    }
    let root = match std::env::current_dir().and_then(|p| p.canonicalize()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("agl mcp: cannot resolve the root directory: {}", e);
            return 1;
        }
    };
    eprintln!("agl mcp: serving {} over stdio (protocol {})", root.display(), PROTOCOL_VERSION);
    let server = Server::new(root);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = server.handle_line(&line) {
            let mut out = stdout.lock();
            if writeln!(out, "{}", resp).and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
    0
}
