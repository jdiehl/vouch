use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use tempfile::TempDir;

mod common;
use common::*;

/// A repository on `main` holding `vouch.toml` and `files`, with the hooks
/// installed after the first commit.
fn gated(config: &str, files: &[(&str, &str)]) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", config);
    for (p, c) in files {
        write(d, p, c);
    }
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    t
}

fn lines_of(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[test]
// Requirement: AC-2
fn ac2_a_committed_dirty_tree_fast_forwards_without_running_a_check() {
    let aux = tempfile::tempdir().unwrap();
    let counter = aux.path().join("runs");
    let cfg = format!(
        "[check.t]\nrun = \"echo ran >> {}\"\ninputs = [\"src/**\"]\n",
        counter.display()
    );
    let t = gated(&cfg, &[("src/a.txt", "one"), ("src/b.txt", "one")]);
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(lines_of(&counter), 1);

    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "src/a.txt", "two");
    write(d, "src/b.txt", "two");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(lines_of(&counter), 2);

    git(d, &["commit", "-q", "-am", "both"]);
    let c = git(d, &["rev-parse", "HEAD"]);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("nothing to run"), "{}", out(&o));
    assert_eq!(lines_of(&counter), 2, "the committed tree must not run");

    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), c);
    assert_eq!(lines_of(&counter), 2, "the gate must not run a check");
}

#[test]
// Requirement: AC-3
fn ac3_a_partial_commit_is_refused_until_its_changed_checks_pass() {
    let aux = tempfile::tempdir().unwrap();
    let counter = aux.path().join("runs");
    let cfg = format!(
        "[check.t]\nrun = \"echo t >> {c}\"\ninputs = [\"src/**\"]\n\n\
         [check.d]\nrun = \"echo d >> {c}\"\ninputs = [\"docs/**\"]\n",
        c = counter.display()
    );
    let lines = |first: &str, last: &str| {
        let mut s = format!("{first}\n");
        for i in 2..20 {
            s.push_str(&format!("line{i}\n"));
        }
        s.push_str(&format!("{last}\n"));
        s
    };
    let original = lines("line1", "line20");
    let t = gated(
        &cfg,
        &[("src/a.txt", original.as_str()), ("docs/d.md", "one")],
    );
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    assert_eq!(lines_of(&counter), 2);

    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "src/a.txt", &lines("LINE1", "LINE20"));
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(lines_of(&counter), 3, "only t changed");

    // Stage only the first of the two hunks (as `git add -p` would): the
    // committed content was never run.
    let patch = aux.path().join("first-hunk.patch");
    std::fs::write(
        &patch,
        "--- a/src/a.txt\n+++ b/src/a.txt\n@@ -1,2 +1,2 @@\n-line1\n+LINE1\n line2\n",
    )
    .unwrap();
    git(d, &["apply", "--cached", patch.to_str().unwrap()]);
    git(d, &["commit", "-q", "-m", "part"]);
    let c = git(d, &["rev-parse", "HEAD"]);
    let before = main_at(d);
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));
    assert_eq!(main_at(d), before);

    // Drop the rest, run what changed, and the gate accepts.
    git(d, &["checkout", "-q", "--", "."]);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(lines_of(&counter), 4, "t ran once more, d stayed cached");
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), c);
}

#[test]
// Requirement: AC-6
fn ac6_two_worktrees_running_at_once_leave_a_sound_record_and_event_log() {
    let cfg = "[check.a]\nrun = \"sleep 0.05\"\ninputs = [\"w/**\"]\n\n\
               [check.b]\nrun = \"sleep 0.05\"\ninputs = [\"w/**\"]\n\n\
               [check.c]\nrun = \"sleep 0.05\"\ninputs = [\"w/**\"]\n";
    let t = gated(cfg, &[("w/x.txt", "0")]);
    let d = t.path();
    let aux = tempfile::tempdir().unwrap();
    let other = aux.path().join("other");
    git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            other.to_str().unwrap(),
        ],
    );
    git(d, &["checkout", "-q", "-b", "w1"]);
    let trees = [d.to_path_buf(), other.clone()];
    let bin = assert_cmd::cargo::cargo_bin("vouch");
    let iterations = 6;
    for i in 1..=iterations {
        // Both runs at once, each on its own content.
        let mut kids = Vec::new();
        for (n, w) in trees.iter().enumerate() {
            git(w, &["reset", "-q", "--hard", "main"]);
            write(w, "w/x.txt", &format!("{i}-{n}"));
            kids.push(
                std::process::Command::new(&bin)
                    .args(["run", "--dir"])
                    .arg(w)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
        }
        for k in kids {
            let o = k.wait_with_output().unwrap();
            assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
        }
        // Both offer their commit to main at once: one lands, one is refused,
        // and both decisions go to the event log.
        let mut commits = Vec::new();
        for w in &trees {
            git(w, &["commit", "-q", "-am", "c"]);
            commits.push(git(w, &["rev-parse", "HEAD"]));
        }
        let kids: Vec<_> = commits
            .iter()
            .map(|c| {
                git_cmd(d)
                    .args(["update-ref", "refs/heads/main", c])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let landed = kids
            .into_iter()
            .map(|k| k.wait_with_output().unwrap().status.success())
            .filter(|ok| *ok)
            .count();
        assert!(landed >= 1, "iteration {i}: nothing landed");
        assert!(commits.contains(&main_at(d)));
    }
    let dir = d.join(".git/vouch");
    for f in ["record.jsonl", "events.jsonl"] {
        let text = std::fs::read_to_string(dir.join(f)).unwrap();
        assert!(!text.is_empty(), "{f}");
        for l in text.lines() {
            serde_json::from_str::<serde_json::Value>(l)
                .unwrap_or_else(|e| panic!("{f}: unparseable line {l:?}: {e}"));
        }
    }
    // Every result is there: 3 checks, 2 worktrees, each iteration a new content.
    let rec = std::fs::read_to_string(dir.join("record.jsonl")).unwrap();
    assert_eq!(rec.lines().count(), 3 * 2 * iterations, "{rec}");
    // Each of the 3 checks has exactly one result per worktree and iteration.
    for name in ["a", "b", "c"] {
        let needle = format!("\"check\":\"{name}\"");
        let n = rec.lines().filter(|l| l.contains(&needle)).count();
        assert_eq!(n, 2 * iterations, "check {name}: {rec}");
    }
    // And each worktree's last commit is judged passed from the shared record.
    for w in &trees {
        let o = vouch(w, &["status"]);
        assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    }
    let ev = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    // Gate events are best effort: a contended write may be dropped, so at
    // least one per iteration (the lines all parsed above).
    assert!(ev.lines().count() >= iterations, "{ev}");
    // Run events are not best effort: every run and every check is there.
    let kinds: Vec<String> = ev
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["kind"].as_str().unwrap().to_string()
        })
        .collect();
    let count = |k: &str| kinds.iter().filter(|x| x.as_str() == k).count();
    assert_eq!(count("run_start"), 2 * iterations, "{ev}");
    assert_eq!(count("run_end"), 2 * iterations, "{ev}");
    assert_eq!(count("check_start"), 3 * 2 * iterations, "{ev}");
    assert_eq!(count("check_end"), 3 * 2 * iterations, "{ev}");
    // Each run has its own id and exactly its own events.
    let mut by_run: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for l in ev.lines() {
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        if let Some(r) = v["run"].as_str() {
            by_run
                .entry(r.to_string())
                .or_default()
                .push(v["kind"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(by_run.len(), 2 * iterations, "{ev}");
    for (run, ks) in &by_run {
        let n = |k: &str| ks.iter().filter(|x| x.as_str() == k).count();
        assert_eq!(
            (
                n("run_start"),
                n("check_start"),
                n("check_end"),
                n("run_end")
            ),
            (1, 3, 3, 1),
            "{run}: {ks:?}"
        );
    }
}

#[test]
// Requirement: AC-9
// Requirement: RF-GATE-1
// Requirement: RF-GATE-2
fn ac9_merge_no_verify_branch_delete_and_update_ref_are_refused() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let passed = branch_commit(d, "passed", "two", true);
    let unpassed = branch_commit(d, "unpassed", "three", false);

    // A non-fast-forward merge makes a merge commit; the gate refuses it.
    let o = git_try(d, &["merge", "--no-ff", "-m", "m", "passed"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("vouch: refused:"), "{}", err(&o));
    git_try(d, &["merge", "--abort"]);
    git(d, &["reset", "-q", "--hard", "main"]);
    assert_eq!(main_at(d), before);

    // A --no-verify commit of unpassed work.
    write(d, "src/a.txt", "four");
    let o = git_try(d, &["commit", "--no-verify", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));
    git(d, &["checkout", "-q", "--", "."]);

    // The equivalent update of the ref, and an update to an unpassed commit.
    let o = git_try(d, &["update-ref", "refs/heads/main", &unpassed]);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));

    // A push of unpassed work from a clone. The receiving repository would
    // refuse a push to its checked-out branch by itself, so it is told to
    // allow it and only the gate decides.
    git(d, &["config", "receive.denyCurrentBranch", "ignore"]);
    let aux = tempfile::tempdir().unwrap();
    let clone = aux.path().join("clone");
    git(
        aux.path(),
        &["clone", "-q", d.to_str().unwrap(), clone.to_str().unwrap()],
    );
    write(&clone, "src/a.txt", "pushed");
    git(&clone, &["commit", "-q", "-am", "pushed"]);
    let o = git_try(&clone, &["push", "origin", "HEAD:refs/heads/main"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("vouch: refused:"), "{}", err(&o));
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));
    assert_eq!(main_at(d), before);

    // Deleting the protected branch.
    git(d, &["checkout", "-q", "passed"]);
    let o = git_try(d, &["branch", "-D", "main"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("main is not deleted or renamed"),
        "{}",
        err(&o)
    );
    let o = git_try(d, &["update-ref", "-d", "refs/heads/main"]);
    assert!(!o.status.success());
    assert_eq!(main_at(d), before);

    // The one passed commit still lands.
    let o = git_try(d, &["update-ref", "refs/heads/main", &passed]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
// Requirement: AC-10
fn ac10_the_deny_rule_is_documented() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let spec = std::fs::read_to_string(root.join("docs/specs/vouch.md")).unwrap();
    assert!(
        spec.contains("Documented deny rule"),
        "no deny rule in the spec"
    );
    for path in [
        "<git-common-dir>/vouch",
        "<git-common-dir>/hooks",
        "<git-common-dir>/config",
        "config.worktree",
    ] {
        assert!(spec.contains(path), "the deny rule omits {path}");
    }
}

#[test]
// Requirement: AC-10
// Requirement: RF-REC-2
fn ac10_an_untrusted_record_is_refused_by_the_commands_and_the_gate() {
    // The owner rule (a foreign owner needs root to create) is covered by the
    // unit test of the pure rule in src/record.rs; here the real cases.
    type Spoil = fn(&Path);
    let cases: [(Spoil, &str); 3] = [
        (
            |rec| {
                let moved = rec.with_file_name("vouch-moved");
                std::fs::rename(rec, &moved).unwrap();
                std::os::unix::fs::symlink(&moved, rec).unwrap();
            },
            "symlink",
        ),
        (
            |rec| std::fs::set_permissions(rec, std::fs::Permissions::from_mode(0o770)).unwrap(),
            "group- or world-writable",
        ),
        (
            |rec| {
                std::fs::set_permissions(
                    rec.join("record.jsonl"),
                    std::fs::Permissions::from_mode(0o666),
                )
                .unwrap()
            },
            "group- or world-writable",
        ),
    ];
    for (spoil, reason) in cases {
        let t = setup();
        let d = t.path();
        let c = branch_commit(d, "feat", "two", true);
        spoil(&d.join(".git/vouch"));
        for args in [&["run"][..], &["status"][..]] {
            let o = vouch(d, args);
            assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
            assert!(err(&o).contains(reason), "{args:?}: {}", err(&o));
        }
        let o = git_try(d, &["merge", "--ff-only", "feat"]);
        assert!(!o.status.success());
        assert!(err(&o).contains("cannot be trusted"), "{}", err(&o));
        assert_ne!(main_at(d), c);
    }
}

#[test]
// Requirement: AC-16
// Requirement: RF-AUD-5
fn ac16_a_gate_that_is_off_warns_and_says_why_in_status_and_run() {
    let status = |d: &Path| {
        let text = vouch(d, &["status"]);
        let json = vouch(d, &["status", "--json"]);
        assert_eq!(code(&text), code(&json));
        let v: serde_json::Value = serde_json::from_str(out(&json).trim()).unwrap();
        (code(&text), err(&text), v)
    };
    // Hooks never installed.
    let t = bare_start();
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let (exit, e, v) = status(d);
    assert_eq!(exit, 0, "{e}");
    assert!(
        e.starts_with("vouch: warning: gate off: reference-transaction hook missing\n"),
        "{e}"
    );
    assert_eq!(
        (v["gate"].as_str(), v["gate_reason"].as_str()),
        (Some("off"), Some("reference-transaction hook missing"))
    );
    // `run` is quiet without `vouch.branch` but has the fields.
    let o = vouch(d, &["run", "--json"]);
    assert!(!err(&o).contains("gate off"), "{}", err(&o));
    let r: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(r["gate"], "off");
    // One hook deleted, then one foreign; `run` warns once `vouch.branch` is set.
    let t = setup();
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let pre = d.join(".git/hooks/pre-commit");
    std::fs::remove_file(&pre).unwrap();
    let (exit, e, v) = status(d);
    assert_eq!(exit, 0, "{e}");
    assert!(
        e.starts_with("vouch: warning: gate off: pre-commit hook missing\n"),
        "{e}"
    );
    assert_eq!(v["gate_reason"], "pre-commit hook missing");
    std::fs::write(&pre, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&pre, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (_, e, v) = status(d);
    assert!(
        e.starts_with("vouch: warning: gate off: pre-commit hook foreign\n"),
        "{e}"
    );
    assert_eq!(v["gate_reason"], "pre-commit hook foreign");
    let o = vouch(d, &["run"]);
    assert!(
        err(&o).starts_with("vouch: warning: gate off: pre-commit hook foreign\n"),
        "{}",
        err(&o)
    );
    // A hook with the bare marker, unedited, is older: the gate stays on.
    let t = setup();
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let pre = d.join(".git/hooks/pre-commit");
    let text = std::fs::read_to_string(&pre).unwrap();
    let bare = text.replace(
        &format!("# vouch-managed {}", env!("CARGO_PKG_VERSION")),
        "# vouch-managed",
    );
    std::fs::write(&pre, &bare).unwrap();
    let (_, e, v) = status(d);
    assert_eq!(v["gate"], "on", "{e}");
    assert!(
        e.contains(
            "vouch: note: pre-commit hook is from vouch (unversioned); run vouch hooks install"
        ),
        "{e}"
    );
    assert_eq!(code(&vouch(d, &["hooks", "status"])), 1);
    // The same hook with an added line is edited.
    std::fs::write(&pre, format!("{bare}exit 0\n")).unwrap();
    let (_, _, v) = status(d);
    assert_eq!(v["gate_reason"], "pre-commit hook edited");
}

const STAGED_CFG: &str = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"test ! -e docs/untracked.md && grep -q ok docs/d.md\"\n\
inputs = [\"docs/**\"]\n";

#[test]
// Requirement: AC-19
// Requirement: AC-26
fn ac19_run_staged_judges_and_runs_the_index_and_leaves_the_tree_alone() {
    let t = gated(STAGED_CFG, &[("docs/d.md", "ok")]);
    let d = t.path();
    // A fault only in the staged content fails; the work tree is fine.
    write(d, "docs/d.md", "bad");
    git(d, &["add", "docs/d.md"]);
    write(d, "docs/d.md", "ok");
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    // A fault only in the work tree (and an untracked file) does not.
    write(d, "docs/d.md", "ok two");
    git(d, &["add", "docs/d.md"]);
    write(d, "docs/d.md", "bad");
    write(d, "docs/untracked.md", "x");
    let index = std::fs::read(d.join(".git/index")).unwrap();
    let objects = git(d, &["count-objects", "-v"]);
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(std::fs::read(d.join(".git/index")).unwrap(), index);
    assert_eq!(git(d, &["count-objects", "-v"]), objects);
    assert_eq!(std::fs::read_to_string(d.join("docs/d.md")).unwrap(), "bad");
    assert!(d.join("docs/untracked.md").exists());
    // The commit goes through on the staged pass alone.
    let o = git_try(d, &["commit", "-q", "-m", "docs"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
// Requirement: AC-20
fn ac20_the_new_pre_commit_judges_the_index_and_names_run_staged() {
    let t = gated(STAGED_CFG, &[("docs/d.md", "ok"), ("src/a.txt", "one")]);
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let record = d.join(".git/vouch/record.jsonl");
    let before = std::fs::read(&record).ok();
    assert!(before.as_ref().is_some_and(|b| !b.is_empty()));
    write(d, "src/a.txt", "two");
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("src/a.txt is not in [gate] direct_paths"),
        "{}",
        err(&o)
    );
    assert_eq!(std::fs::read(&record).ok(), before);
    git(d, &["checkout", "-q", "--", "."]);
    write(d, "docs/d.md", "ok again");
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("vouch run --staged"), "{}", err(&o));
    assert_eq!(std::fs::read(&record).ok(), before);
    git(d, &["add", "docs/d.md"]);
    assert_eq!(code(&vouch(d, &["run", "--staged"])), 0);
    let o = git_try(d, &["commit", "-q", "-m", "x"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
// Requirement: AC-20
fn ac20_fingerprints_of_run_staged_equal_what_pre_commit_computes() {
    let cfg = format!("{STAGED_CFG}\n[versions]\nv = \"cat ver.txt\"\n[env]\nVOUCH_E = true\n");
    let t = gated(&cfg, &[("docs/d.md", "ok")]);
    let d = t.path();
    write(d, "ver.txt", "1");
    write(d, "docs/d.md", "ok too");
    git(d, &["add", "docs/d.md"]);
    let o = vouch_with_env(d, &["run", "--staged"], &[("VOUCH_E", "1")]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = git_cmd(d)
        .env("VOUCH_E", "1")
        .args(["commit", "-q", "-m", "x"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    // A check that rewrites its own input in the export has no pass.
    let t = gated(
        "[gate]\ndirect_paths = [\"docs/**\"]\n[check.t]\nrun = \"echo x >> docs/d.md\"\n\
         inputs = [\"docs/**\"]\n",
        &[("docs/d.md", "ok")],
    );
    let d = t.path();
    write(d, "docs/d.md", "ok two");
    git(d, &["add", "docs/d.md"]);
    vouch(d, &["run", "--staged"]);
    assert_eq!(
        std::fs::read_to_string(d.join("docs/d.md")).unwrap(),
        "ok two"
    );
    let o = git_try(d, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success(), "a discarded run left a pass");
}

#[test]
// Requirement: AC-20
fn ac20_run_staged_refuses_config_and_git_names_in_env() {
    let t = gated(STAGED_CFG, &[("docs/d.md", "ok")]);
    let d = t.path();
    let o = vouch(d, &["--config", "vouch.toml", "run", "--staged"]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    let cfg = format!("[env]\nGIT_X = true\n{STAGED_CFG}");
    write(d, "vouch.toml", &cfg);
    git(d, &["add", "vouch.toml"]);
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert!(
        err(&o).contains("[env] GIT_X of t begins with GIT_"),
        "{}",
        err(&o)
    );
    // The work tree run, status and the gate accept the name.
    assert_eq!(code(&vouch(d, &["run"])), 0);
    assert_eq!(code(&vouch(d, &["status"])), 0);
}

#[test]
// Requirement: AC-20
fn ac20_a_commit_is_accepted_with_a_git_name_in_env() {
    let cfg = format!("[env]\nGIT_X = true\n{STAGED_CFG}");
    let t = gated(&cfg, &[("docs/d.md", "ok")]);
    let d = t.path();
    write(d, "docs/d.md", "ok again");
    git(d, &["add", "docs/d.md"]);
    // pre-commit and reference-transaction compare the values only.
    let o = vouch_with_env(d, &["run"], &[("GIT_X", "1")]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // Another value is another fingerprint: no pass.
    let o = git_cmd(d)
        .env("GIT_X", "2")
        .args(["commit", "-q", "-m", "x"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    let o = git_cmd(d)
        .env("GIT_X", "1")
        .args(["commit", "-q", "-m", "x"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
}

fn vouch_with_env(d: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let mut c = std::process::Command::new(assert_cmd::cargo::cargo_bin("vouch"));
    c.args(args).arg("--dir").arg(d);
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

#[test]
// Requirement: AC-20
fn ac20_run_staged_removes_git_variables_from_the_checks_and_require() {
    let aux = tempfile::tempdir().unwrap();
    let cfg = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"! env | grep -q '^GIT_'\"\nrequire = \"! env | grep -q '^GIT_'\"\n\
inputs = [\"docs/**\"]\n";
    let t = gated(cfg, &[("docs/d.md", "ok")]);
    let d = t.path();
    write(d, "docs/d.md", "ok again");
    git(d, &["add", "docs/d.md"]);
    let o = vouch_with_env(
        d,
        &["run", "--staged"],
        &[
            ("GIT_FOO", "x"),
            ("GIT_OBJECT_DIRECTORY", aux.path().to_str().unwrap()),
        ],
    );
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

#[test]
// Requirement: AC-19
fn ac19_the_readme_example_goes_through_with_all_inputs() {
    let cfg = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.docs]\nrun = \"test -s docs/plan.md\"\ninputs = [\"**\"]\n";
    let t = gated(cfg, &[("docs/plan.md", "one"), ("README.md", "r")]);
    let d = t.path();
    write(d, "README.md", "changed, not staged");
    write(d, "docs/plan.md", "two");
    git(d, &["add", "docs/plan.md"]);
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = git_try(d, &["commit", "-q", "-m", "plan"]);
    assert!(o.status.success(), "{}", err(&o));
    // The same with an untracked file.
    write(d, "docs/plan.md", "three");
    git(d, &["add", "docs/plan.md"]);
    write(d, "scratch.txt", "untracked");
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = git_try(d, &["commit", "-q", "-m", "plan 3"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
// Requirement: AC-26
fn ac26_run_staged_hashes_with_a_clean_filter_that_reads_the_git_directory() {
    let aux = tempfile::tempdir().unwrap();
    let a = aux.path();
    std::fs::write(
        a.join("smudge.sh"),
        "#!/bin/sh\nk=$(cat \"$(git rev-parse --git-dir)/key\") || exit 1\nsed \"s/@@/$k/g\"\n",
    )
    .unwrap();
    std::fs::write(
        a.join("clean.sh"),
        "#!/bin/sh\nk=$(cat \"$(git rev-parse --git-dir)/key\") || exit 1\nsed \"s/$k/@@/g\"\n",
    )
    .unwrap();
    for s in ["smudge.sh", "clean.sh"] {
        std::fs::set_permissions(a.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cfg = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"grep -q KEYVALUE s.dat\"\ninputs = [\"**\"]\n";
    let t = gated(cfg, &[("docs/d.md", "ok")]);
    let d = t.path();
    std::fs::write(d.join(".git/key"), "KEYVALUE").unwrap();
    git(
        d,
        &[
            "config",
            "filter.k.smudge",
            a.join("smudge.sh").to_str().unwrap(),
        ],
    );
    git(
        d,
        &[
            "config",
            "filter.k.clean",
            a.join("clean.sh").to_str().unwrap(),
        ],
    );
    git(d, &["config", "filter.k.required", "true"]);
    write(d, ".gitattributes", "*.dat filter=k\n");
    write(d, "s.dat", "KEYVALUE secret\n");
    git(d, &["add", ".gitattributes", "s.dat"]);
    let o = vouch(d, &["run", "--staged"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

#[test]
// Requirement: AC-30
fn ac30_a_fail_from_an_export_ends_the_pass_for_the_same_content() {
    let aux = tempfile::tempdir().unwrap();
    let flag = aux.path().join("flag");
    let cfg = format!(
        "[check.t]\nrun = \"test ! -e {}\"\ninputs = [\"docs/**\"]\n",
        flag.display()
    );
    let t = gated(&cfg, &[("docs/d.md", "ok")]);
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    std::fs::write(&flag, "x").unwrap();
    assert_eq!(code(&vouch(d, &["run", "--staged", "--only", "t"])), 1);
    // The tree has the same content, and the pass is gone: the check reruns.
    assert_eq!(code(&vouch(d, &["run"])), 1);
}
