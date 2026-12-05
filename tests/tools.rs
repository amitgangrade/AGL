//! Tests for the agent-facing tooling: reference index (`users`), `effects`,
//! structural edits (`edit replace|add|delete`, `rename`), `fix`, `hash`
//! and the MCP server. Every test that writes works on a temporary copy.

#[allow(dead_code)]
#[path = "../src/json.rs"]
mod json;

use json::Json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// Run `agl` in `dir` (the repository root by default), optionally feeding stdin.
fn agl_in(dir: &Path, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agl"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run agl");
    {
        let mut si = child.stdin.take().unwrap();
        if let Some(s) = stdin {
            si.write_all(s.as_bytes()).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

fn agl(args: &[&str]) -> (i32, String, String) {
    agl_in(Path::new(MANIFEST), args, None)
}

/// A fresh temporary directory holding copies of the named examples.
fn sandbox(name: &str, examples: &[&str]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("tools-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for ex in examples {
        copy_dir(&Path::new(MANIFEST).join("examples").join(ex), &dir.join(ex));
    }
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        let t = to.join(p.file_name().unwrap());
        if p.is_dir() {
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn parse(text: &str) -> Json {
    Json::parse(text.trim()).unwrap_or_else(|e| panic!("{}: {}", e, text))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn get<'a>(j: &'a Json, key: &str) -> &'a Json {
    j.get(key).unwrap_or_else(|| panic!("no `{}` in {}", key, j))
}

// ----------------------------------------------------------------------
// users / effects
// ----------------------------------------------------------------------

#[test]
fn users_lists_every_reference_site() {
    let (code, out, err) = agl(&["users", "examples/inventory/main.agl", "level", "--json"]);
    assert_eq!(code, 0, "{}", err);
    let j = parse(&out);
    assert_eq!(get(&j, "target").as_str(), Some("main.level"));
    assert_eq!(get(&j, "count").as_i64(), Some(5), "{}", out);
    let refs = get(&j, "references").as_array().unwrap();
    // Calls in a contract (`ensures`), a body, a string interpolation and a test.
    let lines: Vec<i64> = refs.iter().map(|r| get(get(r, "location"), "line").as_i64().unwrap()).collect();
    assert_eq!(lines, vec![43, 43, 45, 81, 120]);
    assert!(refs.iter().all(|r| get(r, "kind").as_str() == Some("value")));

    // Types: signatures, bodies and record literals, across two modules,
    // including the `use` list and variant constructors and patterns.
    let (code, out, _) = agl(&["users", "examples/shapes/main.agl", "Shape", "--json"]);
    assert_eq!(code, 0);
    let j = parse(&out);
    let kinds: Vec<&str> = get(&j, "references").as_array().unwrap().iter().map(|r| get(r, "kind").as_str().unwrap()).collect();
    assert!(kinds.contains(&"import") && kinds.contains(&"type") && kinds.contains(&"variant"), "{:?}", kinds);
    assert_eq!(get(&j, "count").as_i64(), Some(10));

    let (code, out, _) = agl(&["users", "examples/shapes/main.agl", "Point"]);
    assert_eq!(code, 0);
    assert!(out.contains("examples/shapes/main.agl:9:16: type in main.main") || out.contains("main.agl:9:16"), "{}", out);

    // One variant: constructors and patterns only.
    let (code, out, _) = agl(&["users", "examples/inventory/main.agl", "StockError.Insufficient", "--json"]);
    assert_eq!(code, 0);
    let j = parse(&out);
    assert_eq!(get(&j, "count").as_i64(), Some(2), "{}", out);

    // Unknown names get a suggestion.
    let (code, out, _) = agl(&["users", "examples/inventory/main.agl", "levle"]);
    assert_eq!(code, 1);
    assert!(out.contains("did you mean `level`?"), "{}", out);
}

#[test]
fn effects_are_declared_and_transitive() {
    let (code, out, _) = agl(&["effects", "examples/inventory/main.agl", "main", "--json"]);
    assert_eq!(code, 0);
    let j = parse(&out);
    assert_eq!(get(&j, "declared"), &Json::strs(["io"]));
    assert_eq!(get(&j, "transitive"), &Json::strs(["io"]));
    assert_eq!(get(&j, "pure").as_bool(), Some(false));
    let from = get(&get(&j, "sources").as_array().unwrap()[0], "from").clone();
    assert_eq!(from, Json::strs(["main.report", "std.io.print"]));

    let (code, out, _) = agl(&["effects", "examples/inventory/main.agl", "fulfil", "--json"]);
    assert_eq!(code, 0);
    let j = parse(&out);
    assert_eq!(get(&j, "pure").as_bool(), Some(true), "{}", out);
    assert_eq!(get(&j, "callees").as_i64(), Some(1), "`take` is reachable: {}", out);

    let (code, out, _) = agl(&["effects", "examples/shapes/main.agl", "geometry.shapes.area"]);
    assert_eq!(code, 0);
    assert!(out.contains("pure"), "{}", out);

    let (code, out, _) = agl(&["effects", "examples/inventory/main.agl", "Order"]);
    assert_eq!(code, 1);
    assert!(out.contains("not a function"), "{}", out);
}

#[test]
fn effects_follow_callees_into_other_modules() {
    let dir = sandbox("effects", &[]);
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("lib/store.agl"), "module lib.store\nuse std.fs\n\npub fn save(path: Str) -> Unit with fs {\n  let _ = fs.write(path, content: \"x\")\n}\n").unwrap();
    std::fs::write(
        dir.join("main.agl"),
        "module main\nuse std.io\nuse lib.store\n\nfn persist() -> Unit with fs {\n  store.save(\"a\")\n}\n\nfn main() -> Unit with io + fs {\n  persist()\n  io.print(\"ok\")\n}\n",
    )
    .unwrap();
    let (code, out, err) = agl_in(&dir, &["effects", "main.agl", "main", "--json"], None);
    assert_eq!(code, 0, "{}{}", out, err);
    let j = parse(&out);
    assert_eq!(get(&j, "transitive"), &Json::strs(["fs", "io"]));
    let fs = get(&j, "sources").as_array().unwrap().iter().find(|e| get(e, "effect").as_str() == Some("fs")).unwrap().clone();
    assert_eq!(get(&fs, "from"), &Json::strs(["lib.store.save", "main.persist", "std.fs.write"]));
}

// ----------------------------------------------------------------------
// Structural edits
// ----------------------------------------------------------------------

const NEW_LEVEL: &str = "/// Units of `sku` in stock; 0 when unknown.
fn level(inv: Inventory, sku: Str) -> Int
  ensures result >= 0
{
  match map.get(inv.levels, key: sku) {
    Some(n) => n
    None => 0
  }
}
";

#[test]
fn replace_preserves_everything_else_byte_for_byte() {
    let dir = sandbox("replace", &["inventory"]);
    let f = dir.join("inventory/main.agl");
    let orig = read(&f);
    let src = dir.join("new.agl");
    std::fs::write(&src, NEW_LEVEL).unwrap();
    let (code, out, err) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "new.agl", "--json"], None);
    assert_eq!(code, 0, "{}{}", out, err);
    let j = parse(&out);
    assert_eq!(get(&j, "applied").as_bool(), Some(true));
    assert_eq!(get(&j, "errors").as_i64(), Some(0));
    // The item and its doc comment are replaced; nothing else changes.
    let start = orig.find("/// Units in stock for `sku`").unwrap();
    let end = orig.find("\n\n/// Add `qty` units").unwrap();
    let expected = format!("{}{}{}", &orig[..start], NEW_LEVEL.trim_end(), &orig[end..]);
    assert_eq!(read(&f), expected);

    // From stdin, refused when the name differs or the text does not parse.
    let (code, out, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-", "--json"], Some("fn lvl() -> Int { 0 }\n"));
    assert_eq!(code, 3);
    assert!(get(&parse(&out), "error").as_str().unwrap().contains("agl rename"), "{}", out);
    let (code, out, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-", "--json"], Some("fn level( -> Int { 0 }\n"));
    assert_eq!(code, 3);
    let j = parse(&out);
    assert_eq!(get(&j, "applied").as_bool(), Some(false));
    assert_eq!(get(get(&get(&j, "diagnostics").as_array().unwrap()[0], "location"), "line").as_i64(), Some(1));
    let (code, _, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-"], Some("fn level() -> Int { 0 }\nfn other() -> Int { 1 }\n"));
    assert_eq!(code, 3, "two items where one is expected");
    let (code, _, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-"], Some("use std.io\nfn level() -> Int { 0 }\n"));
    assert_eq!(code, 3, "use lines are refused");
    assert_eq!(read(&f), expected, "refused edits write nothing");
}

#[test]
fn atomic_edits_roll_back_and_plain_edits_keep_broken_states() {
    let dir = sandbox("atomic", &["inventory"]);
    let f = dir.join("inventory/main.agl");
    let orig = read(&f);
    let broken = "fn level(inv: Inventory, sku: Str) -> Int {\n  io.print(sku)\n  0\n}\n";
    let (code, out, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-", "--atomic", "--json"], Some(broken));
    assert_eq!(code, 3, "{}", out);
    let j = parse(&out);
    assert_eq!(get(&j, "rolled_back").as_bool(), Some(true));
    assert_eq!(get(&j, "applied").as_bool(), Some(false));
    assert_eq!(get(&j, "introduced").as_i64(), Some(1));
    assert!(out.contains("\"code\":\"E0401\""), "{}", out);
    assert_eq!(read(&f), orig, "atomic edit must leave the file untouched");

    // Without --atomic the broken state is written (multi-step refactors).
    let (code, out, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-", "--json"], Some(broken));
    assert_eq!(code, 1, "{}", out);
    let j = parse(&out);
    assert_eq!(get(&j, "applied").as_bool(), Some(true));
    assert_eq!(get(&j, "errors").as_i64(), Some(1));
    assert!(read(&f).contains("io.print(sku)"));

    // An atomic edit that fixes the error is kept even though it starts broken.
    let (code, out, _) = agl_in(&dir, &["edit", "replace", "inventory/main.agl", "level", "--with", "-", "--atomic", "--json"], Some(NEW_LEVEL));
    assert_eq!(code, 0, "{}", out);
    let (code, _, _) = agl_in(&dir, &["run", "inventory/main.agl"], None);
    assert_eq!(code, 0);
}

#[test]
fn add_and_delete_round_trip_to_the_original_bytes() {
    let dir = sandbox("add-delete", &["inventory", "shapes"]);
    let f = dir.join("inventory/main.agl");
    let orig = read(&f);
    let total = "/// Total units in stock.\nfn total(inv: Inventory) -> Int {\n  list.sum(map.values(inv.levels))\n}\n\ntest \"total of empty\" {\n  assert total(empty()) == 0\n}\n";

    // After a named item: inserted right after it, separated by a blank line.
    let (code, out, err) = agl_in(&dir, &["edit", "add", "inventory/main.agl", "--after", "level", "--with", "-", "--json"], Some(total));
    assert_eq!(code, 0, "{}{}", out, err);
    let j = parse(&out);
    assert_eq!(get(&j, "added"), &Json::strs(["total"]));
    let anchor = orig.find("\n\n/// Add `qty` units").unwrap();
    assert_eq!(read(&f), format!("{}\n\n{}{}", &orig[..anchor], total.trim_end(), &orig[anchor..]));
    let (code, out, _) = agl_in(&dir, &["test", "inventory/main.agl"], None);
    assert_eq!(code, 0, "{}", out);
    assert!(out.contains("total of empty"));

    // Deleting `total` leaves its test dangling: reported, not refused.
    let (code, out, _) = agl_in(&dir, &["edit", "delete", "inventory/main.agl", "total", "--json"], None);
    assert_eq!(code, 1, "the test still calls `total`: {}", out);
    assert!(out.contains("\"code\":\"E0201\""));
    let (code, _, _) = agl_in(&dir, &["edit", "add", "inventory/main.agl", "--after", "level", "--with", "-"], Some("fn total(inv: Inventory) -> Int {\n  0\n}\n"));
    assert_eq!(code, 0);

    // At the end of a module, then deleted: original bytes.
    let dir2 = sandbox("add-delete-2", &["inventory", "shapes"]);
    let f2 = dir2.join("inventory/main.agl");
    let (code, _, _) = agl_in(&dir2, &["edit", "add", "inventory/main.agl", "--with", "-"], Some("\n/// Unused.\nfn spare() -> Int {\n  1\n}\n\n"));
    assert_eq!(code, 0);
    assert!(read(&f2).ends_with("}\n\n/// Unused.\nfn spare() -> Int {\n  1\n}\n"));
    let (code, _, _) = agl_in(&dir2, &["edit", "delete", "inventory/main.agl", "spare"], None);
    assert_eq!(code, 0);
    assert_eq!(read(&f2), orig);

    // In the middle, then deleted: original bytes.
    let (code, _, _) = agl_in(&dir2, &["edit", "add", "inventory/main.agl", "--after", "empty", "--with", "-"], Some("fn spare() -> Int {\n  1\n}"));
    assert_eq!(code, 0);
    let (code, _, _) = agl_in(&dir2, &["edit", "delete", "inventory/main.agl", "spare", "--atomic"], None);
    assert_eq!(code, 0);
    assert_eq!(read(&f2), orig);

    // Into another module of the program.
    let shapes = dir2.join("shapes/geometry/shapes.agl");
    let shapes_orig = read(&shapes);
    let (code, out, err) = agl_in(&dir2, &["edit", "add", "shapes/main.agl", "--module", "geometry.shapes", "--with", "-", "--json"], Some("/// The unit square.\npub fn unit() -> Shape {\n  rect(Point { x: 0.0, y: 0.0 }, max: Point { x: 1.0, y: 1.0 })\n}\n"));
    assert_eq!(code, 0, "{}{}", out, err);
    assert_eq!(get(&parse(&out), "module").as_str(), Some("geometry.shapes"));
    assert!(read(&shapes).starts_with(&shapes_orig));

    // Collisions and unknown modules are refused.
    let (code, out, _) = agl_in(&dir2, &["edit", "add", "inventory/main.agl", "--with", "-"], Some("fn empty() -> Int { 0 }\n"));
    assert_eq!(code, 3);
    assert!(out.contains("already defined"), "{}", out);
    let (code, _, _) = agl_in(&dir2, &["edit", "add", "inventory/main.agl", "--module", "no.such", "--with", "-"], Some("fn x() -> Int { 0 }\n"));
    assert_eq!(code, 3);

    // Deleting a used item reports the dangling references; --atomic keeps the file.
    let before = read(&f2);
    let (code, out, _) = agl_in(&dir2, &["edit", "delete", "inventory/main.agl", "describe", "--atomic", "--json"], None);
    assert_eq!(code, 3);
    assert_eq!(get(&parse(&out), "introduced").as_i64(), Some(3), "{}", out);
    assert_eq!(read(&f2), before);
}

#[test]
fn rename_updates_every_module() {
    let dir = sandbox("rename", &["shapes", "inventory"]);
    let main = dir.join("shapes/main.agl");
    let lib = dir.join("shapes/geometry/shapes.agl");
    let (main0, lib0) = (read(&main), read(&lib));
    let expected = read(&dir.join("shapes/expected.txt"));

    // A function used through a `use` list, in a test, and as a value.
    let (code, out, err) = agl_in(&dir, &["rename", "shapes/main.agl", "area", "surface", "--json"], None);
    assert_eq!(code, 0, "{}{}", out, err);
    let j = parse(&out);
    assert_eq!(get(&j, "sites").as_i64(), Some(6));
    assert_eq!(get(&j, "files").as_array().unwrap().len(), 2);
    assert_eq!(read(&main), main0.replace("area(", "surface(").replace("f: area)", "f: surface)").replace(", area,", ", surface,"));
    assert_eq!(read(&lib), lib0.replace("fn area(", "fn surface(").replace("assert area(", "assert surface("));

    // A type (signatures, record literals, `use` list) and a variant
    // (constructors and patterns), both defined in the other module.
    let (code, out, _) = agl_in(&dir, &["rename", "shapes/main.agl", "Point", "Vec2"], None);
    assert_eq!(code, 0, "{}", out);
    let (code, out, _) = agl_in(&dir, &["rename", "shapes/main.agl", "geometry.shapes.Shape.Rect", "Box"], None);
    assert_eq!(code, 0, "{}", out);
    assert!(!read(&main).contains("Point") && !read(&lib).contains("Point"));
    assert!(read(&lib).contains("Shape.Box(lo, hi)") && read(&lib).contains("  Box(min: Vec2, max: Vec2)"));
    let (code, out, _) = agl_in(&dir, &["run", "shapes/main.agl"], None);
    assert_eq!(code, 0);
    assert_eq!(out, expected.replace("Point", "Vec2").replace("Shape.Rect", "Shape.Box"));
    let (code, _, _) = agl_in(&dir, &["test", "shapes/main.agl"], None);
    assert_eq!(code, 0);

    // Within one module: an enum and a function; output is unchanged.
    let (code, _, _) = agl_in(&dir, &["rename", "inventory/main.agl", "StockError", "InventoryError", "--atomic"], None);
    assert_eq!(code, 0);
    let (code, _, _) = agl_in(&dir, &["rename", "inventory/main.agl", "take", "remove", "--atomic"], None);
    assert_eq!(code, 0);
    let inv = read(&dir.join("inventory/main.agl"));
    assert!(!inv.contains("StockError") && inv.contains("InventoryError.UnknownItem(sku)") && inv.contains("remove(current, sku: o.sku"));
    let (code, out, _) = agl_in(&dir, &["run", "inventory/main.agl"], None);
    assert_eq!(code, 0);
    assert_eq!(out, read(&dir.join("inventory/expected.txt")));

    // Refusals: naming rules, keywords, built-in types, collisions.
    let before = (read(&main), read(&lib));
    for (name, new, why) in [
        ("rect", "Rect", "snake_case"),
        ("Vec2", "vec2", "UpperCamelCase"),
        ("rect", "match", "not a valid identifier"),
        ("Vec2", "Int", "built-in type"),
        ("rect", "surface", "already defined"),
        ("geometry.shapes.Shape.Box", "Circle", "already has a variant"),
        ("nothing", "x", "no definition"),
    ] {
        let (code, out, _) = agl_in(&dir, &["rename", "shapes/main.agl", name, new], None);
        assert_eq!(code, 3, "{} -> {}: {}", name, new, out);
        assert!(out.contains(why), "{} -> {}: expected `{}` in {}", name, new, why, out);
    }
    // A name the importing module already uses is refused too.
    let (code, out, _) = agl_in(&dir, &["rename", "shapes/main.agl", "geometry.shapes.rect", "main"], None);
    assert_eq!(code, 3);
    assert!(out.contains("module `main` imports"), "{}", out);
    assert_eq!((read(&main), read(&lib)), before);
}

#[test]
fn rename_updates_qualified_module_uses() {
    let dir = sandbox("rename-qualified", &[]);
    std::fs::create_dir_all(dir.join("geo")).unwrap();
    std::fs::write(
        dir.join("geo/shapes.agl"),
        "module geo.shapes\n\npub type Point = {\n  x: Float\n}\n\npub enum Shape {\n  Dot(at: Point)\n}\n\npub fn size(s: Shape) -> Float {\n  match s {\n    Shape.Dot(p) => p.x\n  }\n}\n",
    )
    .unwrap();
    let main = "module main\nuse std.io\nuse geo.shapes\n\n// keep this comment\nfn origin() -> shapes.Point {\n  shapes.Point { x: 1.5 }\n}\n\nfn main() -> Unit with io {\n  let d = shapes.Shape.Dot(at: origin())\n  match d {\n    shapes.Shape.Dot(_) => io.print(\"{shapes.size(d)}\")\n  }\n}\n";
    std::fs::write(dir.join("main.agl"), main).unwrap();
    for (old, new) in [("geo.shapes.Point", "Pt"), ("geo.shapes.Shape.Dot", "Spot"), ("geo.shapes.size", "measure"), ("geo.shapes.Shape", "Figure")] {
        let (code, out, err) = agl_in(&dir, &["rename", "main.agl", old, new, "--atomic"], None);
        assert_eq!(code, 0, "{} -> {}: {}{}", old, new, out, err);
    }
    let expected = main.replace("shapes.Point", "shapes.Pt").replace("Shape.Dot", "Figure.Spot").replace("shapes.size", "shapes.measure");
    assert_eq!(read(&dir.join("main.agl")), expected);
    let (code, out, _) = agl_in(&dir, &["run", "main.agl"], None);
    assert_eq!((code, out.as_str()), (0, "1.5\n"));
}

// ----------------------------------------------------------------------
// fix
// ----------------------------------------------------------------------

#[test]
fn fix_applies_every_fix_from_the_error_files() {
    let dir = sandbox("fix", &[]);
    let files = [
        "bang_operator", "immutable", "method_call", "missing_effect", "missing_label", "naming", "null_value", "type_synonym", "unknown_name", "unused_value", "wrong_label",
    ];
    for name in files {
        let src = Path::new(MANIFEST).join("tests/errors").join(format!("{}.agl", name));
        let f = dir.join(format!("{}.agl", name));
        std::fs::copy(&src, &f).unwrap();
        let orig = read(&f);
        let (code, out, _) = agl_in(&dir, &["fix", s(&f), "--dry-run", "--json"], None);
        assert_eq!(code, 0, "{}: {}", name, out);
        assert_eq!(read(&f), orig, "--dry-run must not write");
        let (code, out, _) = agl_in(&dir, &["fix", s(&f), "--json"], None);
        assert_eq!(code, 0, "{}: {}", name, out);
        let j = parse(&out);
        assert!(!get(&j, "applied").as_array().unwrap().is_empty(), "{}: {}", name, out);
        assert_eq!(get(&j, "errors").as_i64(), Some(0));
        assert_ne!(read(&f), orig);
        assert!(read(&f).starts_with(orig.lines().next().unwrap()), "the first line (a comment) is preserved");
        let (code, _, err) = agl_in(&dir, &["check", s(&f)], None);
        assert_eq!(code, 0, "{} still fails after fix: {}", name, err);
    }
    // Files without fixes are left alone and the errors are reported.
    let f = dir.join("shadowing.agl");
    std::fs::copy(Path::new(MANIFEST).join("tests/errors/shadowing.agl"), &f).unwrap();
    let orig = read(&f);
    let (code, out, _) = agl_in(&dir, &["fix", s(&f), "--json"], None);
    assert_eq!(code, 1);
    let j = parse(&out);
    assert_eq!(get(&j, "applied").as_array().unwrap().len(), 0);
    assert!(get(&j, "errors").as_i64().unwrap() > 0);
    assert_eq!(read(&f), orig);
}

#[test]
fn fix_runs_several_rounds_and_keeps_comments() {
    let dir = sandbox("fix-rounds", &[]);
    let f = dir.join("multi.agl");
    let text = "module multi\nuse std.io\nuse std.fs\nuse std.list\n\n// A comment that must survive.\nfn save(path: Str, text: Str) -> Unit {\n  io.print(\"saving {path}\")\n  let _ = fs.write(path, text: text)\n}\n\nfn count(xs: List[Int]) -> Int {\n  xs.len()\n}\n\nfn f(s: String, n: int) -> Int { n }\n";
    std::fs::write(&f, text).unwrap();
    let (code, out, _) = agl_in(&dir, &["fix", "multi.agl", "--json"], None);
    assert_eq!(code, 0, "{}", out);
    let j = parse(&out);
    // The two missing effects insert at the same point: one per round.
    assert_eq!(get(&j, "rounds").as_i64(), Some(2));
    assert_eq!(get(&j, "applied").as_array().unwrap().len(), 6);
    let expected = text
        .replace("-> Unit {", "-> Unit with io + fs {")
        .replace("text: text", "content: text")
        .replace("xs.len()", "list.len(xs)")
        .replace("s: String, n: int", "s: Str, n: Int");
    assert_eq!(read(&f), expected);
}

// ----------------------------------------------------------------------
// hash
// ----------------------------------------------------------------------

#[test]
fn hash_separates_interface_from_bodies() {
    let dir = sandbox("hash", &["shapes"]);
    let hashes = |dir: &Path| {
        let (code, out, _) = agl_in(dir, &["hash", "shapes/main.agl", "--json"], None);
        assert_eq!(code, 0);
        let j = parse(&out);
        let m = get(&j, "modules").as_array().unwrap().iter().find(|m| get(m, "module").as_str() == Some("geometry.shapes")).unwrap().clone();
        let area = get(&m, "items").as_array().unwrap().iter().find(|i| get(i, "name").as_str() == Some("area")).unwrap().clone();
        (get(&m, "interface").clone(), get(&area, "hash").clone(), get(&get(&m, "items").as_array().unwrap()[0], "hash").clone())
    };
    let (iface0, area0, point0) = hashes(&dir);
    let lib = dir.join("shapes/geometry/shapes.agl");
    // A body-only change: the definition hash changes, the interface does not.
    std::fs::write(&lib, read(&lib).replace("3.141592653589793 * r * r", "r * r * 3.141592653589793")).unwrap();
    let (iface1, area1, point1) = hashes(&dir);
    assert_eq!(iface0, iface1);
    assert_ne!(area0, area1);
    assert_eq!(point0, point1);
    // A signature change: the interface changes.
    std::fs::write(&lib, read(&lib).replace("ensures result >= 0.0", "ensures result >= 0.0 and result < 1000000.0")).unwrap();
    let (iface2, _, _) = hashes(&dir);
    assert_ne!(iface1, iface2);
}

// ----------------------------------------------------------------------
// MCP server
// ----------------------------------------------------------------------

fn mcp_session(root: &Path, requests: &[String]) -> Vec<Json> {
    let mut input = requests.join("\n");
    input.push('\n');
    let (code, out, err) = agl_in(Path::new(MANIFEST), &["mcp", "--root", s(root)], Some(&input));
    assert_eq!(code, 0, "{}", err);
    out.lines().map(|l| Json::parse(l).unwrap_or_else(|e| panic!("stdout must carry only JSON-RPC messages: {}: {}", e, l))).collect()
}

fn call(id: i64, tool: &str, args: Json) -> String {
    Json::obj(vec![
        ("jsonrpc", Json::str("2.0")),
        ("id", id.into()),
        ("method", Json::str("tools/call")),
        ("params", Json::obj(vec![("name", Json::str(tool)), ("arguments", args)])),
    ])
    .to_string()
}

fn by_id(resps: &[Json], id: i64) -> &Json {
    resps.iter().find(|r| r.get("id").and_then(|i| i.as_i64()) == Some(id)).unwrap_or_else(|| panic!("no response {}", id))
}

fn tool_text(resp: &Json) -> (String, bool) {
    let r = get(resp, "result");
    let text = get(&get(r, "content").as_array().unwrap()[0], "text").as_str().unwrap().to_string();
    (text, get(r, "isError").as_bool().unwrap())
}

#[test]
fn mcp_server_smoke() {
    let dir = sandbox("mcp", &["shapes"]);
    let path = |p: &str| Json::str(p);
    let reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string(),
        call(3, "agl_check", Json::obj(vec![("path", path("shapes/main.agl"))])),
        call(4, "agl_rename", Json::obj(vec![("path", path("shapes/main.agl")), ("name", path("area")), ("new_name", path("surface"))])),
        call(5, "agl_check", Json::obj(vec![("path", path("shapes/main.agl"))])),
        call(6, "agl_run", Json::obj(vec![("path", path("shapes/main.agl"))])),
        call(7, "agl_check", Json::obj(vec![("path", path("../outside.agl"))])),
        r#"{"jsonrpc":"2.0","id":8,"method":"no/such/method"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#.to_string(),
        call(10, "agl_users", Json::obj(vec![("path", path("shapes/main.agl")), ("name", path("surface"))])),
        call(11, "agl_replace_definition", Json::obj(vec![("path", path("shapes/main.agl")), ("name", path("main")), ("source", path("fn main() -> Unit {\n  io.print(\"x\")\n}")), ("atomic", true.into())])),
        call(12, "agl_test", Json::obj(vec![("path", path("shapes/main.agl"))])),
        call(13, "no_such_tool", Json::obj::<&str>(vec![])),
        call(14, "agl_effects", Json::obj(vec![("path", path("shapes/main.agl")), ("name", path("surface"))])),
        call(15, "agl_sig", Json::obj(vec![("target", path("std.list"))])),
        call(16, "agl_card", Json::obj::<&str>(vec![])),
        call(17, "agl_explain", Json::obj(vec![("code", path("E0401"))])),
        "{not json".to_string(),
    ];
    std::fs::write(dir.parent().unwrap().join("outside.agl"), "module outside\n").unwrap();
    let resps = mcp_session(&dir, &reqs);
    // One response per request (none for the notification).
    assert_eq!(resps.len(), reqs.len() - 1);
    assert!(resps.iter().all(|r| get(r, "jsonrpc").as_str() == Some("2.0")));

    let init = get(by_id(&resps, 1), "result");
    assert_eq!(get(init, "protocolVersion").as_str(), Some("2025-06-18"));
    assert!(matches!(get(get(init, "capabilities"), "tools"), Json::Obj(_)));
    assert_eq!(get(get(init, "serverInfo"), "name").as_str(), Some("agl"));

    let tools = get(get(by_id(&resps, 2), "result"), "tools").as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| get(t, "name").as_str().unwrap()).collect();
    for n in [
        "agl_check", "agl_test", "agl_run", "agl_sig", "agl_context", "agl_users", "agl_effects", "agl_explain", "agl_card", "agl_fix", "agl_replace_definition", "agl_add_definition", "agl_delete_definition", "agl_rename",
    ] {
        assert!(names.contains(&n), "missing tool {}", n);
    }
    for t in tools {
        let schema = get(t, "inputSchema");
        assert_eq!(get(schema, "type").as_str(), Some("object"));
        assert!(get(t, "description").as_str().unwrap().len() > 40);
    }

    let (text, is_err) = tool_text(by_id(&resps, 3));
    assert!(!is_err);
    assert_eq!(text, "{\"kind\":\"summary\",\"errors\":0}");

    let (text, is_err) = tool_text(by_id(&resps, 4));
    assert!(!is_err, "{}", text);
    let j = parse(&text);
    assert_eq!(get(&j, "applied").as_bool(), Some(true));
    assert_eq!(get(&j, "sites").as_i64(), Some(6));
    assert!(read(&dir.join("shapes/main.agl")).contains("use geometry.shapes.{Point, Shape, surface, rect}"));
    assert!(read(&dir.join("shapes/geometry/shapes.agl")).contains("pub fn surface(shape: Shape)"));
    assert!(!tool_text(by_id(&resps, 5)).1);

    let (text, is_err) = tool_text(by_id(&resps, 6));
    assert!(!is_err, "{}", text);
    let j = parse(&text);
    assert_eq!(get(&j, "status").as_str(), Some("ok"));
    assert_eq!(get(&j, "stdout").as_str(), Some(read(&Path::new(MANIFEST).join("examples/shapes/expected.txt")).as_str()));

    let (text, is_err) = tool_text(by_id(&resps, 7));
    assert!(is_err && text.contains("outside the server root"), "{}", text);

    assert_eq!(get(get(by_id(&resps, 8), "error"), "code").as_i64(), Some(-32601));
    assert_eq!(get(by_id(&resps, 9), "result"), &Json::Obj(vec![]));

    let (text, _) = tool_text(by_id(&resps, 10));
    assert_eq!(get(&parse(&text), "count").as_i64(), Some(5));

    let (text, is_err) = tool_text(by_id(&resps, 11));
    assert!(is_err, "an atomic edit that adds an error is rolled back: {}", text);
    assert_eq!(get(&parse(&text), "rolled_back").as_bool(), Some(true));
    assert!(read(&dir.join("shapes/main.agl")).contains("-> Unit with io {"));

    let (text, is_err) = tool_text(by_id(&resps, 12));
    assert!(!is_err, "{}", text);
    assert!(text.ends_with("{\"kind\":\"summary\",\"passed\":2,\"failed\":0}"), "{}", text);

    assert_eq!(get(get(by_id(&resps, 13), "error"), "code").as_i64(), Some(-32602));
    let (text, _) = tool_text(by_id(&resps, 14));
    assert_eq!(get(&parse(&text), "pure").as_bool(), Some(true));
    assert!(tool_text(by_id(&resps, 15)).0.contains("fn map[T, U]"));
    assert!(tool_text(by_id(&resps, 16)).0.starts_with("# AGL language card"));
    assert!(!tool_text(by_id(&resps, 17)).1);
    let parse_err = resps.iter().find(|r| r.get("id") == Some(&Json::Null)).unwrap();
    assert_eq!(get(get(parse_err, "error"), "code").as_i64(), Some(-32700));
}

#[test]
fn mcp_run_captures_output_and_panics() {
    let dir = sandbox("mcp-run", &[]);
    std::fs::write(
        dir.join("main.agl"),
        "module main\nuse std.io\nuse std.env\nuse std.list\n\nfn half(n: Int) -> Int\n  requires n % 2 == 0\n{\n  n / 2\n}\n\nfn main() -> Unit with io + env {\n  io.print(\"args: {list.len(env.args())}\")\n  io.eprint(\"to stderr\")\n  let line = io.read_line()\n  io.print(\"stdin: {line}\")\n  io.print(\"{half(3)}\")\n}\n",
    )
    .unwrap();
    let reqs = vec![call(1, "agl_run", Json::obj(vec![("path", Json::str("main.agl")), ("args", Json::strs(["a", "b"]))]))];
    let resps = mcp_session(&dir, &reqs);
    let (text, is_err) = tool_text(by_id(&resps, 1));
    assert!(is_err);
    let j = parse(&text);
    assert_eq!(get(&j, "status").as_str(), Some("panic"));
    assert_eq!(get(&j, "stdout").as_str(), Some("args: 2\nstdin: None\n"));
    assert_eq!(get(&j, "stderr").as_str(), Some("to stderr\n"));
    assert_eq!(get(get(&j, "panic"), "code").as_str(), Some("R0201"), "{}", text);
}
