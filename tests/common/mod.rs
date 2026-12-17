//! Helpers shared by the gate tests: throwaway git repositories and the binary.
#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

pub fn git_cmd(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com");
    c
}

/// Run git, assert success, print stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let o = git_cmd(dir).args(args).output().unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Run git without asserting.
pub fn git_try(dir: &Path, args: &[&str]) -> Output {
    git_cmd(dir).args(args).output().unwrap()
}

pub fn vouch_bin(bin: &Path, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .args(args)
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
}

pub fn vouch(dir: &Path, args: &[&str]) -> Output {
    vouch_bin(&assert_cmd::cargo::cargo_bin("vouch"), dir, args)
}

pub fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

pub fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

pub const CONFIG: &str = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"true\"\ninputs = [\"docs/**\", \"src/**\"]\n";

pub fn write(d: &Path, rel: &str, text: &str) {
    let p = d.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A repository on `main` with its first commit made before the hooks.
pub fn bare_start() -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    // Quick commits under load, with git's background maintenance on, have
    // lost objects for good. `maintenance.auto=false` stops it; `gc.auto=0`
    // alone does not.
    git(d, &["config", "maintenance.auto", "false"]);
    git(d, &["config", "gc.auto", "0"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "one");
    write(d, "docs/d.md", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

/// The same with the hooks installed.
pub fn setup() -> TempDir {
    let t = bare_start();
    let o = vouch(t.path(), &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    t
}

/// A commit on a new branch `name` with `src/a.txt` set to `text`; its
/// checks have passed when `passed`. Returns the commit and leaves the
/// repository on `main`.
pub fn branch_commit(d: &Path, name: &str, text: &str, passed: bool) -> String {
    git(d, &["checkout", "-q", "-b", name, "main"]);
    write(d, "src/a.txt", text);
    if passed {
        let o = vouch(d, &["run"]);
        assert_eq!(code(&o), 0, "{}", out(&o));
    }
    git(d, &["commit", "-q", "-am", text]);
    let c = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    c
}

pub fn main_at(d: &Path) -> String {
    git(d, &["rev-parse", "main"])
}
