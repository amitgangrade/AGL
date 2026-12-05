//! End-to-end tests: every example must check, run and pass its tests, and
//! every file in tests/errors must produce the diagnostic code it expects.

use std::path::Path;
use std::process::Command;

fn agl(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_agl")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().expect("run agl");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

#[test]
fn examples_run_and_match_expected_output() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut count = 0;
    for entry in std::fs::read_dir(&root).unwrap() {
        let dir = entry.unwrap().path();
        let main = dir.join("main.agl");
        if !main.exists() {
            continue;
        }
        count += 1;
        let m = main.to_str().unwrap();
        let (code, stdout, stderr) = agl(&["run", m]);
        assert_eq!(code, 0, "run {} failed:\n{}{}", m, stdout, stderr);
        let expected = dir.join("expected.txt");
        if expected.exists() {
            assert_eq!(stdout, std::fs::read_to_string(&expected).unwrap(), "output of {}", m);
        }
        let (code, stdout, stderr) = agl(&["test", m]);
        assert_eq!(code, 0, "tests of {} failed:\n{}{}", m, stdout, stderr);
    }
    assert!(count >= 4);
}

#[test]
fn error_files_report_expected_codes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/errors");
    let mut count = 0;
    for entry in std::fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let Some(code) = text.lines().next().and_then(|l| l.strip_prefix("// expect: ")) else { continue };
        count += 1;
        let (status, stdout, _) = agl(&["check", path.to_str().unwrap(), "--json"]);
        assert_eq!(status, 1, "{} should fail to check", path.display());
        assert!(stdout.contains(&format!("\"code\":\"{}\"", code.trim())), "{}: expected {}, got:\n{}", path.display(), code, stdout);
        for line in stdout.lines() {
            assert!(line.starts_with('{') && line.ends_with('}'), "invalid JSON line: {}", line);
        }
    }
    assert!(count >= 20);
}

#[test]
fn runtime_failures_are_structured() {
    let (code, stdout, _) = agl(&["test", "tests/runtime/contracts.agl", "--json"]);
    assert_eq!(code, 2);
    assert!(stdout.contains("\"code\":\"R0201\""), "{}", stdout);
    assert!(stdout.contains("\"code\":\"R0202\""), "{}", stdout);
    assert!(stdout.contains("\"code\":\"R0204\""), "{}", stdout);
    assert!(stdout.contains("\"code\":\"R0101\""), "{}", stdout);
    assert!(stdout.contains("\"passed\":1,\"failed\":4"), "{}", stdout);
}

#[test]
fn sig_and_context_views() {
    let (code, out, _) = agl(&["sig", "examples/shapes/geometry/shapes.agl"]);
    assert_eq!(code, 0);
    assert!(out.contains("pub fn area(shape: Shape) -> Float"));
    assert!(!out.contains("3.141592653589793"), "sig must not include bodies");
    let (code, out, _) = agl(&["context", "examples/inventory/main.agl", "take"]);
    assert_eq!(code, 0);
    assert!(out.contains("enum StockError"));
    assert!(out.contains("std.map.get"));
    assert!(out.contains("main.fulfil"), "used-by section: {}", out);
    let (code, out, _) = agl(&["sig", "std.list"]);
    assert_eq!(code, 0);
    assert!(out.contains("fn map[T, U]"));
}
