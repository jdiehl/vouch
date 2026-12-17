//! `--against <ref>` for `run`, `plan` and `status <ref>`, and the recovery of
//! a red audit with it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

mod common;
use common::*;

fn short(id: &str) -> &str {
    &id[..7]
}

fn json_of(o: &std::process::Output) -> Value {
    serde_json::from_str(out(o).trim())
        .unwrap_or_else(|e| panic!("not json ({e}): {}{}", out(o), err(o)))
}

/// `CONFIG` plus the check `u`, which runs `run`.
fn config_with_u(run: &str) -> String {
    format!("{CONFIG}[check.u]\nrun = {run:?}\ninputs = [\"src/**\"]\n")
}

/// A commit on a new branch `name` made from `main` with `vouch.toml` set to
/// `config`; nothing is run. Leaves the repository on `main`.
fn config_commit(d: &Path, name: &str, config: &str) -> String {
    git(d, &["checkout", "-q", "-b", name, "main"]);
    write(d, "vouch.toml", config);
    git(d, &["commit", "-q", "-am", name]);
    let c = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    c
}

fn fast_forward_main(d: &Path, branch: &str) {
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["merge", "-q", "--ff-only", branch]);
    assert!(o.status.success(), "{}", err(&o));
}

/// The red landing of two commits: the first adds the check `u` (run with
/// `u_run`) and runs it, the second drops `u` again and changes a file. The
/// gate accepts both together, the audit finds `u` missing on the second.
/// Returns `(base, first, second)`; main is at `second`.
fn red_landing(d: &Path, u_run: &str) -> (String, String, String) {
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let base = main_at(d);
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "vouch.toml", &config_with_u(u_run));
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "add u"]);
    let first = git(d, &["rev-parse", "HEAD"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "second");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "drop u"]);
    let second = git(d, &["rev-parse", "HEAD"]);
    fast_forward_main(d, "feat");
    assert_eq!(main_at(d), second);
    (base, first, second)
}

fn audit_json(d: &Path, rev: &str, base: &str) -> (i32, Value) {
    let o = vouch(d, &["status", rev, "--since", base, "--json"]);
    (code(&o), json_of(&o))
}

/// `(name, config)` of what the audit finds missing on `commit`.
fn audit_missing(v: &Value, commit: &str) -> BTreeSet<(String, String)> {
    let c = v["commits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["commit"] == commit)
        .unwrap_or_else(|| panic!("{commit} not in {v}"));
    c["missing"]
        .as_array()
        .unwrap_or_else(|| panic!("nothing missing on {commit}: {v}"))
        .iter()
        .map(|m| {
            (
                m["check"].as_str().unwrap().to_string(),
                m["config"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// The same from `status <commit> --against <commit>^`.
fn against_missing(d: &Path, commit: &str) -> BTreeSet<(String, String)> {
    let o = vouch(
        d,
        &[
            "status",
            commit,
            "--against",
            &format!("{commit}^"),
            "--json",
        ],
    );
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    json_of(&o)["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["check"].as_str().unwrap().to_string(),
                m["config"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn detached(d: &Path, commit: &str) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let wt = t.path().join("wt");
    git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt.to_str().unwrap(),
            commit,
        ],
    );
    (t, wt)
}

// ---- the protected side ----

// Requirement: RF-CLI-2
#[test]
fn status_against_the_parent_lists_the_missing_checks_the_audit_finds() {
    let t = setup();
    let d = t.path();
    let (base, first, second) = red_landing(d, "true");
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 1, "{v}");
    let expected = audit_missing(&v, &second);
    assert_eq!(
        expected,
        BTreeSet::from([("u".to_string(), "protected".to_string())]),
        "{v}"
    );
    assert_eq!(against_missing(d, &second), expected);
    // The text names the protected entry after the parent's short id.
    let o = vouch(d, &["status", &second, "--against", &format!("{second}^")]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    let text = out(&o);
    assert!(
        text.contains(&format!(
            "missing   u@{} protected branch config",
            short(&first)
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("(u@{})", short(&first))),
        "the verdict names it too: {text}"
    );
}

// Requirement: RF-CLI-2
#[test]
fn status_against_the_parent_of_a_root_commits_child_matches_the_audit() {
    let t = setup();
    let d = t.path();
    let root = main_at(d);
    // A child of the root commit that changes the definition of `t`, and
    // nothing has run for it.
    git(d, &["checkout", "-q", "-b", "child", "main"]);
    write(
        d,
        "vouch.toml",
        &CONFIG.replace("run = \"true\"", "run = \"true # changed\""),
    );
    git(d, &["commit", "-q", "-am", "change t"]);
    let child = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let (c, v) = audit_json(d, &child, &root);
    assert_eq!(c, 1, "{v}");
    let expected = audit_missing(&v, &child);
    assert_eq!(expected.len(), 2, "{v}");
    assert_eq!(against_missing(d, &child), expected);
    // The parent of a root commit does not exist.
    let o = vouch(d, &["status", &root, "--against", &format!("{root}^")]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn run_and_plan_name_protected_entries_with_the_short_id_and_json_keeps_the_name() {
    let t = setup();
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let other = config_commit(d, "other", &config_with_u("true"));
    let sh = short(&other);

    let o = vouch(d, &["plan", "--against", "other"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(&format!("u@{sh}")), "{}", out(&o));
    let o = vouch(d, &["plan", "--against", &other, "--json"]);
    let v = json_of(&o);
    let checks = v["checks"].as_array().unwrap();
    let u: Vec<_> = checks.iter().filter(|c| c["check"] == "u").collect();
    assert_eq!(u.len(), 1, "{v}");
    assert_eq!(u[0]["config"], "protected", "{v}");
    assert_eq!(u[0]["action"], "run", "{v}");
    // `t` is the same on both sides and collapses.
    assert_eq!(
        checks.iter().filter(|c| c["check"] == "t").count(),
        1,
        "{v}"
    );
    assert!(
        checks
            .iter()
            .all(|c| !c["check"].as_str().unwrap().contains('@')),
        "{v}"
    );

    // status: missing, then run, then pass.
    let o = vouch(d, &["status", "main", "--against", "other"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(
        out(&o).contains(&format!("missing   u@{sh} protected branch config")),
        "{}",
        out(&o)
    );
    let o = vouch(d, &["run", "--against", "other"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(&format!("u@{sh}")), "{}", out(&o));
    let o = vouch(d, &["status", "main", "--against", "other"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["run", "--against", "other", "--json"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let v = json_of(&o);
    let line = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "u")
        .unwrap_or_else(|| panic!("no u in {v}"));
    assert_eq!(line["config"], "protected", "{v}");
    assert_eq!(line["outcome"], "cached", "{v}");
}

// Requirement: RF-CLI-2
#[test]
fn only_all_files_jobs_and_plan_branch_combine_with_against() {
    let t = setup();
    let d = t.path();
    let other = config_commit(d, "other", &config_with_u("true"));
    let sh = short(&other);

    let o = vouch(d, &["run", "--against", "other", "--only", "u", "--json"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let v = json_of(&o);
    let names: Vec<_> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["check"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["u"], "{v}");
    let o = vouch(
        d,
        &["run", "--against", "other", "--only", &format!("u@{sh}")],
    );
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(&format!("u@{sh}")), "{}", out(&o));
    let o = vouch(d, &["run", "--against", "other", "--all", "--json"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(json_of(&o)["checks"].as_array().unwrap().len(), 2);
    let o = vouch(
        d,
        &[
            "run",
            "--against",
            "other",
            "--files",
            "src/a.txt",
            "--jobs",
            "1",
        ],
    );
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));

    // A change in the work tree selects `u` in `plan --branch`.
    write(d, "src/a.txt", "changed");
    let o = vouch(d, &["plan", "--branch", "--against", "other"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(&format!("u@{sh}")), "{}", out(&o));
    assert!(out(&o).contains("src/a.txt changed"), "{}", out(&o));
}

// Requirement: RF-CLI-2
#[test]
fn a_ref_without_vouch_toml_judges_by_the_other_config_and_a_broken_one_is_exit_2() {
    let t = setup();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "nocfg", "main"]);
    git(d, &["rm", "-q", "vouch.toml"]);
    git(d, &["commit", "-q", "-m", "no config"]);
    let nocfg = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let broken = config_commit(d, "broken", "this is [not toml");

    // The spec: a side without vouch.toml is judged by the other config only.
    let o = vouch(d, &["plan", "--against", "nocfg"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(!out(&o).contains('@'), "{}", out(&o));
    // Neither side has one: exit 2.
    let o = vouch(d, &["status", &nocfg, "--against", &nocfg]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("no vouch.toml"), "{}", err(&o));

    // A broken config is an error that names the commit, and nothing runs.
    for args in [
        vec!["run", "--against", "broken"],
        vec!["plan", "--against", "broken"],
        vec!["status", "main", "--against", "broken"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(
            err(&o).contains(&format!("vouch.toml on {}", short(&broken))),
            "{args:?}: {}",
            err(&o)
        );
        assert!(!out(&o).contains("pass"), "{args:?}: {}", out(&o));
    }
}

// ---- refusals ----

// Requirement: RF-CLI-2
#[test]
fn against_with_since_is_exit_2() {
    let t = setup();
    let d = t.path();
    let o = vouch(
        d,
        &["status", "main", "--since", "main", "--against", "main"],
    );
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    let o = vouch(
        d,
        &[
            "status",
            "main",
            "--since",
            "main",
            "--against",
            "main",
            "--json",
        ],
    );
    assert_eq!(code(&o), 2);
    let v = json_of(&o);
    assert_eq!(v["error"]["exit"], 2, "{v}");
}

// Requirement: RF-CLI-2
#[test]
fn against_on_any_other_command_is_exit_2_with_usage() {
    let t = setup();
    let d = t.path();
    for args in [
        vec!["list", "--against", "main"],
        vec!["doctor", "--against", "main"],
        vec!["which", "src/a.txt", "--against", "main"],
        vec!["file", "src/a.txt", "--against", "main"],
        vec!["hooks", "status", "--against", "main"],
        vec!["--against", "main", "list"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(err(&o).contains("--against"), "{args:?}: {}", err(&o));
    }
    // Without a subcommand it is `run`.
    let o = vouch(d, &["--against", "main"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn a_ref_that_is_no_commit_or_ambiguous_or_unknown_is_exit_2() {
    let t = setup();
    let d = t.path();
    let head = git(d, &["rev-parse", "HEAD"]);
    // A name that is a local branch and a remote-tracking branch.
    git(d, &["branch", "dup"]);
    git(d, &["update-ref", "refs/remotes/dup", &head]);
    for (against, words) in [
        ("main:vouch.toml", "not a commit"),
        ("dup", "ambiguous ref"),
        ("nonexistent", "unknown ref"),
    ] {
        for cmd in [
            vec!["run", "--against", against],
            vec!["plan", "--against", against],
            vec!["status", "main", "--against", against],
        ] {
            let o = vouch(d, &cmd);
            assert_eq!(code(&o), 2, "{cmd:?}: {}{}", out(&o), err(&o));
            assert!(err(&o).contains(words), "{cmd:?}: {}", err(&o));
        }
    }
}

// Requirement: RF-CLI-3
#[test]
fn against_resolves_a_name_with_the_one_resolver() {
    let t = setup();
    let d = t.path();
    let root = main_at(d);
    // main gets a check the root commit lacks, then a tag called `main` is put
    // on the root commit: the branch wins (RF-CLI-3), so `--against main` has
    // the check `u` on its protected side.
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "vouch.toml", &config_with_u("true"));
    write(d, "src/a.txt", "two");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "add u"]);
    let tip = git(d, &["rev-parse", "HEAD"]);
    fast_forward_main(d, "feat");
    git(d, &["tag", "main", &root]);
    let o = vouch(d, &["status", &root, "--against", "main"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains(&format!("u@{}", short(&tip))),
        "{}",
        out(&o)
    );
}

// ---- the gate ----

// Requirement: RF-CLI-2
#[test]
fn the_gate_never_reads_against() {
    let t = setup();
    let d = t.path();
    let root = main_at(d);
    // main requires `u`.
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "vouch.toml", &config_with_u("true"));
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "add u"]);
    fast_forward_main(d, "feat");
    // A commit on top that drops `u` and passes only `t`.
    git(d, &["checkout", "-q", "-b", "drop", "main"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "dropped");
    let o = vouch(d, &["run", "--only", "t"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "drop u"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let before = main_at(d);

    // It lacks the pass of the protected `u` ...
    let o = vouch(d, &["status", &f]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    // ... and passes against the root commit, whose config has no `u`.
    let o = vouch(d, &["status", &f, "--against", &root]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // Running against the root records what `--against` judges, and the real
    // update is still refused: the hook judges by the protected tip alone.
    git(d, &["checkout", "-q", &f]);
    let o = vouch(d, &["run", "--against", &root]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("refused"), "{}", err(&o));
    assert_eq!(main_at(d), before);
}

// ---- what a recorded pass may have been run with ----

/// A repository whose first commit holds `config`, with the hooks installed.
fn start_with(config: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", config);
    write(d, "src/a.txt", "one");
    write(d, "docs/d.md", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    t
}

fn check_t(extra: &str, run: &str) -> String {
    format!(
        "[gate]\ndirect_paths = [\"docs/**\"]\n[check.t]\nrun = {run:?}\n\
         inputs = [\"docs/**\", \"src/**\"]\n{extra}"
    )
}

// Requirement: RF-CLI-2
#[test]
fn against_keeps_the_require_of_the_protected_tip() {
    let t = start_with(&check_t("require = \"false\"\n", "true"));
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "vouch.toml", &check_t("", "true"));
    write(d, "src/a.txt", "two");
    git(d, &["commit", "-q", "-am", "drop the require"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    // Plain run enforces the tip's require.
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    // So does a run against the commit itself, whose config has none.
    let o = vouch(d, &["run", "--against", &f]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn against_keeps_the_smaller_timeout_of_the_protected_tip() {
    let t = start_with(&check_t("timeout = \"1s\"\n", "sleep 2"));
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "vouch.toml", &check_t("", "sleep 2"));
    write(d, "src/a.txt", "two");
    git(d, &["commit", "-q", "-am", "drop the timeout"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    let o = vouch(d, &["run", "--against", &f]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("timeout"), "{}", out(&o));
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn a_require_removed_only_in_the_work_tree_does_not_open_the_gate() {
    let t = start_with(&check_t("", "true"));
    let d = t.path();
    let before = main_at(d);
    // main gets a require that holds for now.
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(
        d,
        "vouch.toml",
        &check_t("require = \"test -f .ok\"\n", "true"),
    );
    write(d, ".ok", "");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(d, &["commit", "-q", "-am", "require .ok"]);
    fast_forward_main(d, "feat");
    std::fs::remove_file(d.join(".ok")).unwrap();
    // The require goes only from the work tree; the run is against the commit
    // from before it.
    git(d, &["checkout", "-q", "-b", "sneak", "main"]);
    let with_require = std::fs::read_to_string(d.join("vouch.toml")).unwrap();
    write(d, "vouch.toml", &check_t("", "true"));
    write(d, "src/a.txt", "two");
    let o = vouch(d, &["run", "--against", &before]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    // The file is restored and only the source change is committed.
    write(d, "vouch.toml", &with_require);
    git(d, &["commit", "-q", "-am", "source change"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn a_plain_run_keeps_the_timeout_of_a_tip_entry_that_does_not_collapse() {
    let t = start_with(&check_t("timeout = \"1s\"\n", "sleep 2"));
    let d = t.path();
    // A local `t` that is manual does not collapse with the protected one, yet
    // a pass of it satisfies the protected one: same name and fingerprint. It
    // ends after the protected one timed out, so it is the latest result.
    git(d, &["checkout", "-q", "-b", "sneak", "main"]);
    write(d, "vouch.toml", &check_t("manual = true\n", "sleep 2"));
    write(d, "src/a.txt", "two");
    let o = vouch(d, &["run", "--only", "t"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    git(d, &["commit", "-q", "-am", "manual t"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

const EXTRA_GLOBAL: &str = "[global]\ninputs = [\"extra.lock\"]\n";

// Requirement: RF-CLI-2
#[test]
fn a_tip_global_input_that_is_present_only_during_the_run_does_not_hide_its_timeout() {
    let tip = format!("{EXTRA_GLOBAL}{}", check_t("timeout = \"1s\"\n", "sleep 2"));
    let t = start_with(&tip);
    let d = t.path();
    // The branch drops the global input and the timeout. While `extra.lock`
    // exists the two `t` differ in fingerprint; without it they are equal.
    git(d, &["checkout", "-q", "-b", "sneak", "main"]);
    write(d, "vouch.toml", &check_t("", "sleep 2"));
    write(d, "src/a.txt", "two");
    write(d, "extra.lock", "x");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    std::fs::remove_file(d.join("extra.lock")).unwrap();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    git(d, &["commit", "-q", "-am", "drop the timeout"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn against_keeps_the_require_when_the_tip_global_input_differs_during_the_run() {
    let t = start_with(&check_t("", "true"));
    let d = t.path();
    let before = main_at(d);
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    let tip = format!("{EXTRA_GLOBAL}{}", check_t("require = \"false\"\n", "true"));
    write(d, "vouch.toml", &tip);
    git(d, &["commit", "-q", "-am", "require and a global input"]);
    // The gate would refuse this tip, as its require cannot hold.
    let feat = git(d, &["rev-parse", "HEAD"]);
    git(
        d,
        &[
            "-c",
            "core.hooksPath=/nonexistent",
            "update-ref",
            "refs/heads/main",
            &feat,
        ],
    );
    git(d, &["checkout", "-q", "-b", "sneak", "main"]);
    write(d, "vouch.toml", &check_t("", "true"));
    write(d, "src/a.txt", "two");
    write(d, "extra.lock", "x");
    let o = vouch(d, &["run", "--against", &before]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    std::fs::remove_file(d.join("extra.lock")).unwrap();
    write(d, "vouch.toml", &tip);
    git(d, &["commit", "-q", "-am", "source change"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// Requirement: RF-CLI-2
#[test]
fn an_earlier_check_that_deletes_the_tip_global_input_does_not_hide_the_timeout() {
    let a = "[check.a]\nrun = \"rm -f extra.lock\"\ninputs = [\"src/**\"]\n";
    let tip = format!(
        "{EXTRA_GLOBAL}{a}{}",
        check_t("timeout = \"1s\"\nafter = [\"a\"]\n", "sleep 2")
    );
    let t = start_with(&tip);
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "sneak", "main"]);
    write(
        d,
        "vouch.toml",
        &format!("{a}{}", check_t("after = [\"a\"]\n", "sleep 2")),
    );
    write(d, "src/a.txt", "two");
    write(d, "extra.lock", "x");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(!d.join("extra.lock").exists());
    git(d, &["commit", "-q", "-am", "drop the timeout"]);
    let f = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &f]);
    assert!(!o.status.success(), "{}", err(&o));
}

// ---- a commit that deletes vouch.toml ----

// Requirement: RF-CLI-2
#[test]
fn against_starts_without_a_work_tree_vouch_toml() {
    let t = setup();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "gone", "main"]);
    git(d, &["rm", "-q", "vouch.toml"]);
    git(d, &["commit", "-q", "-m", "delete the config"]);
    let c = git(d, &["rev-parse", "HEAD"]);
    let parent = format!("{c}^");
    // The audit's view of the commit is the one `--against` gives.
    let o = vouch(d, &["status", &c, "--against", &parent]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(&format!("t@{}", short(&git(d, &["rev-parse", &parent])))));
    let o = vouch(d, &["plan", "--against", &parent]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["run", "--against", &parent]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["status", &c, "--against", &parent]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // Neither side has a config: exit 2.
    for args in [
        vec!["run", "--against", "HEAD"],
        vec!["plan", "--against", "HEAD"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(err(&o).contains("no vouch.toml"), "{}", err(&o));
    }
    // Without `--against` nothing changes.
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("no vouch.toml"), "{}", err(&o));
}

// ---- an unreadable config ----

// Requirement: RF-CLI-2
#[test]
fn an_unreadable_vouch_toml_blob_is_exit_2() {
    let t = setup();
    let d = t.path();
    let c = config_commit(d, "lost", &config_with_u("true"));
    let blob = git(d, &["rev-parse", &format!("{c}:vouch.toml")]);
    let loose = d.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
    std::fs::remove_file(&loose).unwrap();
    for args in [
        vec!["run", "--against", &c],
        vec!["plan", "--against", &c],
        vec!["status", "main", "--against", &c],
    ] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(
            err(&o).contains(&format!("cannot read vouch.toml on {}", short(&c))),
            "{args:?}: {}",
            err(&o)
        );
    }
}

// ---- hints ----

// Requirement: RF-CLI-2
#[test]
fn run_against_writes_no_hint_for_protected_entries() {
    let t = setup();
    let d = t.path();
    let c = config_commit(d, "hinted", &config_with_u("true"));
    let o = vouch(d, &["run", "--against", &c]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let hints: Vec<String> = std::fs::read_dir(d.join(".git/vouch/hints"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    // The local entry has its hint; the protected one has none.
    assert!(hints.contains(&"t.json".to_string()), "{hints:?}");
    assert!(!hints.iter().any(|h| h.contains('@')), "{hints:?}");
}

// ---- recovery ----

// Requirement: RF-AUD-4
#[test]
fn run_against_the_parent_in_a_clean_detached_worktree_recovers_a_red_audit() {
    let t = setup();
    let d = t.path();
    let (base, first, second) = red_landing(d, "true");
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(v["verdict"], "fail", "{v}");

    let (_keep, wt) = detached(d, &second);
    // Plain `run` takes the protected side from main, which no longer has
    // `u`: it records nothing for it.
    let o = vouch(&wt, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let (c, _) = audit_json(d, "main", &base);
    assert_eq!(c, 1);

    let o = vouch(&wt, &["run", "--against", &first]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains(&format!("u@{}", short(&first))),
        "{}",
        out(&o)
    );
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 0, "{v}");
    assert_eq!(v["verdict"], "pass", "{v}");
    // `status` of the commit itself agrees.
    let o = vouch(d, &["status", &second, "--against", &format!("{second}^")]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

// Requirement: RF-AUD-4
#[test]
fn a_check_that_cannot_pass_on_the_content_fails_the_recovery_and_the_audit_stays_red() {
    let t = setup();
    let d = t.path();
    // `u` passes on the first commit's content ("one") and not on the second's.
    let (base, first, second) = red_landing(d, "test \"$(cat src/a.txt)\" = one");
    let (c, _) = audit_json(d, "main", &base);
    assert_eq!(c, 1);

    let (_keep, wt) = detached(d, &second);
    let o = vouch(&wt, &["run", "--against", &first]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("fail"), "{}", out(&o));
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(audit_missing(&v, &second).len(), 1, "{v}");
}
