use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}");
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn init(d: &Path) {
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "user.name", "Test"]);
    git(d, &["config", "user.email", "test@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(d: &Path, msg: &str) {
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", msg]);
}

/// A repository on `main` with `vouch.toml` and `a.txt` committed.
fn repo(config: &str) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    init(d);
    std::fs::write(d.join("vouch.toml"), config).unwrap();
    std::fs::write(d.join("a.txt"), "one").unwrap();
    commit_all(d, "init");
    t
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(args)
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

fn path(t: &TempDir) -> PathBuf {
    t.path().to_path_buf()
}

const ONE: &str = "[check.t]\nrun = \"true\"\ninputs = [\"a.txt\"]\n";

#[test]
fn pass_after_run_on_a_clean_committed_tree() {
    let t = repo(&format!(
        "{ONE}[check.slow]\nrun = \"false\"\ninputs = [\"a.txt\"]\nmanual = true\n"
    ));
    let d = path(&t);
    let before = vouch(&d, &["status"]);
    assert_eq!(code(&before), 1, "{}", out(&before));
    assert!(out(&before).contains("vouch status: fail: 1 of 1 entries missing at "));
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let short = git(&d, &["rev-parse", "--short=7", "HEAD"]);
    assert_eq!(
        out(&o),
        format!("vouch status: pass: 1 entries passed at {short}\n")
    );
}

#[test]
fn missing_after_an_input_change_is_committed() {
    let t = repo(ONE);
    let d = path(&t);
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    std::fs::write(d.join("a.txt"), "two").unwrap();
    // A change that is not committed does not matter to status.
    assert_eq!(code(&vouch(&d, &["status"])), 0);
    commit_all(&d, "change");
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "missing   t commit config");
    assert!(lines[1].starts_with("vouch status: fail: 1 of 1 entries missing at "));
    assert!(lines[1].ends_with("(t)"));
    assert_eq!(lines.len(), 2);
}

#[test]
fn a_protected_check_that_differs_shows_with_the_protected_config() {
    let t = repo(ONE);
    let d = path(&t);
    git(&d, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(
        d.join("vouch.toml"),
        "[check.t]\nrun = \"true # changed\"\ninputs = [\"a.txt\"]\n",
    )
    .unwrap();
    commit_all(&d, "change the check");
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert!(text.contains("missing   t commit config\n"), "{text}");
    assert!(
        text.contains("missing   t protected branch config\n"),
        "{text}"
    );
    assert!(text.contains("2 of 2 entries missing"), "{text}");
    assert!(text.contains("(t, t@main)"), "{text}");
}

#[test]
fn identical_definitions_collapse_to_one_entry() {
    let t = repo(ONE);
    let d = path(&t);
    git(&d, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(d.join("b.txt"), "x").unwrap();
    commit_all(&d, "unrelated");
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert!(text.contains("1 of 1 entries missing"), "{text}");
    assert_eq!(text.matches("missing   ").count(), 1, "{text}");
}

const COVER: &str = "[check.big]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncovers = [\"small\"]\n\
[check.small]\nrun = \"true\"\ninputs = [\"a.txt\"]\n";

#[test]
fn a_covered_pass_counts_within_one_side() {
    let t = repo(COVER);
    let d = path(&t);
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    assert!(std::fs::read_to_string(d.join(".git/vouch/record.jsonl"))
        .unwrap()
        .contains("\"outcome\":\"covered\""));
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("2 entries passed"));

    // The local covering check changes: the protected side still passes, the
    // local `small` is not accepted through the protected pass of `big`.
    git(&d, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(
        d.join("vouch.toml"),
        COVER.replace(
            "[check.big]\nrun = \"true\"",
            "[check.big]\nrun = \"true # x\"",
        ),
    )
    .unwrap();
    commit_all(&d, "change big");
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert!(text.contains("2 of 4 entries missing"), "{text}");
    assert!(text.contains("missing   big   commit config\n"), "{text}");
    assert!(text.contains("missing   small commit config\n"), "{text}");
    assert!(!text.contains("protected branch config"), "{text}");
}

#[test]
fn a_tag_named_like_the_branch_does_not_win() {
    let t = repo(ONE);
    let d = path(&t);
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    // A tag `main` on a commit whose config has one more check.
    git(&d, &["checkout", "-q", "-b", "other"]);
    std::fs::write(
        d.join("vouch.toml"),
        format!("{ONE}[check.evil]\nrun = \"false\"\ninputs = [\"a.txt\"]\n"),
    )
    .unwrap();
    commit_all(&d, "evil");
    git(&d, &["tag", "main"]);
    git(&d, &["checkout", "-q", "main"]);
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("1 entries passed"), "{}", out(&o));
}

#[test]
fn neither_config_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    init(d);
    std::fs::write(d.join("a.txt"), "one").unwrap();
    commit_all(d, "init");
    // The work tree has a vouch.toml, no commit has one.
    std::fs::write(d.join("vouch.toml"), ONE).unwrap();
    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 2);
    assert!(String::from_utf8_lossy(&o.stderr).contains("no vouch.toml"));
    let o = vouch(d, &["status", "--json"]);
    assert_eq!(code(&o), 2);
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["command"], "status");
    assert_eq!(v["error"]["exit"], 2);
}

#[test]
fn json_shape() {
    let t = repo(ONE);
    let d = path(&t);
    let o = vouch(&d, &["status", "--json"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert_eq!(text.lines().count(), 1);
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    let head = git(&d, &["rev-parse", "HEAD"]);
    assert_eq!(v["version"], 1);
    assert_eq!(v["command"], "status");
    assert_eq!(v["ref"], "HEAD");
    assert_eq!(v["commit"], head.as_str());
    assert_eq!(v["verdict"], "fail");
    assert_eq!(v["exit"], 1);
    let c = &v["checks"][0];
    assert_eq!(c["check"], "t");
    assert_eq!(c["config"], "local");
    assert_eq!(c["outcome"], "missing");
    assert_eq!(c["fp"].as_str().unwrap().len(), 64);
    assert_eq!(v["checks"].as_array().unwrap().len(), 1);

    assert_eq!(code(&vouch(&d, &["run"])), 0);
    let o = vouch(&d, &["status", "--json"]);
    assert_eq!(code(&o), 0);
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["verdict"], "pass");
    assert_eq!(v["exit"], 0);
    assert_eq!(v["checks"].as_array().unwrap().len(), 0);
}

#[test]
fn status_of_an_older_ref() {
    let t = repo(ONE);
    let d = path(&t);
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    let first = git(&d, &["rev-parse", "--short=7", "HEAD"]);
    std::fs::write(d.join("a.txt"), "two").unwrap();
    commit_all(&d, "change");
    assert_eq!(code(&vouch(&d, &["status"])), 1);
    let o = vouch(&d, &["status", "HEAD~1"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains(&format!("at {first}")));
    let o = vouch(&d, &["status", "no-such-ref"]);
    assert_eq!(code(&o), 2);
}

const COMPUTED: &str =
    "[check.c]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncomputed = \"ls extra-*.txt 2>/dev/null || true\"\n";

#[test]
fn computed_inputs_come_from_an_export_of_the_judged_commit() {
    let t = repo(COMPUTED);
    let d = path(&t);
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    // A change that only alters the computed set.
    std::fs::write(d.join("extra-1.txt"), "x").unwrap();
    commit_all(&d, "list a file");
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("missing   c commit config"));
    // The older commit is judged by its own content.
    let o = vouch(&d, &["status", "HEAD~1"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
}

#[test]
fn computed_command_sees_the_commit_not_the_worktree() {
    let t = repo(COMPUTED);
    let d = path(&t);
    std::fs::write(d.join("extra-1.txt"), "x").unwrap();
    commit_all(&d, "list extra-1");
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    // The worktree no longer has the file; the commit does.
    std::fs::remove_file(d.join("extra-1.txt")).unwrap();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    // Reverse: a commit adds extra-2 and was not run; the worktree lacks it.
    std::fs::write(d.join("extra-1.txt"), "x").unwrap();
    std::fs::write(d.join("extra-2.txt"), "x").unwrap();
    commit_all(&d, "list extra-2");
    std::fs::remove_file(d.join("extra-2.txt")).unwrap();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("missing   c commit config"));
}

#[test]
fn a_failing_computed_command_counts_as_missing() {
    let t = repo("[check.c]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncomputed = \"exit 3\"\n");
    let d = path(&t);
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("missing   c commit config"), "{}", out(&o));
    let o = vouch(&d, &["status", "--json"]);
    assert_eq!(code(&o), 1);
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["verdict"], "fail");
    let c = &v["checks"][0];
    assert_eq!(c["check"], "c");
    assert_eq!(c["outcome"], "missing");
    assert!(c["fp"].is_null());
}

fn wait_for_file(p: &Path) -> String {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        if let Ok(s) = std::fs::read_to_string(p) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("{} did not appear", p.display());
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn ctrl_c_stops_computed_and_removes_the_export() {
    let aux = tempfile::tempdir().unwrap();
    let tmp = aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let pid = aux.path().join("pid");
    let t = repo(&format!(
        "[check.c]\nrun = \"true\"\ninputs = [\"a.txt\"]\ncomputed = \"sleep 30 & echo $! > {}; wait\"\n",
        pid.display()
    ));
    let child = Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["status", "--dir"])
        .arg(t.path())
        .env("TMPDIR", &tmp)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let sleeper = wait_for_file(&pid);
    let k = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(k.success());
    let start = std::time::Instant::now();
    let o = child.wait_with_output().unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("interrupted"));
    let t0 = std::time::Instant::now();
    while alive(&sleeper) && t0.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(&sleeper));
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
}

/// `main` has `t` and `o` passed; a branch changes `a.txt` and weakens `t`.
fn weakened(local: &str) -> String {
    let base = format!("{ONE}[check.o]\nrun = \"true\"\ninputs = [\"b.txt\"]\n");
    let t = repo(&base);
    let d = path(&t);
    std::fs::write(d.join("b.txt"), "b").unwrap();
    commit_all(&d, "b");
    assert_eq!(code(&vouch(&d, &["run"])), 0);
    git(&d, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(d.join("a.txt"), "changed").unwrap();
    std::fs::write(
        d.join("vouch.toml"),
        format!("{local}[check.o]\nrun = \"true\"\ninputs = [\"b.txt\"]\n"),
    )
    .unwrap();
    commit_all(&d, "weaken");
    let o = vouch(&d, &["status"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    // Keep the repository alive until here.
    drop(t);
    out(&o)
}

fn only_protected_missing(text: &str) {
    assert!(
        text.contains("missing   t protected branch config\n"),
        "{text}"
    );
    assert_eq!(text.matches("missing   ").count(), 1, "{text}");
    assert!(text.contains("(t@main)"), "{text}");
}

#[test]
fn a_branch_that_makes_a_protected_check_manual_still_needs_it() {
    only_protected_missing(&weakened(&format!("{}manual = true\n", ONE)));
}

#[test]
fn a_branch_that_deletes_a_protected_check_still_needs_it() {
    only_protected_missing(&weakened(""));
}

#[test]
fn a_branch_that_drops_the_run_of_a_protected_check_still_needs_it() {
    only_protected_missing(&weakened(
        "[check.t]\non_file = \"true\"\ninputs = [\"a.txt\"]\n",
    ));
}

#[test]
fn a_protected_ref_that_is_not_a_commit_is_an_error() {
    let t = repo(ONE);
    let d = path(&t);
    let blob = git(&d, &["hash-object", "-w", "a.txt"]);
    std::fs::write(d.join(".git/refs/heads/main"), format!("{blob}\n")).unwrap();
    assert_eq!(code(&vouch(&d, &["status", "--json"])), 2);
    assert_eq!(code(&vouch(&d, &["status"])), 2);
    assert_eq!(code(&vouch(&d, &["run"])), 2);
}

#[test]
fn a_protected_ref_file_with_garbage_is_an_error() {
    let t = repo(ONE);
    let d = path(&t);
    std::fs::write(d.join(".git/refs/heads/main"), "garbage\n").unwrap();
    assert_eq!(code(&vouch(&d, &["status", "--json"])), 2);
    assert_eq!(code(&vouch(&d, &["status"])), 2);
    assert_eq!(code(&vouch(&d, &["run"])), 2);
}

#[test]
fn a_protected_ref_that_is_a_dangling_symref_is_an_error() {
    let t = repo(ONE);
    let d = path(&t);
    std::fs::write(d.join(".git/refs/heads/main"), "ref: refs/heads/nowhere\n").unwrap();
    assert_eq!(code(&vouch(&d, &["status"])), 2);
    assert_eq!(code(&vouch(&d, &["run"])), 2);
}
