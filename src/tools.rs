//! Agent-facing views of a program:
//! * `sig`     - the interface of a module (docs, signatures, contracts, types;
//!               no bodies). Much smaller than the source: what an agent
//!               should load to *use* a module.
//! * `context` - a minimal, self-contained context pack for editing one
//!               function: its source, the signatures of everything it
//!               references, and the places that call it.

use crate::ast::Item;
use crate::checker::{Checked, Dep, ItemRef};
use crate::loader::{ModId, Program};
use crate::std_lib::BUILTINS;

fn doc_lines(doc: Option<&str>, indent: &str) -> String {
    match doc {
        Some(d) => d.lines().map(|l| format!("{}/// {}\n", indent, l)).collect(),
        None => String::new(),
    }
}

pub fn item_signature(prog: &Program, r: ItemRef) -> String {
    let it = &prog.modules[r.module].items[r.index];
    let mut s = doc_lines(it.doc(), "");
    match it {
        Item::Fn(f) => s.push_str(prog.sm.snippet(f.header_span)),
        Item::Record(x) => s.push_str(prog.sm.snippet(x.span)),
        Item::Enum(x) => s.push_str(prog.sm.snippet(x.span)),
        Item::Test(t) => s.push_str(&format!("test \"{}\"", t.name)),
    }
    s
}

pub fn location(prog: &Program, r: ItemRef) -> String {
    let it = &prog.modules[r.module].items[r.index];
    let sp = it.span();
    let f = prog.sm.file(sp.file);
    let (l, _) = f.line_col(sp.start);
    format!("{}:{}", f.path, l)
}

pub fn qualified(prog: &Program, r: ItemRef) -> String {
    let m = &prog.modules[r.module];
    match &m.items[r.index] {
        Item::Test(t) => format!("{} test \"{}\"", m.dotted(), t.name),
        it => format!("{}.{}", m.dotted(), it.name().unwrap_or("")),
    }
}

pub fn sig_module(prog: &Program, mid: ModId, all: bool) -> String {
    let m = &prog.modules[mid];
    let mut out = doc_lines(m.doc.as_deref(), "");
    out.push_str(&format!("module {}\n", m.dotted()));
    for u in &m.uses {
        out.push_str(prog.sm.snippet(u.span));
        out.push('\n');
    }
    for (ii, it) in m.items.iter().enumerate() {
        if matches!(it, Item::Test(_)) || (!all && !it.is_pub()) {
            continue;
        }
        out.push('\n');
        out.push_str(&item_signature(prog, ItemRef { module: mid, index: ii }));
        out.push('\n');
    }
    out
}

pub fn sig_std(module: &str) -> Option<String> {
    let defs: Vec<_> = BUILTINS.iter().filter(|b| b.module == module).collect();
    if defs.is_empty() {
        return None;
    }
    let mut out = format!("module std.{}\n", module);
    for b in defs {
        out.push_str(&format!("\n/// {}\n{}\n", b.doc, b.sig));
    }
    Some(out)
}

pub fn find_item(prog: &Program, mid: ModId, name: &str) -> Option<ItemRef> {
    // Accept `name` (entry module) or `a.b.name`.
    if let Some((m, n)) = name.rsplit_once('.') {
        let &id = prog.by_name.get(m)?;
        let ii = prog.modules[id].items.iter().position(|it| it.name() == Some(n))?;
        return Some(ItemRef { module: id, index: ii });
    }
    let ii = prog.modules[mid].items.iter().position(|it| it.name() == Some(name))?;
    Some(ItemRef { module: mid, index: ii })
}

pub fn context(prog: &Program, ck: &Checked, r: ItemRef) -> String {
    let it = &prog.modules[r.module].items[r.index];
    let mut out = String::new();
    out.push_str(&format!("// context pack for `{}`\n", qualified(prog, r)));
    out.push_str(&format!("// ---- definition ({})\n", location(prog, r)));
    out.push_str(&doc_lines(it.doc(), ""));
    out.push_str(prog.sm.snippet(it.span()));
    out.push_str("\n\n// ---- dependencies (signatures only)\n");
    let deps = ck.deps.get(&r).cloned().unwrap_or_default();
    let mut any = false;
    for d in &deps {
        match d {
            Dep::Item(dr) if *dr != r => {
                any = true;
                out.push_str(&format!("// {} ({})\n", qualified(prog, *dr), location(prog, *dr)));
                out.push_str(&item_signature(prog, *dr));
                out.push_str("\n\n");
            }
            Dep::Builtin(i) => {
                any = true;
                let b = &BUILTINS[*i];
                out.push_str(&format!("// std.{}.{}: {}\n{}\n\n", b.module, b.name, b.doc, b.sig));
            }
            _ => {}
        }
    }
    if !any {
        out.push_str("// (none)\n\n");
    }
    out.push_str("// ---- used by\n");
    let mut users: Vec<String> = ck
        .deps
        .iter()
        .filter(|(k, v)| **k != r && v.contains(&Dep::Item(r)))
        .map(|(k, _)| format!("// {} ({})", qualified(prog, *k), location(prog, *k)))
        .collect();
    users.sort();
    if users.is_empty() {
        out.push_str("// (no references in the loaded program)\n");
    } else {
        for u in users {
            out.push_str(&u);
            out.push('\n');
        }
    }
    out
}
