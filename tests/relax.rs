//! The `--relax=...` rule ablations used by the evaluation: each flag turns
//! exactly one rule off, and the program in tests/relax only passes with all
//! of them.

use std::process::Command;

fn agl(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_agl")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().expect("run agl");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into())
}

fn codes(extra: &[&str]) -> Vec<String> {
    let mut args = vec!["check", "tests/relax/main.agl", "--json"];
    args.extend_from_slice(extra);
    let (_, out) = agl(&args);
    let mut v: Vec<String> = out
        .lines()
        .filter_map(|l| l.split("\"code\":\"").nth(1).map(|r| r[..5].to_string()))
        .collect();
    v.sort();
    v.dedup();
    v
}

#[test]
fn full_language_rejects_every_relaxed_construct() {
    assert_eq!(codes(&[]), ["E0304", "E0342", "E0344", "E0350", "E0401", "E0501", "E0502"]);
}

#[test]
fn each_flag_switches_off_its_rule() {
    let cases: &[(&str, &[&str])] = &[
        ("labels", &["E0304"]),
        ("effects", &["E0401"]),
        ("naming", &["E0501"]),
        ("shadowing", &["E0502"]),
        ("methods", &["E0342", "E0344", "E0350"]),
    ];
    let all = codes(&[]);
    for (flag, gone) in cases {
        let arg = format!("--relax={}", flag);
        let got = codes(&[&arg]);
        let want: Vec<String> = all.iter().filter(|c| !gone.contains(&c.as_str())).cloned().collect();
        assert_eq!(got, want, "--relax={}", flag);
    }
}

#[test]
fn relaxed_program_runs_its_tests() {
    let (code, out) = agl(&["test", "tests/relax/main.agl", "--relax=all"]);
    assert_eq!(code, 0, "{}", out);
    assert!(out.contains("1 passed, 0 failed"), "{}", out);
}

#[test]
fn no_fixes_strips_fixes_and_unknown_rules_are_errors() {
    let (_, with) = agl(&["check", "tests/relax/main.agl", "--json"]);
    let (_, without) = agl(&["check", "tests/relax/main.agl", "--json", "--no-fixes"]);
    assert!(with.contains("\"fix\":{"));
    assert!(!without.contains("\"fix\":{"));
    assert_eq!(agl(&["check", "tests/relax/main.agl", "--relax=bogus"]).0, 1);
}
