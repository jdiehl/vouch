use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn vouch_with(bin: &Path, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .args(args)
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    vouch_with(&assert_cmd::cargo::cargo_bin("vouch"), dir, args)
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

const CONFIG: &str =
    "[run]\nkeep_runs = 1\nkeep_days = 30\n[check.t]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

fn write(d: &Path, rel: &str, text: &str) {
    let p = d.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn repo() -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

fn installed() -> TempDir {
    let t = repo();
    let o = vouch(t.path(), &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    t
}

fn record_dir(d: &Path) -> std::path::PathBuf {
    d.join(".git/vouch")
}

const OLD: &str = r#"{"v":1,"ts":"2000-01-01T00:00:00.000Z","check":"t","fp":"aa","outcome":"pass","attempts":1,"secs":1.0,"run":"r","wt":"w"}"#;
const NEW: &str = r#"{"v":1,"ts":"2999-01-01T00:00:00.000Z","check":"t","fp":"bb","outcome":"pass","attempts":1,"secs":1.0,"run":"r","wt":"w"}"#;

fn set_record(d: &Path, text: &str) {
    let rd = record_dir(d);
    std::fs::create_dir_all(&rd).unwrap();
    std::fs::write(rd.join("record.jsonl"), text).unwrap();
    std::fs::set_permissions(
        rd.join("record.jsonl"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
}

fn record_text(d: &Path) -> String {
    std::fs::read_to_string(record_dir(d).join("record.jsonl")).unwrap()
}

// ---- hooks status / uninstall ----

#[test]
fn status_is_clean_after_install() {
    let t = installed();
    let o = vouch(t.path(), &["hooks", "status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let s = out(&o);
    assert!(
        s.contains("reference-transaction: installed by vouch"),
        "{s}"
    );
    assert!(s.contains("pre-commit: installed by vouch"), "{s}");
    assert!(s.contains("(this binary)"), "{s}");
    assert!(
        s.contains("vouch.branch main (matches [gate] branch)"),
        "{s}"
    );
}

#[test]
fn status_reports_missing_foreign_and_a_branch_mismatch() {
    let t = repo();
    let d = t.path();
    let o = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&o), 1);
    assert!(out(&o).contains("pre-commit: missing"), "{}", out(&o));

    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0);
    write(d, ".git/hooks/pre-commit", "#!/bin/sh\nexit 0\n");
    let o = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&o), 1);
    assert!(out(&o).contains("pre-commit: foreign"), "{}", out(&o));

    // Restore ours, then break the branch.
    let o = vouch(d, &["hooks", "uninstall"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 1 + 1, "foreign hook blocks install");
    std::fs::remove_file(d.join(".git/hooks/pre-commit")).unwrap();
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0);
    git(d, &["config", "vouch.branch", "trunk"]);
    let o = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&o), 1);
    assert!(
        out(&o).contains("vouch.branch trunk does not exist"),
        "{}",
        out(&o)
    );
    // doctor reads the same source and agrees.
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(
        out(&o).contains("vouch.branch trunk does not exist"),
        "{}",
        out(&o)
    );
}

#[test]
fn a_hook_that_is_not_executable_is_a_problem_and_install_repairs_it() {
    let t = installed();
    let d = t.path();
    for h in ["pre-commit", "reference-transaction"] {
        std::fs::set_permissions(
            d.join(".git/hooks").join(h),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
    for args in [&["hooks", "status"][..], &["doctor"][..]] {
        let o = vouch(d, args);
        assert_eq!(code(&o), 1, "{}", out(&o));
        assert!(out(&o).contains("is not executable"), "{}", out(&o));
        assert!(out(&o).contains("vouch hooks install"), "{}", out(&o));
    }
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
}

#[test]
fn status_reports_a_missing_pinned_binary() {
    let t = repo();
    let d = t.path();
    let tools = tempfile::tempdir().unwrap();
    let copy = tools.path().join("vouch-copy");
    std::fs::copy(assert_cmd::cargo::cargo_bin("vouch"), &copy).unwrap();
    let o = vouch_with(&copy, d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    // Another binary that exists is shown, not a problem.
    let o = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("(another binary)"), "{}", out(&o));
    drop(tools);
    let o = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&o), 1);
    assert!(out(&o).contains("(missing)"), "{}", out(&o));
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1);
    assert!(out(&o).contains("does not exist"), "{}", out(&o));
}

#[test]
fn uninstall_removes_only_ours_and_is_idempotent() {
    let t = installed();
    let d = t.path();
    set_record(d, &format!("{NEW}\n"));
    write(d, ".git/hooks/pre-commit", "#!/bin/sh\nexit 0\n");
    let o = vouch(d, &["hooks", "uninstall"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("removed reference-transaction"), "{s}");
    assert!(
        s.contains("pre-commit is not managed by vouch, left in place"),
        "{s}"
    );
    assert!(!d.join(".git/hooks/reference-transaction").exists());
    assert!(d.join(".git/hooks/pre-commit").exists());
    assert_eq!(record_text(d), format!("{NEW}\n"));
    assert_eq!(git(d, &["config", "vouch.branch"]), "main");

    let o = vouch(d, &["hooks", "uninstall"]);
    assert_eq!(code(&o), 0);
    assert!(
        out(&o).contains("reference-transaction was not installed"),
        "{}",
        out(&o)
    );
}

// ---- doctor ----

#[test]
fn doctor_is_clean_on_a_good_setup_and_works_without_a_config() {
    let t = installed();
    let o = vouch(t.path(), &["doctor"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("no problems"), "{}", out(&o));
}

#[test]
fn doctor_reports_a_missing_hook_a_mismatch_and_bad_lines() {
    let t = installed();
    let d = t.path();
    std::fs::remove_file(d.join(".git/hooks/pre-commit")).unwrap();
    git(d, &["config", "vouch.branch", "trunk"]);
    set_record(
        d,
        &format!("{OLD}\nnot json\n{{\"v\":2,\"ts\":\"x\"}}\n{NEW}\n{{\"v\":1,\"ts\":"),
    );
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    let s = out(&o);
    assert!(s.contains("pre-commit hook is missing"), "{s}");
    assert!(s.contains("vouch.branch trunk does not exist"), "{s}");
    assert!(s.contains("1 line(s)") && s.contains("do not parse"), "{s}");
    assert!(s.contains("unknown `v`"), "{s}");
    assert!(s.contains("is torn"), "{s}");
    assert!(s.contains("problem(s)"), "{s}");
}

#[test]
fn an_invalid_gate_branch_in_the_tip_config_is_a_problem_not_an_error() {
    let t = installed();
    let d = t.path();
    // Commit the bad config while the hooks are away.
    for h in ["pre-commit", "reference-transaction"] {
        std::fs::remove_file(d.join(".git/hooks").join(h)).unwrap();
    }
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[gate]\nbranch = \"a..b\"\n"),
    );
    git(d, &["commit", "-q", "-am", "bad branch"]);
    for args in [&["doctor"][..], &["hooks", "status"][..]] {
        let o = vouch(d, args);
        assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
        assert!(
            out(&o).contains("vouch.toml of main") && out(&o).contains("vouch hooks install"),
            "{}",
            out(&o)
        );
    }
}

#[test]
fn doctor_reports_a_branch_mismatch_against_the_protected_config() {
    let t = repo();
    let d = t.path();
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[gate]\nbranch = \"trunk\"\n"),
    );
    git(d, &["commit", "-q", "-am", "gate branch"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    git(d, &["config", "vouch.branch", "main"]);
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(
        out(&o).contains("vouch.branch is main but [gate] branch is trunk"),
        "{}",
        out(&o)
    );
    assert!(out(&o).contains("vouch hooks install"), "{}", out(&o));
}

#[test]
fn doctor_reports_an_untrusted_record_dir_with_exit_1() {
    let t = installed();
    let d = t.path();
    std::fs::set_permissions(record_dir(d), std::fs::Permissions::from_mode(0o777)).unwrap();
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("group- or world-writable"), "{}", out(&o));
}

#[test]
fn doctor_reports_a_relative_hooks_path() {
    let t = installed();
    let d = t.path();
    git(d, &["config", "core.hooksPath", "hooks"]);
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("is relative"), "{}", out(&o));
    let o = vouch(d, &["--json", "doctor"]);
    assert_eq!(code(&o), 1);
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["command"], "doctor");
    assert_eq!(v["ok"], false);
    assert!(!v["problems"].as_array().unwrap().is_empty());
}

// ---- prune ----

#[test]
fn prune_drops_old_lines_and_keeps_what_it_cannot_read() {
    let t = installed();
    let d = t.path();
    set_record(
        d,
        &format!(
            "{OLD}\nnot json\n{{\"v\":2,\"ts\":\"2000-01-01T00:00:00Z\"}}\n{NEW}\n{OLD}\n{{\"v\":1"
        ),
    );
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let s = out(&o);
    assert!(
        s.contains("pruned 2 record line(s) older than 30 day(s), 4 kept"),
        "{s}"
    );
    assert!(s.contains("3 unreadable"), "{s}");
    assert_eq!(
        record_text(d),
        format!("not json\n{{\"v\":2,\"ts\":\"2000-01-01T00:00:00Z\"}}\n{NEW}\n{{\"v\":1")
    );
    let mode = std::fs::metadata(record_dir(d).join("record.jsonl"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let names: Vec<_> = std::fs::read_dir(record_dir(d))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n.contains("prune") && n != "prune.json"),
        "{names:?}"
    );
}

#[test]
fn prune_waits_for_the_lock_and_keeps_a_line_appended_meanwhile() {
    let t = installed();
    let d = t.path();
    set_record(d, &format!("{OLD}\n{NEW}\n"));
    let lock = OpenOptions::new()
        .create(true)
        .append(true)
        .open(record_dir(d).join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut child = Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["prune", "--dir"])
        .arg(d)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        child.try_wait().unwrap().is_none(),
        "prune ran under a held lock"
    );
    // The appender holds the lock, so its line is complete before prune reads.
    let mut f = OpenOptions::new()
        .append(true)
        .open(record_dir(d).join("record.jsonl"))
        .unwrap();
    let late = NEW.replace("bb", "cc");
    writeln!(f, "{late}").unwrap();
    drop(f);
    lock.unlock().unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(record_text(d), format!("{NEW}\n{late}\n"));
}

#[test]
fn prune_refuses_an_untrusted_record() {
    let t = installed();
    let d = t.path();
    set_record(d, &format!("{OLD}\n"));
    std::fs::set_permissions(record_dir(d), std::fs::Permissions::from_mode(0o777)).unwrap();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 2);
    assert!(err(&o).contains("cannot be trusted"), "{}", err(&o));
    assert_eq!(record_text(d), format!("{OLD}\n"));
}

#[test]
fn prune_removes_the_logs_of_a_removed_worktree_and_old_run_folders() {
    let t = installed();
    let d = t.path();
    let wt = tempfile::tempdir().unwrap();
    let wt_path = wt.path().join("second");
    git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            wt_path.to_str().unwrap(),
        ],
    );
    let o = vouch(&wt_path, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let logs = record_dir(d).join("logs");
    let gone_id = std::fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .next()
        .unwrap();
    let o = vouch(d, &["run", "--only", "t"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let ids = || -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(&logs)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(ids().len(), 2);

    // Extra run folders in each worktree's logs: two done, one running, one
    // symlink to a done folder outside the logs.
    let outside = tempfile::tempdir().unwrap();
    File::create(outside.path().join("done")).unwrap();
    for id in ids() {
        let w = logs.join(id);
        for n in ["r-0001", "r-0002"] {
            std::fs::create_dir_all(w.join(n)).unwrap();
            File::create(w.join(n).join("done")).unwrap();
        }
        std::fs::create_dir_all(w.join("r-0003")).unwrap();
        std::os::unix::fs::symlink(outside.path(), w.join("r-0000-link")).unwrap();
    }

    git(
        d,
        &["worktree", "remove", "--force", wt_path.to_str().unwrap()],
    );
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let names = |w: &Path| -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(w)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    // The removed worktree's folder still holds r-0003, which has no `done`
    // and was modified just now (its worktree may be new): it stays, and so
    // does the id folder; the done folders and the symlink's target are
    // handled as before.
    assert_eq!(ids().len(), 2, "{:?}", ids());
    let live_id = ids().into_iter().find(|i| *i != gone_id).unwrap();
    assert_eq!(
        names(&logs.join(&gone_id)),
        vec!["r-0000-link", "r-0003"],
        "done folders of a missing worktree go, a fresh unfinished one stays"
    );
    let left = names(&logs.join(&live_id));
    assert!(!left.contains(&"r-0002".to_string()), "{left:?}");
    assert!(left.contains(&"r-0003".to_string()), "{left:?}");
    assert!(left.contains(&"r-0000-link".to_string()), "{left:?}");
    assert!(outside.path().join("done").exists());

    // Idle for over a day: the unfinished folder goes; the symlink is left
    // alone, so the id folder is not empty and stays.
    let old = std::time::SystemTime::now() - Duration::from_secs(25 * 3600);
    File::open(logs.join(&gone_id).join("r-0003"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(names(&logs.join(&gone_id)), vec!["r-0000-link"]);
    // With the link removed too, the next prune removes the empty folder.
    std::fs::remove_file(logs.join(&gone_id).join("r-0000-link")).unwrap();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(
        out(&o).contains("removed 1 run-log folder(s) of removed worktrees"),
        "{}",
        out(&o)
    );
    assert_eq!(ids(), vec![live_id]);
}

#[test]
fn prune_with_a_huge_keep_days_keeps_everything() {
    let t = installed();
    let d = t.path();
    write(
        d,
        "vouch.toml",
        &CONFIG.replace("keep_days = 30", "keep_days = 213503982334"),
    );
    set_record(d, &format!("{OLD}\n{NEW}\n"));
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(out(&o).contains("pruned 0 record line(s)"), "{}", out(&o));
    assert_eq!(record_text(d), format!("{OLD}\n{NEW}\n"));
}

#[test]
fn prune_keeps_a_line_the_readers_would_ignore() {
    let t = installed();
    let d = t.path();
    // Old ts and v 1, but not an entry: no fp; outcome not a string.
    let no_fp = r#"{"v":1,"ts":"2000-01-01T00:00:00.000Z","check":"t","outcome":"pass"}"#;
    let bad_outcome =
        r#"{"v":1,"ts":"2000-01-01T00:00:00.000Z","check":"t","fp":"aa","outcome":7}"#;
    set_record(d, &format!("{no_fp}\n{bad_outcome}\n{OLD}\n{NEW}\n"));
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(record_text(d), format!("{no_fp}\n{bad_outcome}\n{NEW}\n"));
    assert!(out(&o).contains("2 unreadable"), "{}", out(&o));
}

#[test]
fn doctor_reports_and_prune_removes_a_stale_temp_file() {
    let t = installed();
    let d = t.path();
    set_record(d, &format!("{NEW}\n"));
    let dead = record_dir(d).join("record.jsonl.prune-2147483646");
    // pid 1 is alive: that temp file is not stale until it is an hour old.
    let alive = record_dir(d).join("record.jsonl.prune-1");
    // A symlink must be removed as a link, not followed.
    let victim = tempfile::tempdir().unwrap();
    let target = victim.path().join("keep");
    std::fs::write(&target, "x").unwrap();
    let link = record_dir(d).join("record.jsonl.prune-2147483645");
    std::fs::write(&dead, "junk").unwrap();
    std::fs::write(&alive, "junk").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("prune-2147483646"), "{}", out(&o));
    assert!(out(&o).contains("vouch prune"), "{}", out(&o));
    assert!(!out(&o).contains("prune-1 "), "{}", out(&o));
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(out(&o).contains("2 stale temp file(s)"), "{}", out(&o));
    assert!(!dead.exists());
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert!(alive.exists());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
}

#[test]
fn doctor_reports_and_prune_removes_a_stale_temp_file_of_prune_json() {
    let t = installed();
    let d = t.path();
    set_record(d, &format!("{NEW}\n"));
    let dead = record_dir(d).join("prune.json.tmp-2147483646");
    std::fs::write(&dead, "junk").unwrap();
    let o = vouch(d, &["doctor"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("prune.json.tmp-2147483646"), "{}", out(&o));
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(out(&o).contains("1 stale temp file(s)"), "{}", out(&o));
    assert!(!dead.exists());
}

#[test]
fn prune_on_a_large_record_is_fast_enough() {
    let t = installed();
    let d = t.path();
    let mut text = String::new();
    for i in 0..100_000 {
        text.push_str(if i % 2 == 0 { OLD } else { NEW });
        text.push('\n');
    }
    set_record(d, &text);
    let start = std::time::Instant::now();
    let o = vouch(d, &["prune"]);
    let took = start.elapsed();
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(
        out(&o).contains("pruned 50000 record line(s)"),
        "{}",
        out(&o)
    );
    eprintln!("prune of 100000 lines: {took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}
