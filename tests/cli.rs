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

fn repo(with_config: bool) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "--initial-branch=main"]);
    git(t.path(), &["config", "user.name", "Test"]);
    git(t.path(), &["config", "user.email", "test@example.com"]);
    if with_config {
        std::fs::write(t.path().join("vouch.toml"), "").unwrap();
    }
    t
}

fn vouch() -> Command {
    Command::cargo_bin("vouch").unwrap()
}

#[test]
fn dir_last_works_from_another_cwd() {
    let r = repo(true);
    let other = tempfile::tempdir().unwrap();
    vouch()
        .current_dir(other.path())
        .args(["run", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("no checks configured"));
}

#[test]
fn dir_may_be_a_subdirectory() {
    let r = repo(true);
    std::fs::create_dir(r.path().join("sub")).unwrap();
    vouch()
        .args(["--dir"])
        .arg(r.path().join("sub"))
        .assert()
        .success();
}

#[test]
fn dir_not_last_exits_2() {
    let r = repo(true);
    vouch()
        .args(["run", "--dir"])
        .arg(r.path())
        .arg("--quiet")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--dir"));
}

#[test]
fn missing_vouch_toml_exits_2() {
    let r = repo(false);
    vouch()
        .args(["--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no vouch.toml in"));
}

#[test]
fn non_git_dir_exits_2() {
    let t = tempfile::tempdir().unwrap();
    vouch().args(["--dir"]).arg(t.path()).assert().code(2);
}

#[test]
fn unknown_subcommand_exits_2() {
    vouch().arg("frobnicate").assert().code(2);
}

#[test]
fn status_not_implemented_exits_2() {
    let r = repo(true);
    vouch()
        .args(["status", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr("vouch: status: not implemented yet\n");
}

#[test]
fn help_and_version_exit_0() {
    vouch().arg("--help").assert().success();
    vouch().arg("--version").assert().success();
}
