//! `agl` - reference toolchain for the AGL programming language.

// Several AST fields (spans, field docs) are kept for tooling not yet written.
#![allow(dead_code)]

mod agent;
mod ast;
mod checker;
mod diag;
mod edit;
mod errors;
mod index;
mod interp;
mod json;
mod lexer;
mod loader;
mod mcp;
mod parser;
mod sink;
mod std_lib;
mod tools;

use checker::{Checked, ItemRef};
use diag::{render_human, render_json, Diag};
use loader::Program;
use std::path::Path;
use std::sync::OnceLock;

/// Global flags that change checking: `--relax=...` rule ablations and
/// `--no-fixes`. Set once in `real_main`, read by `compile`/`print_diags`.
static RELAX: OnceLock<checker::Options> = OnceLock::new();
static NO_FIXES: OnceLock<bool> = OnceLock::new();

const CARD: &str = include_str!("../docs/LANGUAGE_CARD.md");

const USAGE: &str = "agl - toolchain for the AGL language

USAGE:
  agl check   <file.agl> [--json]        type-check a program and its imports
  agl run     <file.agl> [--json] [-- args...]   check, then run `main`
  agl test    <file.agl> [--json]        run every `test` block in the program
  agl sig     <file.agl | std.MODULE> [--all]    print a module's interface
  agl context <file.agl> <function>      print a context pack for editing one item
  agl explain <CODE>                     explain a diagnostic code (e.g. E0401)
  agl card                               print the compact language reference
  agl users | effects | edit | rename | fix | hash | mcp   agent tooling (`agl help-agent`)

--json prints one JSON object per line (diagnostics, test results, summary).
Evaluation flags (check, run, test): --relax=labels,methods,shadowing,naming,effects
switches the named rules off; --no-fixes omits suggested fixes from diagnostics.
Exit codes: 0 success, 1 compile errors, 2 runtime failure or failing tests.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The reference interpreter recurses; give it a large stack.
    let child = std::thread::Builder::new().stack_size(1 << 30).spawn(move || real_main(args)).expect("thread");
    let code = child.join().unwrap_or(101);
    std::process::exit(code);
}

fn print_diags(prog: &Program, diags: &mut Vec<Diag>, json: bool) {
    diags.sort_by_key(|d| (d.span.file, d.span.start));
    diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
    let no_fixes = NO_FIXES.get().copied().unwrap_or(false);
    for d in diags.iter_mut() {
        if no_fixes {
            d.fix = None;
        }
        if json {
            println!("{}", render_json(d, &prog.sm));
        } else {
            eprintln!("{}", render_human(d, &prog.sm));
        }
    }
}

fn compile(path: &str, json: bool) -> Result<(Program, Checked), i32> {
    let (prog, mut diags) = match loader::load(Path::new(path)) {
        Ok(x) => x,
        Err(e) => {
            if json {
                println!("{{\"kind\":\"error\",\"message\":{}}}", diag::json_str(&e));
            } else {
                eprintln!("error: {}", e);
            }
            return Err(1);
        }
    };
    let ck = if diags.is_empty() {
        let (ck, d) = checker::check_with(&prog, RELAX.get().copied().unwrap_or_default());
        diags.extend(d);
        ck
    } else {
        Checked::default()
    };
    if !diags.is_empty() {
        let n = diags.len();
        print_diags(&prog, &mut diags, json);
        if json {
            println!("{{\"kind\":\"summary\",\"errors\":{}}}", n);
        } else {
            eprintln!("{} error(s)", n);
        }
        return Err(1);
    }
    Ok((prog, ck))
}

fn real_main(args: Vec<String>) -> i32 {
    let json = args.iter().any(|a| a == "--json");
    let _ = NO_FIXES.set(args.iter().any(|a| a == "--no-fixes"));
    if let Some(list) = args.iter().find_map(|a| a.strip_prefix("--relax=")) {
        match checker::Options::parse(list) {
            Ok(o) => {
                let _ = RELAX.set(o);
            }
            Err(e) => {
                eprintln!("error: {}", e);
                return 1;
            }
        }
    }
    let all = args.iter().any(|a| a == "--all");
    let (opts, rest): (Vec<String>, Vec<String>) = match args.iter().position(|a| a == "--") {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.clone(), vec![]),
    };
    let pos: Vec<&String> = opts.iter().filter(|a| !a.starts_with("--")).collect();
    let cmd = pos.first().map(|s| s.as_str()).unwrap_or("help");
    let arg1 = pos.get(1).map(|s| s.as_str());
    match (cmd, arg1) {
        ("check", Some(p)) => match compile(p, json) {
            Ok(_) => {
                if json {
                    println!("{{\"kind\":\"summary\",\"errors\":0}}");
                } else {
                    eprintln!("ok");
                }
                0
            }
            Err(c) => c,
        },
        ("run", Some(p)) => {
            let (prog, ck) = match compile(p, json) {
                Ok(x) => x,
                Err(c) => return c,
            };
            let entry = prog.entry;
            let main = prog.modules[entry].items.iter().position(|it| matches!(it, ast::Item::Fn(f) if f.name.0 == "main" && f.params.is_empty()));
            let Some(ii) = main else {
                let sp = prog.modules[entry].name.first().map(|n| n.1).unwrap_or_default();
                let mut d = vec![Diag::error("E0601", sp, "the entry module has no `fn main() -> Unit`")];
                print_diags(&prog, &mut d, json);
                return 1;
            };
            let mut it = interp::Interp::new(&prog, &ck, rest);
            match it.run_fn(ItemRef { module: entry, index: ii }) {
                Ok(_) => 0,
                Err(p) => {
                    let d = p.to_diag(&prog);
                    if json {
                        println!("{}", render_json(&d, &prog.sm).replacen("\"kind\":\"diagnostic\"", "\"kind\":\"panic\"", 1));
                    } else {
                        eprintln!("runtime {}", render_human(&d, &prog.sm));
                    }
                    2
                }
            }
        }
        ("test", Some(p)) => {
            let (prog, ck) = match compile(p, json) {
                Ok(x) => x,
                Err(c) => return c,
            };
            let mut it = interp::Interp::new(&prog, &ck, rest);
            let (mut pass, mut fail) = (0, 0);
            for m in &prog.modules {
                for item in &m.items {
                    if let ast::Item::Test(t) = item {
                        match it.run_test(t) {
                            Ok(()) => {
                                pass += 1;
                                if json {
                                    println!("{{\"kind\":\"test\",\"module\":{},\"name\":{},\"status\":\"pass\"}}", diag::json_str(&m.dotted()), diag::json_str(&t.name));
                                } else {
                                    println!("test {} \"{}\" ... ok", m.dotted(), t.name);
                                }
                            }
                            Err(p) => {
                                fail += 1;
                                let d = p.to_diag(&prog);
                                if json {
                                    println!(
                                        "{{\"kind\":\"test\",\"module\":{},\"name\":{},\"status\":\"fail\",\"failure\":{}}}",
                                        diag::json_str(&m.dotted()),
                                        diag::json_str(&t.name),
                                        render_json(&d, &prog.sm)
                                    );
                                } else {
                                    println!("test {} \"{}\" ... FAILED", m.dotted(), t.name);
                                    println!("{}", render_human(&d, &prog.sm));
                                }
                            }
                        }
                    }
                }
            }
            if json {
                println!("{{\"kind\":\"summary\",\"passed\":{},\"failed\":{}}}", pass, fail);
            } else {
                println!("{} passed, {} failed", pass, fail);
            }
            if fail > 0 {
                2
            } else {
                0
            }
        }
        ("sig", Some(p)) => {
            if let Some(m) = p.strip_prefix("std.") {
                return match tools::sig_std(m) {
                    Some(s) => {
                        print!("{}", s);
                        0
                    }
                    None => {
                        eprintln!("error: unknown standard module `{}`", p);
                        1
                    }
                };
            }
            match compile(p, json) {
                Ok((prog, _)) => {
                    print!("{}", tools::sig_module(&prog, prog.entry, all));
                    0
                }
                Err(c) => c,
            }
        }
        ("context", Some(p)) => {
            let Some(name) = pos.get(2) else {
                eprintln!("usage: agl context <file.agl> <function>");
                return 1;
            };
            match compile(p, json) {
                Ok((prog, ck)) => match tools::find_item(&prog, prog.entry, name) {
                    Some(r) => {
                        print!("{}", tools::context(&prog, &ck, r));
                        0
                    }
                    None => {
                        eprintln!("error: no item `{}` in module `{}`", name, prog.modules[prog.entry].dotted());
                        1
                    }
                },
                Err(c) => c,
            }
        }
        ("explain", Some(code)) => match errors::explain(code) {
            Some(t) => {
                print!("{}", t);
                0
            }
            None => {
                eprintln!("unknown code `{}`", code);
                1
            }
        },
        ("card", _) => {
            print!("{}", CARD);
            0
        }
        ("users", _) | ("effects", _) | ("edit", _) | ("rename", _) | ("fix", _) | ("hash", _) | ("mcp", _) => agent::cli(&args),
        ("help-agent", _) => {
            println!("{}", agent::USAGE);
            0
        }
        ("version", _) | ("--version", _) => {
            println!("agl {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprintln!("{}", USAGE);
            if cmd == "help" {
                0
            } else {
                1
            }
        }
    }
}
