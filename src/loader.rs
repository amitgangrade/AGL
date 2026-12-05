//! Loads a program: the entry file plus every module it transitively `use`s.
//! Module `a.b.c` always lives in `<root>/a/b/c.agl`, so an agent can go from
//! any name to its file without searching. Imports must form a DAG.

use crate::ast::Module;
use crate::diag::{Diag, SourceMap, Span};
use crate::parser::parse_file;
use crate::std_lib;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub type ModId = usize;

pub struct Program {
    pub sm: SourceMap,
    pub modules: Vec<Module>,
    pub by_name: HashMap<String, ModId>,
    pub entry: ModId,
    pub next_id: u32,
    pub root: PathBuf,
}

pub fn load(entry: &Path) -> Result<(Program, Vec<Diag>), String> {
    load_with(entry, &HashMap::new())
}

/// Like `load`, but a file whose path (as displayed in diagnostics) is a key
/// of `overrides` is read from the map instead of the disk. Structural edits
/// use this to check a program before writing it.
pub fn load_with(entry: &Path, overrides: &HashMap<String, String>) -> Result<(Program, Vec<Diag>), String> {
    let read = |p: &Path| match overrides.get(&p.display().to_string()) {
        Some(t) => Ok(t.clone()),
        None => std::fs::read_to_string(p),
    };
    let text = read(entry).map_err(|e| format!("cannot read `{}`: {}", entry.display(), e))?;
    let mut sm = SourceMap::default();
    let mut diags = Vec::new();
    let mut next_id = 0u32;
    let fid = sm.add(entry.display().to_string(), text);
    let (m, d) = parse_file(&sm.file(fid).text.clone(), fid, &mut next_id);
    diags.extend(d);

    // Root = entry directory, minus one directory per extra module segment.
    let mut root = entry.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    if root.as_os_str().is_empty() {
        root = PathBuf::from(".");
    }
    if !m.name.is_empty() {
        let stem = entry.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let last = &m.name.last().unwrap().0;
        if stem != last {
            let sp = m.name[0].1.to(m.name.last().unwrap().1);
            diags.push(
                Diag::error("E0213", sp, format!("module `{}` is declared in file `{}.agl`", m.dotted(), stem))
                    .note("the last segment of the module path must equal the file name"),
            );
        }
        for _ in 1..m.name.len() {
            root = root.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        }
    }

    let mut prog = Program { sm, modules: vec![], by_name: HashMap::new(), entry: 0, next_id: 0, root: root.clone() };
    prog.by_name.insert(m.dotted(), 0);
    prog.modules.push(m);

    let mut i = 0;
    while i < prog.modules.len() {
        let uses = prog.modules[i].uses.clone();
        for u in &uses {
            let segs: Vec<&str> = u.path.iter().map(|s| s.0.as_str()).collect();
            if segs[0] == "std" {
                if segs.len() != 2 || std_lib::module_static(segs[1]).is_none() {
                    diags.push(
                        Diag::error("E0209", u.span, format!("unknown standard library module `{}`", segs.join(".")))
                            .note(format!("available: {}", std_lib::std_modules().iter().map(|m| format!("std.{}", m)).collect::<Vec<_>>().join(", "))),
                    );
                }
                continue;
            }
            let dotted = segs.join(".");
            if prog.by_name.contains_key(&dotted) {
                continue;
            }
            let mut file = root.clone();
            for s in &segs {
                file.push(s);
            }
            file.set_extension("agl");
            match read(&file) {
                Ok(text) => {
                    let fid = prog.sm.add(file.display().to_string(), text);
                    let src = prog.sm.file(fid).text.clone();
                    let (m, d) = parse_file(&src, fid, &mut next_id);
                    diags.extend(d);
                    if !m.name.is_empty() && m.dotted() != dotted {
                        let sp = m.name[0].1.to(m.name.last().unwrap().1);
                        diags.push(
                            Diag::error("E0213", sp, format!("file `{}` declares module `{}`", file.display(), m.dotted()))
                                .fix(sp, dotted.clone(), "make the module path match the file location"),
                        );
                    }
                    prog.by_name.insert(dotted, prog.modules.len());
                    prog.modules.push(m);
                }
                Err(_) => {
                    diags.push(Diag::error(
                        "E0209",
                        u.span,
                        format!("cannot find module `{}` (looked for `{}`)", dotted, file.display()),
                    ));
                }
            }
        }
        i += 1;
    }

    // Cycle detection.
    let n = prog.modules.len();
    let mut edges: Vec<Vec<(ModId, Span)>> = vec![vec![]; n];
    for (mi, m) in prog.modules.iter().enumerate() {
        for u in &m.uses {
            let dotted = u.path.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(".");
            if let Some(&t) = prog.by_name.get(&dotted) {
                edges[mi].push((t, u.span));
            }
        }
    }
    let mut color = vec![0u8; n];
    let mut stack: Vec<ModId> = vec![];
    fn dfs(v: ModId, edges: &[Vec<(ModId, Span)>], color: &mut [u8], stack: &mut Vec<ModId>, prog: &Program, diags: &mut Vec<Diag>) {
        color[v] = 1;
        stack.push(v);
        for &(t, sp) in &edges[v] {
            if color[t] == 1 {
                let pos = stack.iter().position(|&x| x == t).unwrap_or(0);
                let mut cyc: Vec<String> = stack[pos..].iter().map(|&m| prog.modules[m].dotted()).collect();
                cyc.push(prog.modules[t].dotted());
                diags.push(
                    Diag::error("E0210", sp, format!("import cycle: {}", cyc.join(" -> ")))
                        .note("modules must form a DAG so they can be checked and compiled independently; move the shared definitions into a new module that both import"),
                );
            } else if color[t] == 0 {
                dfs(t, edges, color, stack, prog, diags);
            }
        }
        stack.pop();
        color[v] = 2;
    }
    for v in 0..n {
        if color[v] == 0 {
            dfs(v, &edges, &mut color, &mut stack, &prog, &mut diags);
        }
    }
    prog.next_id = next_id;
    Ok((prog, diags))
}
