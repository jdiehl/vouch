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
        .stdout(predicate::str::contains("nothing to run"));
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
fn unimplemented_command_exits_2() {
    let r = repo(true);
    vouch()
        .args(["list", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr("vouch: list: not implemented yet\n");
}

#[test]
fn help_and_version_exit_0() {
    vouch().arg("--help").assert().success();
    vouch().arg("--version").assert().success();
}

const NOT_LAST: &str = "must be the last argument";

#[test]
fn dir_equals_form_not_last_exits_2() {
    let r = repo(true);
    let mut d = std::ffi::OsString::from("--dir=");
    d.push(r.path());
    vouch()
        .arg(d)
        .arg("--quiet")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(NOT_LAST));
}

#[test]
fn dir_equals_form_last_accepted() {
    let r = repo(true);
    let mut d = std::ffi::OsString::from("--dir=");
    d.push(r.path());
    vouch().arg("run").arg(d).assert().success();
}

#[test]
fn repeated_dir_exits_2() {
    let r = repo(true);
    vouch()
        .arg("--dir")
        .arg(r.path())
        .arg("--dir")
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains(NOT_LAST));
}

#[test]
fn dir_before_subcommand_exits_2() {
    let r = repo(true);
    vouch()
        .arg("--dir")
        .arg(r.path())
        .arg("run")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(NOT_LAST));
}

#[test]
fn only_value_that_looks_like_dir_is_not_scanned_as_dir() {
    let r = repo(true);
    vouch()
        .current_dir(r.path())
        .args(["run", "--only=--dir", "X", "--all"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(NOT_LAST).not());
}

#[test]
fn args_after_double_dash_are_positionals() {
    let r = repo(true);
    vouch()
        .current_dir(r.path())
        .args(["which", "--", "--dir", "X", "extra"])
        .assert()
        .code(2)
        .stderr("vouch: which: not implemented yet\n");
}

#[test]
fn files_then_dir_accepted() {
    let r = repo(true);
    vouch()
        .args(["run", "--files", "a", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--files is not implemented yet"));
}

#[test]
fn git_env_does_not_redirect_repo_resolution() {
    let r = repo(true);
    let other = repo(false);
    vouch()
        .env("GIT_DIR", other.path().join(".git"))
        .env("GIT_WORK_TREE", other.path())
        .args(["--dir"])
        .arg(r.path())
        .assert()
        .success();
}

#[test]
fn init_and_doctor_need_no_config_but_a_repo() {
    let r = repo(false);
    vouch()
        .args(["doctor", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr("vouch: doctor: not implemented yet\n");
    vouch()
        .args(["init", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
    let t = tempfile::tempdir().unwrap();
    vouch()
        .args(["init", "--dir"])
        .arg(t.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("not in a git work tree"));
}

#[test]
fn relative_config_resolves_against_dir() {
    let r = repo(false);
    std::fs::write(r.path().join("other.toml"), "").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    vouch()
        .current_dir(elsewhere.path())
        .args(["--config", "other.toml", "--dir"])
        .arg(r.path())
        .assert()
        .success();
}

#[test]
fn missing_config_exits_2() {
    let r = repo(true);
    vouch()
        .args(["--config", "nope.toml", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr("vouch: config nope.toml not found\n");
}

#[test]
fn config_outside_repository_exits_2() {
    let r = repo(true);
    let outside = tempfile::tempdir().unwrap();
    let f = outside.path().join("x.toml");
    std::fs::write(&f, "").unwrap();
    vouch()
        .arg("--config")
        .arg(&f)
        .arg("--dir")
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("is outside the repository"));
}

#[test]
fn top_level_run_options_work_without_run() {
    let r = repo(true);
    vouch()
        .args(["--all", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("nothing to run"));
}

#[test]
fn top_level_run_options_conflict_with_subcommand() {
    let r = repo(true);
    vouch()
        .args(["--all", "status", "--dir"])
        .arg(r.path())
        .assert()
        .code(2);
}

#[cfg(unix)]
#[test]
fn non_utf8_dir_exits_2() {
    use std::os::unix::ffi::OsStrExt;
    let bad = std::ffi::OsStr::from_bytes(b"/nonexistent-\xff\xfe");
    vouch().arg("--dir").arg(bad).assert().code(2);
}
