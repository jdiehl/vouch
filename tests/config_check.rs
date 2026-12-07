use assert_cmd::Command;
use predicates::prelude::*;
use std::path::Path;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

fn repo_with(config: &str) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "--initial-branch=main"]);
    git(t.path(), &["config", "user.name", "Test"]);
    git(t.path(), &["config", "user.email", "test@example.com"]);
    std::fs::write(t.path().join("vouch.toml"), config).unwrap();
    std::fs::write(t.path().join("a.go"), "package a\n").unwrap();
    git(t.path(), &["add", "."]);
    t
}

fn vouch() -> Command {
    Command::cargo_bin("vouch").unwrap()
}

const OK: &str = "[check.fmt]\nrun = \"true\"\ninputs = [\"**/*.go\"]\n\n[check.t]\nrun = \"true\"\nafter = [\"fmt\"]\n";

#[test]
fn ok_reports_check_count() {
    let r = repo_with(OK);
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout("vouch: config ok (2 checks)\n")
        .stderr("");
}

#[test]
fn ok_json() {
    let r = repo_with(OK);
    vouch()
        .args(["config", "check", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout(
            "{\"command\":\"config\",\"message\":\"config ok (2 checks)\",\"ok\":true,\"version\":1}\n",
        );
}

#[test]
fn unknown_key_exits_1() {
    let r = repo_with("[check.a]\nrun = \"true\"\nbogus = 1\n");
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout("")
        .stderr(
            predicate::str::starts_with("vouch: vouch.toml: ")
                .and(predicate::str::contains("bogus")),
        );
}

#[test]
fn cycle_exits_1_naming_it() {
    let r = repo_with(
        "[check.a]\nrun = \"true\"\nafter = [\"b\"]\n[check.b]\nrun = \"true\"\nafter = [\"a\"]\n",
    );
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stderr("vouch: vouch.toml: after cycle: a -> b -> a\n");
}

#[test]
fn problem_json_shape() {
    let r = repo_with("[run]\njobs = 0\n");
    vouch()
        .args(["config", "check", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout(predicate::str::starts_with(
            "{\"command\":\"config\",\"message\":\"vouch.toml: [run] jobs",
        ))
        .stdout(predicate::str::contains("\"ok\":false"));
}

#[test]
fn bad_glob_names_the_check() {
    let r = repo_with("[check.a]\nrun = \"true\"\ninputs = [\"src/**.rs\"]\n");
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stderr(
            "vouch: vouch.toml: check a: invalid glob src/**.rs: ** must be a whole path segment\n",
        );
}

#[test]
fn global_unmatched_input_warns() {
    let r = repo_with("[global]\ninputs = [\"go.sum\"]\n");
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stderr("vouch: warning: [global]: input go.sum matches no file\n");
}

#[test]
fn awkward_file_names_are_listed_unquoted() {
    let r = repo_with("[check.a]\nrun = \"true\"\ninputs = [\"we ird/\\\"q\\\".go\"]\n");
    std::fs::create_dir(r.path().join("we ird")).unwrap();
    std::fs::write(r.path().join("we ird").join("\"q\".go"), "x").unwrap();
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stderr("");
}

#[test]
fn json_usage_errors_print_the_error_object() {
    let r = repo_with(OK);
    let out = vouch()
        .args(["config", "check", "--json", "--dir"])
        .arg(r.path())
        .arg("extra")
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["exit"], 2);
    assert_eq!(v["command"], "config");
    assert_eq!(v["version"], 1);

    // A clap usage error under --json.
    let out = vouch()
        .args(["--json", "--bogus"])
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["exit"], 2);
    assert_eq!(v["command"], "vouch");
}

#[test]
fn unmatched_input_warns_but_passes() {
    let r = repo_with("[check.a]\nrun = \"true\"\ninputs = [\"**/*.go\", \"nothing/**\"]\n");
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout("vouch: config ok (1 checks)\n")
        .stderr("vouch: warning: check a: input nothing/** matches no file\n");
}

#[test]
fn run_fails_on_invalid_config() {
    let r = repo_with("[check.a]\nrun = \"true\"\ntimeout = \"soon\"\n");
    vouch()
        .args(["run", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "vouch.toml: check a: invalid timeout",
        ));
}

#[test]
fn example_config_of_the_spec_is_ok() {
    let r = repo_with(
        r#"
[run]
jobs = "auto"
fail_fast = false
[global]
inputs = ["go.mod", "go.sum", "web/pnpm-lock.yaml", "rust-toolchain.toml"]
[env]
GOFLAGS = true
[versions]
go = "go version"
node = "node --version"
[gate]
branch = "main"
direct_paths = ["docs/**", "*.md"]
[check.fmt]
run = "test -z \"$(gofmt -l .)\""
inputs = ["**/*.go"]
on_file = "gofmt -l {file}"
[check.go-test]
run = "go test ./..."
inputs = ["**/*.go", "go.mod", "testdata/**", "!**/*_gen.go"]
timeout = "10m"
retries = 1
weight = 4
after = ["fmt"]
[check.arch]
run = "scripts/check-arch"
inputs = ["internal/**/*.go"]
[check.scripts-test]
run = "scripts/run-script-tests"
inputs = ["scripts/**"]
computed = "grep -lE 'scripts/' scripts/test-*"
not_with = ["go-test"]
[check.e2e]
run = "pnpm --dir web exec playwright test"
inputs = ["web/**", "!web/**/*.md"]
manual = true
exclusive = true
require = "test $(df -k . | awk 'NR==2{print $4}') -gt 2000000"
"#,
    );
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout("vouch: config ok (5 checks)\n");
}
