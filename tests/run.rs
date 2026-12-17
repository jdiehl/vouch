use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A repository on `main` with `vouch.toml` and the given files committed.
fn repo(config: &str, files: &[(&str, &str)]) -> TempDir {
    repo_in(tempfile::tempdir().unwrap(), config, files)
}

fn repo_in(t: TempDir, config: &str, files: &[(&str, &str)]) -> TempDir {
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "user.name", "Test"]);
    git(d, &["config", "user.email", "test@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    std::fs::write(d.join("vouch.toml"), config).unwrap();
    for (p, c) in files {
        std::fs::write(d.join(p), c).unwrap();
    }
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("vouch")
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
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

fn record(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".git/vouch/record.jsonl")).unwrap_or_default()
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_for_file(p: &Path) -> String {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Ok(s) = std::fs::read_to_string(p) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{} did not appear", p.display());
}

fn wait_dead(pid: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if !alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("process {pid} is still alive");
}

fn run_folders(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(wts) = std::fs::read_dir(dir.join(".git/vouch/logs")) {
        for wt in wts.flatten() {
            for r in std::fs::read_dir(wt.path()).unwrap().flatten() {
                v.push(r.path());
            }
        }
    }
    v.sort();
    v
}

fn commit_all(dir: &Path) {
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "change"]);
}

#[test]
// Requirement: RF-FP-1
fn second_run_is_cached() {
    let r = repo(
        "[check.fmt]\nrun = \"true\"\ninputs = [\"a.txt\"]\n",
        &[("a.txt", "a\n")],
    );
    let first = vouch(r.path(), &["run"]);
    assert_eq!(code(&first), 0, "{}", out(&first));
    let text = out(&first);
    assert!(text.contains("1 selected, 0 cached"), "{text}");
    assert!(text.contains("pass      fmt"), "{text}");
    assert!(text.contains("vouch: pass: 1 pass ("), "{text}");
    assert_eq!(record(r.path()).lines().count(), 1);

    let second = vouch(r.path(), &["run"]);
    assert_eq!(code(&second), 0);
    assert!(
        out(&second).contains("vouch: pass: nothing to run, 1 cached ("),
        "{}",
        out(&second)
    );
    assert_eq!(record(r.path()).lines().count(), 1);
}

#[test]
// Requirement: RF-FP-2
fn a_pass_from_a_dirty_working_tree_counts() {
    let cfg = "[check.a]\nrun = \"true\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    std::fs::write(r.path().join("a.txt"), "dirty, not committed\n").unwrap();
    let o = vouch(r.path(), &["run"]);
    assert!(out(&o).contains("pass      a"), "{}", out(&o));
    let o = vouch(r.path(), &["run"]);
    assert!(out(&o).contains("nothing to run, 1 cached"), "{}", out(&o));
}

#[test]
// Requirement: RF-FP-1
fn changed_input_reruns_only_that_check() {
    let cfg = "[check.a]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n[check.b]\nrun = \"true\"\ninputs = [\"b.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    assert_eq!(code(&vouch(r.path(), &["run"])), 0);
    std::fs::write(r.path().join("a.txt"), "changed\n").unwrap();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert!(text.contains("1 selected, 1 cached"), "{text}");
    assert!(text.contains("pass      a"), "{text}");
    assert!(text.contains("cached    b"), "{text}");
}

#[test]
fn only_ignores_the_cache_and_all_includes_manual() {
    let cfg = "[check.a]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n[check.m]\nrun = \"true\"\nmanual = true\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    assert!(out(&o).contains("1 selected"), "{}", out(&o));
    let o = vouch(r.path(), &["run", "--only", "a"]);
    assert!(out(&o).contains("pass      a"), "{}", out(&o));
    let o = vouch(r.path(), &["run", "--all"]);
    assert!(out(&o).contains("2 selected"), "{}", out(&o));
    let o = vouch(r.path(), &["run", "--only", "nope"]);
    assert_eq!(code(&o), 2);
    assert!(err(&o).contains("unknown check nope"), "{}", err(&o));
}

#[test]
fn fail_fast_kills_a_running_check_and_its_grandchild() {
    let aux = tempfile::tempdir().unwrap();
    let pid = aux.path().join("pid");
    let cfg = format!(
        "[run]\nfail_fast = true\njobs = 2\n\n[check.slow]\nrun = \"sleep 60 & echo $! > {}; wait\"\n\n[check.bad]\nrun = \"sleep 0.5; exit 1\"\n",
        pid.display()
    );
    let r = repo(&cfg, &[]);
    let start = Instant::now();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("killed    slow"), "{text}");
    assert!(text.contains("fail      bad"), "{text}");
    assert!(
        text.contains("vouch: fail: 1 fail (bad), 1 killed (slow)"),
        "{text}"
    );
    assert!(start.elapsed() < Duration::from_secs(20));
    wait_dead(&wait_for_file(&pid));
    // Neither is recorded as a pass; the failure is.
    assert!(!record(r.path()).contains("slow"));
}

#[test]
fn timeout_is_a_failure_with_a_note() {
    let cfg = "[check.t]\nrun = \"sleep 30\"\ntimeout = \"1s\"\n";
    let r = repo(cfg, &[]);
    let start = Instant::now();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("timeout   t"), "{text}");
    assert!(text.contains("after 1s"), "{text}");
    assert!(text.contains("vouch: fail: 1 timeout (t)"), "{text}");
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[test]
fn retries_turn_a_late_pass_into_flaky() {
    let aux = tempfile::tempdir().unwrap();
    let marker = aux.path().join("marker");
    let cfg = format!(
        "[check.f]\nrun = \"echo hello; test -f {m} || {{ touch {m}; exit 1; }}\"\nretries = 1\n",
        m = marker.display()
    );
    let r = repo(&cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains("flaky     f"), "{text}");
    assert!(text.contains("passed on attempt 2"), "{text}");
    assert!(text.contains("vouch: pass: 1 flaky ("), "{text}");
    assert!(record(r.path()).contains("\"outcome\":\"flaky\""));
    // One log, command first, attempts separated.
    let folders = run_folders(r.path());
    assert_eq!(folders.len(), 1);
    assert!(folders[0].join("done").is_file());
    let log = std::fs::read_to_string(folders[0].join("f.log")).unwrap();
    assert!(log.starts_with("# vouch: echo hello;"), "{log}");
    assert!(log.contains("\n# vouch: attempt 2\n"), "{log}");
    assert_eq!(log.lines().filter(|l| *l == "hello").count(), 2, "{log}");
}

#[test]
fn findings_pass_the_verdict_but_exit_one() {
    let cfg = "[check.lint]\nrun = \"exit 3\"\nfindings_exit = 3\n";
    let r = repo(cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("findings  lint"), "{text}");
    assert!(text.contains("exit 3"), "{text}");
    assert!(text.contains("vouch: pass: 1 findings (lint)"), "{text}");
    // A findings result is a pass for later runs.
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0);
    assert!(out(&o).contains("nothing to run, 1 cached"), "{}", out(&o));
}

fn assert_discarded(r: &TempDir, name: &str) {
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains(&format!("discarded {name}")), "{text}");
    assert!(text.contains("inputs changed during the run"), "{text}");
    assert_eq!(record(r.path()), "");
}

#[test]
// Requirement: RF-FP-2
fn a_new_untracked_file_matching_an_input_glob_discards() {
    let cfg = "[check.x]\nrun = \"echo new > new.txt\"\ninputs = [\"*.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    assert_discarded(&r, "x");
}

#[test]
// Requirement: RF-FP-2
fn a_changed_global_input_discards() {
    let cfg = "[global]\ninputs = [\"g.txt\"]\n\n[check.x]\nrun = \"echo more >> g.txt\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n"), ("g.txt", "g\n")]);
    assert_discarded(&r, "x");
}

#[test]
// Requirement: RF-FP-2
fn a_changed_computed_path_discards() {
    let cfg = "[check.x]\nrun = \"echo more >> c.txt\"\ninputs = [\"a.txt\"]\ncomputed = \"echo c.txt\"\n";
    let r = repo(cfg, &[("a.txt", "a\n"), ("c.txt", "c\n")]);
    assert_discarded(&r, "x");
}

#[test]
// Requirement: RF-FP-2
fn a_check_that_edits_its_input_is_discarded() {
    let cfg = "[check.x]\nrun = \"echo more >> a.txt\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("discarded x"), "{text}");
    assert!(text.contains("inputs changed during the run"), "{text}");
    assert!(text.contains("vouch: fail: 1 discarded (x)"), "{text}");
    assert_eq!(record(r.path()), "");
}

#[test]
fn a_failed_precondition_exits_two_and_records_nothing() {
    let aux = tempfile::tempdir().unwrap();
    let marker = aux.path().join("ran");
    let cfg = format!(
        "[check.a]\nrun = \"touch {}\"\n\n[check.b]\nrun = \"true\"\nrequire = \"false\"\n",
        marker.display()
    );
    let r = repo(&cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 2, "{}", out(&o));
    assert!(
        err(&o).contains("vouch: precondition for b failed: false"),
        "{}",
        err(&o)
    );
    assert!(!marker.exists());
    assert_eq!(record(r.path()), "");
    assert!(run_folders(r.path()).is_empty());
}

#[test]
fn a_covering_check_records_covered_for_the_covered_one() {
    let cfg = "[check.big]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncovers = [\"small\"]\n\n[check.small]\nrun = \"exit 1\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains("pass      big"), "{text}");
    assert!(text.contains("covered   small"), "{text}");
    assert!(text.contains("by big"), "{text}");
    assert!(text.contains("vouch: pass: 1 pass, 1 covered"), "{text}");
    let rec = record(r.path());
    assert!(rec.contains("\"check\":\"small\""), "{rec}");
    assert!(rec.contains("\"outcome\":\"covered\""), "{rec}");
    assert!(rec.contains("\"by\":\""), "{rec}");
    let o = vouch(r.path(), &["run"]);
    assert!(out(&o).contains("nothing to run, 2 cached"), "{}", out(&o));
}

#[test]
fn a_dependent_of_a_failed_check_is_not_run() {
    let aux = tempfile::tempdir().unwrap();
    let marker = aux.path().join("ran");
    let cfg = format!(
        "[check.a]\nrun = \"exit 1\"\n\n[check.b]\nrun = \"touch {}\"\nafter = [\"a\"]\n",
        marker.display()
    );
    let r = repo(&cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("not_run   b"), "{text}");
    assert!(text.contains("after a failed"), "{text}");
    assert!(
        text.contains("vouch: fail: 1 fail (a), 1 not_run"),
        "{text}"
    );
    assert!(!marker.exists());
    assert!(!record(r.path()).contains("\"check\":\"b\""));
}

#[test]
fn ctrl_c_kills_the_group_and_records_nothing() {
    let aux = tempfile::tempdir().unwrap();
    let pid = aux.path().join("pid");
    let marker = aux.path().join("ran");
    let cfg = format!(
        "[check.slow]\nrun = \"sleep 60 & echo $! > {}; wait\"\n\n[check.later]\nrun = \"touch {}\"\nafter = [\"slow\"]\n",
        pid.display(),
        marker.display()
    );
    let r = repo(&cfg, &[]);
    let child = Command::new(bin())
        .args(["run", "--dir"])
        .arg(r.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let grandchild = wait_for_file(&pid);
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let start = Instant::now();
    let o = child.wait_with_output().unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("killed    slow"), "{text}");
    assert!(text.contains("not_run   later"), "{text}");
    assert!(
        text.contains("vouch: fail: 1 killed (slow), 1 not_run"),
        "{text}"
    );
    wait_dead(&grandchild);
    assert!(!marker.exists());
    assert_eq!(record(r.path()), "");
}

#[test]
fn a_protected_config_with_another_command_shows_as_its_own_entry() {
    let cfg = "[check.t]\nrun = \"true\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    std::fs::write(
        r.path().join("vouch.toml"),
        "[check.t]\nrun = \"echo local\"\ninputs = [\"a.txt\"]\n",
    )
    .unwrap();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains("2 selected"), "{text}");
    assert!(text.contains("pass      t "), "{text}");
    assert!(text.contains("pass      t@main"), "{text}");
    // The same config on both sides collapses.
    git(r.path(), &["checkout", "-q", "--", "vouch.toml"]);
    let o = vouch(r.path(), &["run", "--all"]);
    assert!(out(&o).contains("1 selected"), "{}", out(&o));
    assert!(!out(&o).contains("t@main"), "{}", out(&o));
}

#[test]
// Requirement: RF-SCH-1
fn independent_checks_run_in_parallel() {
    let aux = tempfile::tempdir().unwrap();
    let stamps = aux.path().join("stamps");
    let mut cfg = String::from("[run]\njobs = 8\n");
    for i in 0..8 {
        cfg.push_str(&format!(
            "\n[check.c{i}]\nrun = \"echo start >> {s}; sleep 1; echo end >> {s}\"\n",
            s = stamps.display()
        ));
    }
    let r = repo(&cfg, &[]);
    let start = Instant::now();
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let elapsed = start.elapsed();
    let lines: Vec<String> = std::fs::read_to_string(&stamps)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 16);
    assert!(lines[..8].iter().all(|l| l == "start"), "{lines:?}");
    assert!(lines[8..].iter().all(|l| l == "end"), "{lines:?}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
}

#[test]
// Requirement: RF-SCH-1
fn after_orders_and_not_with_is_symmetric_under_parallelism() {
    let aux = tempfile::tempdir().unwrap();
    let f = aux.path().join("stamps");
    let cmd = |n: &str| {
        format!(
            "echo start {n} >> {s}; sleep 2; echo end {n} >> {s}",
            s = f.display()
        )
    };
    let mut cfg = String::from("[run]\njobs = 8\n");
    for n in ["p1", "p2", "p3", "p4"] {
        cfg.push_str(&format!("\n[check.{n}]\nrun = \"{}\"\n", cmd(n)));
    }
    // Only n1 names n2; the exclusion holds both ways.
    cfg.push_str(&format!(
        "\n[check.n1]\nrun = \"{}\"\nnot_with = [\"n2\"]\n",
        cmd("n1")
    ));
    cfg.push_str(&format!("\n[check.n2]\nrun = \"{}\"\n", cmd("n2")));
    cfg.push_str(&format!(
        "\n[check.z]\nrun = \"{}\"\nafter = [\"p1\"]\n",
        cmd("z")
    ));
    let r = repo(&cfg, &[]);
    let start = Instant::now();
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(start.elapsed() < Duration::from_secs(12));
    let text = std::fs::read_to_string(&f).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let pos = |l: &str| lines.iter().position(|x| *x == l).unwrap();
    // p1..p4 and one of n1, n2 start together before anything ends.
    let first_end = lines.iter().position(|l| l.starts_with("end")).unwrap();
    assert_eq!(first_end, 5, "{lines:?}");
    for n in ["p1", "p2", "p3", "p4"] {
        assert!(pos(&format!("start {n}")) < first_end, "{lines:?}");
    }
    // `after` orders.
    assert!(pos("end p1") < pos("start z"), "{lines:?}");
    // `not_with` never overlaps, in either direction.
    assert!(
        pos("end n1") < pos("start n2") || pos("end n2") < pos("start n1"),
        "{lines:?}"
    );
}

#[test]
// Requirement: RF-REC-1
fn two_worktrees_share_one_record() {
    let cfg = "[check.a]\nrun = \"sleep 1\"\n\n[check.b]\nrun = \"sleep 1\"\n";
    let r = repo(cfg, &[]);
    let aux = tempfile::tempdir().unwrap();
    let wt2 = aux.path().join("wt2");
    let wt2_arg = wt2.to_str().unwrap();
    git(r.path(), &["worktree", "add", "-q", "-b", "other", wt2_arg]);
    // Both worktrees run at once, one check each.
    let spawn = |dir: &Path, name: &str| {
        Command::new(bin())
            .args(["run", "--only", name, "--dir"])
            .arg(dir)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let c1 = spawn(r.path(), "a");
    let c2 = spawn(&wt2, "b");
    assert_eq!(code(&c1.wait_with_output().unwrap()), 0);
    assert_eq!(code(&c2.wait_with_output().unwrap()), 0);
    let rec = record(r.path());
    assert_eq!(rec.lines().count(), 2, "{rec}");
    for l in rec.lines() {
        assert!(l.starts_with('{') && l.ends_with('}'), "{rec}");
    }
    // The second worktree has equal content: both passes count there.
    let o = vouch(&wt2, &["run"]);
    assert!(out(&o).contains("nothing to run, 2 cached"), "{}", out(&o));
}

fn spawn_run(dir: &Path) -> std::process::Child {
    Command::new(bin())
        .args(["run", "--dir"])
        .arg(dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn sigint(child: &std::process::Child) {
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn a_check_that_traps_the_signal_and_exits_zero_is_not_a_pass() {
    let aux = tempfile::tempdir().unwrap();
    let pid = aux.path().join("pid");
    let gate = aux.path().join("gate");
    let cfg = format!(
        "[check.t]\nrun = \"trap 'exit 0' TERM; if test -f {g}; then exit 0; fi; sleep 30 & echo $! > {p}; wait\"\n",
        g = gate.display(),
        p = pid.display()
    );
    let r = repo(&cfg, &[]);
    let child = spawn_run(r.path());
    let grandchild = wait_for_file(&pid);
    sigint(&child);
    let o = child.wait_with_output().unwrap();
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("killed    t"), "{text}");
    assert!(!text.contains("1 pass"), "{text}");
    wait_dead(&grandchild);
    assert_eq!(record(r.path()), "");
    // The next run executes it again.
    std::fs::write(&gate, "x").unwrap();
    let o = vouch(r.path(), &["run"]);
    assert!(out(&o).contains("1 selected, 0 cached"), "{}", out(&o));
    assert_eq!(code(&o), 0);
}

#[test]
fn ctrl_c_during_a_precondition_exits_one() {
    let aux = tempfile::tempdir().unwrap();
    let pid = aux.path().join("pid");
    let cfg = format!(
        "[check.a]\nrun = \"true\"\nrequire = \"echo $$ > {}; sleep 30\"\n",
        pid.display()
    );
    let r = repo(&cfg, &[]);
    let child = spawn_run(r.path());
    wait_for_file(&pid);
    sigint(&child);
    let start = Instant::now();
    let o = child.wait_with_output().unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert_eq!(record(r.path()), "");
}

#[test]
fn the_protected_tip_is_the_branch_not_a_tag_of_the_same_name() {
    let r = repo("[check.t]\nrun = \"echo old\"\n", &[]);
    git(r.path(), &["tag", "main"]);
    std::fs::write(
        r.path().join("vouch.toml"),
        "[check.t]\nrun = \"echo branch\"\n",
    )
    .unwrap();
    commit_all(r.path());
    std::fs::write(
        r.path().join("vouch.toml"),
        "[check.t]\nrun = \"echo local\"\n",
    )
    .unwrap();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 0, "{text}");
    assert!(text.contains("t@main"), "{text}");
    let folders = run_folders(r.path());
    let log = std::fs::read_to_string(folders[0].join("t@main.log")).unwrap();
    assert!(log.starts_with("# vouch: echo branch"), "{log}");
}

const BIG_SMALL: &str = "[check.big]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n[check.small]\nrun = \"exit 1\"\ninputs = [\"a.txt\"]\n";

#[test]
fn coverage_does_not_cross_sides_when_the_covers_differ() {
    // `small@main` fails after `big` has covered `small`: a failure that comes
    // first would keep the covered line away (the same name and fingerprint).
    // `small@main` waits for the covered line, so it fails after it.
    let t = tempfile::tempdir().unwrap();
    let record = t.path().join(".git/vouch/record.jsonl");
    let mark = t.path().join(".git/gave-up");
    let wait = format!(
        "n=0; until grep -q :.covered {}; do n=$((n+1)); \
         if test $n -gt 400; then touch {}; exit 3; fi; sleep 0.05; done; exit 1",
        record.display(),
        mark.display()
    );
    let slow = BIG_SMALL.replace("exit 1", &wait);
    let r = repo_in(t, &slow, &[("a.txt", "a\n")]);
    let local = slow.replace(
        "inputs = [\"a.txt\"]\n\n[check.small]",
        "inputs = [\"a.txt\"]\ncovers = [\"small\"]\n\n[check.small]",
    );
    std::fs::write(r.path().join("vouch.toml"), local).unwrap();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    // The protected side has no covers: its `small` runs and fails.
    assert!(!mark.exists(), "the wait ran out: {text}");
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("covered   small "), "{text}");
    assert!(text.contains("fail      small@main"), "{text}");
    assert!(text.contains("pass      big@main"), "{text}");
}

#[test]
fn a_covered_check_whose_input_changes_is_discarded() {
    let cfg = "[check.big]\nrun = \"echo x >> s.txt\"\ninputs = [\"a.txt\"]\ncovers = [\"small\"]\n\n[check.small]\nrun = \"exit 1\"\ninputs = [\"s.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n"), ("s.txt", "s\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("pass      big"), "{text}");
    assert!(text.contains("discarded small"), "{text}");
    assert!(!record(r.path()).contains("\"check\":\"small\""));
}

#[test]
fn a_covered_pass_is_void_when_the_covering_check_changes_and_fails() {
    let cfg = "[check.big]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncovers = [\"small\"]\n\n[check.small]\nrun = \"exit 1\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    assert_eq!(code(&vouch(r.path(), &["run"])), 0);
    std::fs::write(
        r.path().join("vouch.toml"),
        cfg.replace("run = \"true\"", "run = \"exit 1\""),
    )
    .unwrap();
    commit_all(r.path());
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("fail      big"), "{text}");
    assert!(text.contains("not_run   small"), "{text}");
    assert!(text.contains("2 selected, 0 cached"), "{text}");
    assert!(!text.contains("\ncached "), "{text}");
}

#[test]
fn a_discarded_covered_check_stops_its_dependents() {
    let cfg = "[check.big]\nrun = \"echo x >> s.txt\"\ninputs = [\"a.txt\"]\ncovers = [\"small\"]\n\n[check.small]\nrun = \"exit 1\"\ninputs = [\"s.txt\"]\n\n[check.dep]\nrun = \"true\"\nafter = [\"small\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n"), ("s.txt", "s\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("discarded small"), "{text}");
    assert!(text.contains("not_run   dep"), "{text}");
    assert!(text.contains("after small failed"), "{text}");
    assert!(!record(r.path()).contains("\"check\":\"dep\""));
}

fn set_branch(r: &TempDir, value: &str) {
    git(r.path(), &["config", "vouch.branch", value]);
}

#[test]
fn the_protected_branch_may_be_written_as_a_full_ref() {
    let r = repo("[check.guard]\nrun = \"exit 1\"\n", &[]);
    std::fs::write(
        r.path().join("vouch.toml"),
        "[check.guard]\nrun = \"true\"\n",
    )
    .unwrap();
    set_branch(&r, "refs/heads/main");
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{text}");
    assert!(text.contains("fail      guard@main"), "{text}");
}

#[test]
fn an_invalid_protected_branch_name_exits_two() {
    for bad in ["bad..name", "-x", "refs/heads/", "a b"] {
        let r = repo("[check.a]\nrun = \"true\"\n", &[]);
        set_branch(&r, bad);
        let o = vouch(r.path(), &["run"]);
        assert_eq!(code(&o), 2, "{bad}: {}{}", out(&o), err(&o));
        assert_eq!(record(r.path()), "", "{bad}");
    }
}

#[test]
fn a_missing_protected_branch_means_no_protected_config() {
    let r = repo("[check.a]\nrun = \"true\"\n", &[]);
    set_branch(&r, "nowhere");
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(!out(&o).contains("@nowhere"), "{}", out(&o));
}

#[test]
fn a_covering_check_that_differs_keeps_the_covered_one_apart() {
    let side = |run: &str| {
        format!(
            "[check.a]\nrun = \"{run}\"\ninputs = [\"a.txt\"]\ncovers = [\"b\"]\n\n[check.b]\nrun = \"true\"\ninputs = [\"a.txt\"]\n"
        )
    };
    let r = repo(&side("true"), &[("a.txt", "a\n")]);
    std::fs::write(r.path().join("vouch.toml"), side("echo local")).unwrap();
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 0, "{text}");
    for n in ["a", "a@main", "b", "b@main"] {
        assert!(
            text.contains(&format!(" {n} ")) || text.contains(&format!(" {n}\n")),
            "{n}: {text}"
        );
    }
}

#[test]
// Requirement: RF-SCH-1
fn exclusive_runs_alone() {
    let aux = tempfile::tempdir().unwrap();
    let f = aux.path().join("stamps");
    let cmd = |n: &str| {
        format!(
            "echo start {n} >> {s}; sleep 1; echo end {n} >> {s}",
            s = f.display()
        )
    };
    let mut cfg = String::from("[run]\njobs = 4\n");
    for n in ["a", "b", "c"] {
        cfg.push_str(&format!("\n[check.{n}]\nrun = \"{}\"\n", cmd(n)));
    }
    cfg.push_str(&format!(
        "\n[check.e]\nrun = \"{}\"\nexclusive = true\n",
        cmd("e")
    ));
    let r = repo(&cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let text = std::fs::read_to_string(&f).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8, "{lines:?}");
    let pos = |l: &str| lines.iter().position(|x| *x == l).unwrap();
    let (s, e) = (pos("start e"), pos("end e"));
    // Nothing starts or ends between the exclusive check's start and end.
    assert_eq!(e, s + 1, "{lines:?}");
}

#[test]
fn only_the_newest_keep_runs_folders_stay() {
    let cfg = "[run]\nkeep_runs = 2\n\n[check.a]\nrun = \"true\"\n";
    let r = repo(cfg, &[]);
    for _ in 0..4 {
        assert_eq!(code(&vouch(r.path(), &["run", "--all"])), 0);
        // Run ids carry the second.
        std::thread::sleep(Duration::from_millis(1100));
    }
    let folders = run_folders(r.path());
    assert_eq!(folders.len(), 2, "{folders:?}");
    assert!(folders.iter().all(|f| f.join("done").is_file()));
}
