//! The prelude: pure core std modules need no `use`; effectful ones still do.

use std::process::Command;

fn agl(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_agl")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().expect("run agl");
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn core_modules_need_no_import() {
    let (code, out) = agl(&["test", "tests/prelude/main.agl"]);
    assert_eq!(code, 0, "{}", out);
    assert!(out.contains("1 passed, 0 failed"), "{}", out);
}

#[test]
fn python_bools_get_a_fix() {
    let (_, out) = agl(&["check", "tests/prelude/bool.agl", "--json"]);
    assert!(out.contains("E0201") && out.contains("\"replacement\":\"true\""), "{}", out);
}
