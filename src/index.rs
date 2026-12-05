//! Index queries over a checked program, built on the checker's reference
//! index (`Checked::refs`) and dependency sets (`Checked::deps`):
//! * `users`   - every site that references a definition (or one variant)
//! * `effects` - the effects a function declares, and those its callees declare
//! * `hash`    - interface and definition hashes (a first step toward
//!   incremental re-checking)

use crate::agent::{find_target, load, loc_json, loc_text, not_found, target_name, Loaded, Report, Target};
use crate::ast::Item;
use crate::checker::{Dep, ItemRef, RefKind};
use crate::diag::Span;
use crate::json::Json;
use crate::std_lib::BUILTINS;
use crate::tools::{qualified, sig_module};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

fn kind_name(k: RefKind) -> &'static str {
    match k {
        RefKind::Import => "import",
        RefKind::Type => "type",
        RefKind::Value => "value",
        RefKind::Variant => "variant",
    }
}

/// One reference site: where it is, what kind it is, and where it occurs.
pub struct Site {
    pub span: Span,
    pub kind: RefKind,
    pub from: Option<ItemRef>,
}

/// Every reference to `t`, sorted by position. For a whole item, the span is
/// the segment naming the item; for a variant, the segment naming the variant.
pub fn sites(l: &Loaded, t: Target) -> Vec<Site> {
    let mut out: Vec<Site> = l
        .ck
        .refs
        .iter()
        .filter(|u| u.item == t.item)
        .filter_map(|u| match (t.variant, u.variant) {
            (None, _) => Some(Site { span: u.span, kind: u.kind, from: u.from }),
            (Some(i), Some((vi, vsp))) if i == vi => Some(Site { span: vsp, kind: u.kind, from: u.from }),
            _ => None,
        })
        .collect();
    out.sort_by_key(|s| (s.span.file, s.span.start, s.span.end));
    out.dedup_by_key(|s| s.span);
    out
}

/// Span of the name in a target's definition.
pub fn def_name_span(l: &Loaded, t: Target) -> Span {
    match (&l.prog.modules[t.item.module].items[t.item.index], t.variant) {
        (Item::Fn(f), _) => f.name.1,
        (Item::Record(r), _) => r.name.1,
        (Item::Enum(e), None) => e.name.1,
        (Item::Enum(e), Some(i)) => e.variants[i].name.1,
        (Item::Test(t), _) => t.span,
    }
}

fn warning(l: &Loaded) -> Option<String> {
    (l.errors() > 0).then(|| format!("the program has {} error(s); references inside code that failed to resolve are not listed", l.errors()))
}

/// `agl users F NAME`.
pub fn users(path: &str, name: &str) -> Report {
    let l = match load(path, &HashMap::new()) {
        Ok(l) => l,
        Err(e) => return Report::error("users", e),
    };
    if !l.checked {
        return Report::blocked("users", &l, "the program has syntax or module errors; fix them before querying references");
    }
    let Some(t) = find_target(&l.prog, name) else { return Report::error("users", not_found(&l.prog, name)) };
    let sm = &l.prog.sm;
    let found = sites(&l, t);
    let tname = target_name(&l.prog, t);
    let mut refs = vec![];
    let mut human = format!("{}: {} reference(s)\n", tname, found.len());
    for s in &found {
        let module = l.prog.modules.iter().find(|m| m.file == s.span.file).map(|m| m.dotted()).unwrap_or_default();
        let within = s.from.map(|r| qualified(&l.prog, r));
        human.push_str(&format!(
            "{}: {} in {}\n",
            loc_text(sm, s.span),
            kind_name(s.kind),
            within.clone().unwrap_or_else(|| format!("the `use` list of module {}", module))
        ));
        refs.push(Json::obj(vec![
            ("location", loc_json(sm, s.span)),
            ("kind", Json::str(kind_name(s.kind))),
            ("module", Json::str(module)),
            ("in", within.into()),
        ]));
    }
    let mut j = Json::obj(vec![
        ("kind", Json::str("users")),
        ("target", Json::str(tname)),
        ("definition", loc_json(sm, def_name_span(&l, t))),
        ("count", found.len().into()),
        ("references", Json::Arr(refs)),
    ]);
    if let Some(w) = warning(&l) {
        human.push_str(&format!("warning: {}\n", w));
        j.set("warning", Json::str(w));
    }
    Report { json: j, human, code: 0 }
}

/// `agl effects F NAME`.
pub fn effects(path: &str, name: &str) -> Report {
    let l = match load(path, &HashMap::new()) {
        Ok(l) => l,
        Err(e) => return Report::error("effects", e),
    };
    if !l.checked {
        return Report::blocked("effects", &l, "the program has syntax or module errors; fix them before querying effects");
    }
    let Some(t) = find_target(&l.prog, name) else { return Report::error("effects", not_found(&l.prog, name)) };
    let root = t.item;
    let Some(sig) = l.ck.fns.get(&root).filter(|_| t.variant.is_none()) else {
        return Report::error("effects", format!("`{}` is not a function", target_name(&l.prog, t)));
    };
    let declared: BTreeSet<String> = sig.effects.set.clone();

    // Breadth-first over every function reachable through calls or uses as
    // a value, plus the standard library functions they use.
    let mut seen: BTreeSet<ItemRef> = BTreeSet::from([root]);
    let mut queue = VecDeque::from([root]);
    let mut sources: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut builtins: BTreeSet<usize> = BTreeSet::new();
    let mut callees = 0usize;
    while let Some(r) = queue.pop_front() {
        for d in l.ck.deps.get(&r).into_iter().flatten() {
            match d {
                Dep::Item(x) if l.ck.fns.contains_key(x) && seen.insert(*x) => {
                    callees += 1;
                    for e in &l.ck.fns[x].effects.set {
                        sources.entry(e.clone()).or_default().insert(qualified(&l.prog, *x));
                    }
                    queue.push_back(*x);
                }
                Dep::Builtin(i) if builtins.insert(*i) => {
                    let b = &BUILTINS[*i];
                    for e in &l.ck.builtin_sigs[*i].effects.set {
                        sources.entry(e.clone()).or_default().insert(format!("std.{}.{}", b.module, b.name));
                    }
                }
                _ => {}
            }
        }
    }
    let transitive: BTreeSet<String> = sources.keys().cloned().collect();
    let undeclared: Vec<&String> = transitive.difference(&declared).collect();
    let pure = declared.is_empty() && transitive.is_empty();
    let fname = qualified(&l.prog, root);
    let list = |s: &BTreeSet<String>| if s.is_empty() { "(none)".to_string() } else { s.iter().cloned().collect::<Vec<_>>().join(", ") };
    let mut human = format!("{}\n  declared:   {}\n  transitive: {}\n", fname, list(&declared), list(&transitive));
    for (e, from) in &sources {
        human.push_str(&format!("    {} <- {}\n", e, from.iter().cloned().collect::<Vec<_>>().join(", ")));
    }
    if pure {
        human.push_str("  pure: nothing it can reach declares an effect\n");
    }
    if !undeclared.is_empty() {
        human.push_str(&format!(
            "  note: callees declare {} but `{}` does not; they are only used as values here, or the program has errors\n",
            undeclared.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            fname
        ));
    }
    let mut j = Json::obj(vec![
        ("kind", Json::str("effects")),
        ("function", Json::str(fname)),
        ("declared", Json::strs(&declared)),
        ("transitive", Json::strs(&transitive)),
        ("undeclared", Json::strs(undeclared)),
        ("pure", pure.into()),
        ("callees", callees.into()),
        ("builtins", builtins.len().into()),
        (
            "sources",
            Json::Arr(sources.iter().map(|(e, from)| Json::obj(vec![("effect", Json::str(e.clone())), ("from", Json::strs(from))])).collect()),
        ),
    ]);
    if let Some(w) = warning(&l) {
        human.push_str(&format!("warning: {}\n", w));
        j.set("warning", Json::str(w));
    }
    Report { json: j, human, code: 0 }
}

/// 64-bit FNV-1a, as 16 hex digits. Stable across platforms and releases.
pub fn fnv1a(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}", h)
}

/// Trim every line and drop blank ones, so layout-only changes hash equal.
fn normalize(text: &str) -> String {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// `agl hash F`: one hash per module interface (its `agl sig` text) and one
/// per definition (its source, docs included).
pub fn hash(path: &str) -> Report {
    let l = match load(path, &HashMap::new()) {
        Ok(l) => l,
        Err(e) => return Report::error("hash", e),
    };
    let prog = &l.prog;
    let mut mods = vec![];
    let mut human = String::new();
    for (mid, m) in prog.modules.iter().enumerate() {
        let iface = fnv1a(&normalize(&sig_module(prog, mid, false)));
        let file = prog.sm.file(m.file).path.clone();
        human.push_str(&format!("module {} ({})\n  interface  {}\n", m.dotted(), file, iface));
        let mut items = vec![];
        let extents = crate::edit::module_extents(prog, mid);
        for (it, &(s, e)) in m.items.iter().zip(extents.iter()) {
            let h = fnv1a(&normalize(&prog.sm.file(m.file).text[s..e]));
            let (kind, name) = match it {
                Item::Fn(f) => ("fn", f.name.0.clone()),
                Item::Record(r) => ("type", r.name.0.clone()),
                Item::Enum(x) => ("enum", x.name.0.clone()),
                Item::Test(t) => ("test", t.name.clone()),
            };
            human.push_str(&format!("  {} {}  {}\n", kind, if kind == "test" { format!("{:?}", name) } else { name.clone() }, h));
            items.push(Json::obj(vec![("kind", Json::str(kind)), ("name", Json::str(name)), ("hash", Json::str(h))]));
        }
        mods.push(Json::obj(vec![("module", Json::str(m.dotted())), ("file", Json::str(file)), ("interface", Json::str(iface)), ("items", Json::Arr(items))]));
    }
    let mut j = Json::obj(vec![("kind", Json::str("hash")), ("algorithm", Json::str("fnv1a64")), ("modules", Json::Arr(mods))]);
    if !l.checked {
        j.set("parse_errors", l.errors().into());
        human.push_str(&format!("warning: {} syntax or module error(s); hashes cover what parsed\n", l.errors()));
    }
    Report { json: j, human, code: 0 }
}
