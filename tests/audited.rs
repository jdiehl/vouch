//! Audited lines, `prune.json` and the causes message of the audit.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::Value;

mod common;
use common::*;

fn commit_text(d: &Path, text: &str, passed: bool) -> String {
    write(d, "src/a.txt", &format!("v-{text}"));
    if passed {
        let o = vouch(d, &["run"]);
        assert_eq!(code(&o), 0, "{}", out(&o));
    }
    git(d, &["commit", "-q", "-am", text]);
    git(d, &["rev-parse", "HEAD"])
}

/// A commit that adds `src/side.txt`, so that it merges without conflict.
fn side_commit(d: &Path) -> String {
    write(d, "src/side.txt", "side");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "side"]);
    git(d, &["rev-parse", "HEAD"])
}

fn audit(d: &Path, base: &str) -> Output {
    vouch(d, &["status", "main", "--since", base])
}

fn audit_json(d: &Path, base: &str) -> (i32, Value) {
    let o = vouch(d, &["status", "main", "--since", base, "--json"]);
    let v = serde_json::from_str(out(&o).trim())
        .unwrap_or_else(|e| panic!("not json ({e}): {}{}", out(&o), err(&o)));
    (code(&o), v)
}

fn result_of(v: &Value, commit: &str) -> String {
    v["commits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["commit"] == commit)
        .unwrap_or_else(|| panic!("{commit} not in {v}"))["result"]
        .as_str()
        .unwrap()
        .to_string()
}

fn entry_of<'a>(v: &'a Value, commit: &str) -> &'a Value {
    v["commits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["commit"] == commit)
        .unwrap()
}

fn record_path(d: &Path) -> PathBuf {
    d.join(".git/vouch/record.jsonl")
}

fn prune_path(d: &Path) -> PathBuf {
    d.join(".git/vouch/prune.json")
}

fn record_lines(d: &Path) -> Vec<String> {
    std::fs::read_to_string(record_path(d))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn audited_lines(d: &Path) -> Vec<Value> {
    record_lines(d)
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["kind"] == "audited")
        .collect()
}

fn append_raw(d: &Path, text: &str) {
    std::fs::create_dir_all(d.join(".git/vouch")).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(record_path(d))
        .unwrap();
    writeln!(f, "{text}").unwrap();
}

fn audited_text(commit: &str) -> String {
    format!(
        "{{\"v\":1,\"ts\":\"2026-01-01T00:00:00.000Z\",\"kind\":\"audited\",\"commit\":\"{commit}\",\"wt\":\"w\"}}"
    )
}

fn write_prune(d: &Path, text: &str) {
    std::fs::write(prune_path(d), text).unwrap();
    std::fs::set_permissions(prune_path(d), std::fs::Permissions::from_mode(0o600)).unwrap();
}

const OLD_LINE: &str = r#"{"v":1,"ts":"2000-01-01T00:00:00.000Z","check":"zz","fp":"aa","outcome":"pass","attempts":1,"secs":1.0,"run":"r","wt":"w"}"#;

/// A repository with a passed commit and an unpassed one after the base.
fn passed_then_unpassed() -> (tempfile::TempDir, String, String, String) {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let good = commit_text(d, "first", true);
    let bad = commit_text(d, "second", false);
    (t, base, good, bad)
}

// Requirement: RF-AUD-3
#[test]
fn the_audit_writes_one_audited_line_per_passed_commit_and_none_for_the_others() {
    let (t, base, good, bad) = passed_then_unpassed();
    let d = t.path();
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(v["audited_written"], 1, "{v}");
    assert!(v["audit_note"].is_null(), "{v}");
    let lines = audited_lines(d);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["commit"], good.as_str());
    assert_eq!(lines[0]["v"], 1);
    assert!(lines[0]["ts"].is_string() && lines[0]["wt"].is_string());
    for key in ["check", "fp", "outcome"] {
        assert!(lines[0].get(key).is_none(), "{key} in {}", lines[0]);
    }
    assert!(!record_lines(d).iter().any(|l| l.contains(&bad)));
    // A second audit writes nothing more and still says `audited`.
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1);
    assert_eq!(v["audited_written"], 0, "{v}");
    assert_eq!(result_of(&v, &good), "audited");
    assert_eq!(result_of(&v, &bad), "missing");
    assert_eq!(audited_lines(d).len(), 1);
}

// Requirement: RF-AUD-3
#[test]
fn a_merge_commit_and_a_base_that_is_no_ancestor_write_no_audited_line() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    // Not an ancestor: a commit on another branch.
    git(d, &["checkout", "-q", "-b", "side"]);
    let side = side_commit(d);
    git(d, &["checkout", "-q", "main"]);
    let one = commit_text(d, "one", true);
    let o = vouch(d, &["status", "main", "--since", &side]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(audited_lines(d).is_empty());
    // A merge in the range is a violation and is not audited, the others are.
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &merge), "merge");
    let lines = audited_lines(d);
    assert!(
        lines.iter().all(|l| l["commit"] != merge.as_str()),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l["commit"] == one.as_str()),
        "{lines:?}"
    );
}

// Requirement: RF-AUD-3
#[test]
fn an_audited_commit_is_still_a_merge_violation_when_the_line_exists() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    git(d, &["checkout", "-q", "-b", "side"]);
    side_commit(d);
    git(d, &["checkout", "-q", "main"]);
    commit_text(d, "one", true);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    append_raw(d, &audited_text(&merge));
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &merge), "merge");
}

// Requirement: RF-AUD-3
#[test]
fn an_audited_commit_is_still_an_error_without_a_config_or_with_an_invalid_one() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    // `vouch.toml` goes; the next commit has none on either side.
    git(d, &["rm", "-q", "vouch.toml"]);
    git(d, &["commit", "-q", "-m", "drop the config"]);
    write(d, "src/a.txt", "no config");
    git(d, &["commit", "-q", "-am", "no config on either side"]);
    let none = git(d, &["rev-parse", "HEAD"]);
    // Then a config that does not parse.
    write(d, "vouch.toml", "[[[ not toml");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "invalid config"]);
    let invalid = git(d, &["rev-parse", "HEAD"]);
    for c in [&none, &invalid] {
        append_raw(d, &audited_text(c));
    }
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &none), "error", "{v}");
    assert_eq!(result_of(&v, &invalid), "error", "{v}");
}

// Requirement: RF-AUD-3
#[test]
fn an_audited_commit_still_passes_after_the_versions_output_changes() {
    let t = bare_start();
    let d = t.path();
    let counter = tempfile::tempdir().unwrap();
    let file = counter.path().join("version");
    std::fs::write(&file, "1").unwrap();
    write(
        d,
        "vouch.toml",
        &format!("[versions]\nv = \"cat {}\"\n{CONFIG}", file.display()),
    );
    git(d, &["commit", "-q", "-am", "versions"]);
    let base = main_at(d);
    let one = commit_text(d, "one", true);
    let two = commit_text(d, "two", true);
    // Audit the first commit only: it becomes audited.
    let o = vouch(d, &["status", &one, "--since", &base]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(audited_lines(d).len(), 1);
    std::fs::write(&file, "2").unwrap();
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &one), "audited", "{v}");
    assert_eq!(result_of(&v, &two), "missing", "{v}");
}

// Requirement: RF-AUD-2
#[test]
fn weakened_config_is_listed_also_for_an_audited_commit() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    write(
        d,
        "vouch.toml",
        &CONFIG.replace("run = \"true\"", "run = \"true # changed\""),
    );
    let one = commit_text(d, "one", true);
    let o = audit(d, &base);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(audited_lines(d).len(), 1);
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 0, "{v}");
    assert_eq!(result_of(&v, &one), "audited");
    assert!(
        !v["weakened"].as_array().unwrap().is_empty(),
        "no weakened entry: {v}"
    );
    let o = audit(d, &base);
    assert!(out(&o).contains("weakened"), "{}", out(&o));
}

// Requirement: RF-AUD-3
#[test]
fn a_later_fail_keeps_the_audit_green_but_status_of_the_commit_reports_it() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let one = commit_text(d, "one", true);
    let o = audit(d, &base);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let pass = record_lines(d)
        .into_iter()
        .rev()
        .find(|l| l.contains("\"outcome\":\"pass\""))
        .unwrap();
    append_raw(
        d,
        &pass.replace("\"outcome\":\"pass\"", "\"outcome\":\"fail\""),
    );
    let o = audit(d, &base);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["status", &one]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains("failed after its last pass"),
        "{}",
        out(&o)
    );
}

// Requirement: RF-AUD-3
#[test]
fn nothing_but_the_audit_reads_audited_lines() {
    let t = setup();
    let d = t.path();
    // Make the record exist.
    branch_commit(d, "pre", "x", true);
    let before = main_at(d);
    let c = branch_commit(d, "feat", "two", false);
    append_raw(d, &audited_text(&c));
    // The gate refuses the landing.
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success(), "landed on an audited line");
    assert_eq!(main_at(d), before);
    // Plain status, plan and run behave as without the line.
    git(d, &["checkout", "-q", "feat"]);
    let o = vouch(d, &["status", &c]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["plan", "--json"]);
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["checks"][0]["action"], "run", "{v}");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("pass"), "{}", out(&o));
}

// Requirement: RF-AUD-3
#[test]
fn a_malformed_audited_line_or_one_for_another_commit_grants_nothing() {
    let (t, base, good, bad) = passed_then_unpassed();
    let d = t.path();
    let other = "0".repeat(40);
    let last = if bad.ends_with('0') { '1' } else { '0' };
    let near = format!("{}{last}", &bad[..39]);
    for line in [
        // another commit, also one that differs in the last digit only
        audited_text(&other),
        audited_text(&near),
        // short, upper-case and empty commit ids
        audited_text(&good[..39]),
        audited_text(&bad.to_uppercase()),
        audited_text(""),
        // no commit, a number, an unknown version, another kind
        r#"{"v":1,"ts":"x","kind":"audited","wt":"w"}"#.to_string(),
        r#"{"v":1,"ts":"x","kind":"audited","commit":7,"wt":"w"}"#.to_string(),
        audited_text(&bad).replace("\"v\":1", "\"v\":2"),
        audited_text(&bad).replace("audited", "audit"),
        // a truncated line
        audited_text(&bad)[..60].to_string(),
    ] {
        append_raw(d, &line);
    }
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &bad), "missing", "{v}");
    assert_eq!(result_of(&v, &good), "pass", "{v}");
}

// Requirement: RF-REC-1
#[test]
fn doctor_counts_a_malformed_audited_line_as_unparsable_and_a_valid_one_as_fine() {
    let (t, base, good, _bad) = passed_then_unpassed();
    let d = t.path();
    let o = audit(d, &base);
    assert_eq!(code(&o), 1);
    assert_eq!(audited_lines(d).len(), 1);
    let o = vouch(d, &["doctor"]);
    assert!(!out(&o).contains("do not parse"), "{}", out(&o));
    append_raw(d, &audited_text(&good[..10]));
    let o = vouch(d, &["doctor"]);
    assert!(out(&o).contains("1 line(s)"), "{}", out(&o));
    assert!(out(&o).contains("do not parse"), "{}", out(&o));
}

// Requirement: RF-REC-1
#[test]
fn record_lines_of_the_first_version_without_a_kind_are_still_read() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let one = commit_text(d, "one", true);
    // The same record without `kind` is what 0.1.0 wrote.
    assert!(!record_lines(d).iter().any(|l| l.contains("\"kind\"")));
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 0, "{v}");
    assert_eq!(result_of(&v, &one), "pass");
}

// Requirement: RF-AUD-3
#[test]
fn an_unwritable_record_keeps_verdict_and_exit_code_and_adds_a_note() {
    let (t, base, good, bad) = passed_then_unpassed();
    let d = t.path();
    std::fs::set_permissions(record_path(d), std::fs::Permissions::from_mode(0o400)).unwrap();
    if std::fs::OpenOptions::new()
        .append(true)
        .open(record_path(d))
        .is_ok()
    {
        // Running as root: the mode does not stop a write.
        return;
    }
    let o = audit(d, &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains("vouch: note: audited lines not written"),
        "{text}"
    );
    assert!(text.contains(&bad[..7]), "{text}");
    // The note comes before the verdict.
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with("vouch status: fail"),
        "{text}"
    );
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1);
    assert_eq!(v["audited_written"], 0, "{v}");
    assert!(
        v["audit_note"]
            .as_str()
            .unwrap()
            .starts_with("audited lines not written"),
        "{v}"
    );
    assert_eq!(result_of(&v, &good), "pass");
    assert_eq!(result_of(&v, &bad), "missing");
    assert!(audited_lines(d).is_empty());
}

// Requirement: RF-AUD-3
#[test]
fn an_untrusted_record_is_exit_2() {
    let (t, base, _good, _bad) = passed_then_unpassed();
    let d = t.path();
    std::fs::set_permissions(record_path(d), std::fs::Permissions::from_mode(0o666)).unwrap();
    let o = audit(d, &base);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(
        err(&o).contains("the record cannot be trusted"),
        "{}",
        err(&o)
    );
}

// Requirement: RF-AUD-3
#[test]
fn two_audits_at_once_leave_whole_lines_and_one_audited_line_per_commit_at_most_twice() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let mut commits = Vec::new();
    for i in 0..4 {
        commits.push(commit_text(d, &format!("c{i}"), true));
    }
    let bin = assert_cmd::cargo::cargo_bin("vouch");
    let spawn = || {
        std::process::Command::new(&bin)
            .args(["status", "main", "--since", &base, "--json", "--dir"])
            .arg(d)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = spawn();
    let b = spawn();
    for o in [a.wait_with_output().unwrap(), b.wait_with_output().unwrap()] {
        assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    }
    for l in record_lines(d) {
        serde_json::from_str::<Value>(&l).unwrap_or_else(|e| panic!("torn line {l}: {e}"));
    }
    let lines = audited_lines(d);
    for c in &commits {
        let n = lines.iter().filter(|l| l["commit"] == c.as_str()).count();
        assert!((1..=2).contains(&n), "{c}: {n}");
    }
    let (_, v) = audit_json(d, &base);
    for c in &commits {
        assert_eq!(result_of(&v, c), "audited");
    }
    assert_eq!(v["audited_written"], 0);
}

// ---- prune.json ----

fn prune_scenario() -> tempfile::TempDir {
    let t = bare_start();
    let d = t.path();
    write(d, "vouch.toml", &format!("[run]\nkeep_days = 30\n{CONFIG}"));
    git(d, &["commit", "-q", "-am", "keep"]);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    t
}

fn read_prune(d: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(prune_path(d)).unwrap()).unwrap()
}

// Requirement: RF-AUD-4
#[test]
fn prune_keeps_audited_lines_and_writes_prune_json_with_mode_0600() {
    let t = prune_scenario();
    let d = t.path();
    let base = git(d, &["rev-parse", "HEAD"]);
    git(d, &["commit", "-q", "--allow-empty", "-m", "no pass"]);
    let c = git(d, &["rev-parse", "HEAD"]);
    let old_audited = audited_text(&c).replace("2026-01-01", "2000-01-01");
    append_raw(d, OLD_LINE);
    append_raw(d, &old_audited);
    let o = vouch(d, &["prune", "--json"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let lines = record_lines(d);
    assert!(lines.contains(&old_audited), "{lines:?}");
    assert!(!lines.iter().any(|l| l == OLD_LINE));
    assert!(prune_path(d).exists());
    let mode = std::fs::metadata(prune_path(d))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let p = read_prune(d);
    assert_eq!(p["v"], 1);
    assert_eq!(p["dropped"], 1);
    let cutoff = p["cutoff"].as_str().unwrap();
    assert!(cutoff > "2001" && cutoff < "2999", "{cutoff}");
    assert!(p["ts"].is_string());
    // No temp file stays behind.
    for e in std::fs::read_dir(d.join(".git/vouch")).unwrap() {
        let n = e.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!n.contains(".tmp-"), "{n}");
    }
    // The audit still honours the kept line.
    let (code_, v) = audit_json(d, &base);
    assert_eq!(code_, 0, "{v}");
    assert_eq!(result_of(&v, &c), "audited", "{v}");
}

// Requirement: RF-AUD-4
#[test]
fn the_cutoff_of_prune_json_is_the_later_of_the_old_and_the_new_one() {
    let t = prune_scenario();
    let d = t.path();
    // A later cutoff stays.
    write_prune(
        d,
        r#"{"v":1,"ts":"2001-01-01T00:00:00.000Z","cutoff":"2999-01-01T00:00:00.000Z","dropped":5}"#,
    );
    append_raw(d, OLD_LINE);
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let p = read_prune(d);
    assert_eq!(p["cutoff"], "2999-01-01T00:00:00.000Z", "{p}");
    assert_ne!(p["ts"], "2001-01-01T00:00:00.000Z");
    // An earlier cutoff is replaced.
    write_prune(
        d,
        r#"{"v":1,"ts":"2001-01-01T00:00:00.000Z","cutoff":"2001-01-01T00:00:00.000Z","dropped":5}"#,
    );
    append_raw(d, OLD_LINE);
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let p = read_prune(d);
    assert!(p["cutoff"].as_str().unwrap() > "2020", "{p}");
    assert_eq!(p["dropped"], 1);
}

// Requirement: RF-AUD-4
#[test]
fn a_prune_that_drops_nothing_leaves_prune_json_as_it_is() {
    let t = prune_scenario();
    let d = t.path();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(!prune_path(d).exists());
    let text = r#"{"v":1,"ts":"2001-01-01T00:00:00.000Z","cutoff":"2001-01-01T00:00:00.000Z","dropped":5}"#;
    write_prune(d, text);
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(std::fs::read_to_string(prune_path(d)).unwrap(), text);
}

// Requirement: RF-AUD-4
#[test]
fn an_unpassed_commit_after_a_prune_says_a_pass_may_have_been_pruned() {
    let (t, base, good, bad) = passed_then_unpassed();
    let d = t.path();
    write_prune(
        d,
        r#"{"v":1,"ts":"2026-02-03T04:05:06.000Z","cutoff":"2026-01-02T03:04:05.000Z","dropped":3}"#,
    );
    let o = audit(d, &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains(
            "vouch: a pass may have been pruned: vouch prune of 2026-02-03T04:05:06.000Z dropped lines older than 2026-01-02T03:04:05.000Z"
        ),
        "{text}"
    );
    let causes: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("vouch: a missing pass can have these causes"))
        .collect();
    assert_eq!(causes.len(), 1, "{text}");
    for word in [
        "landed without it",
        "changed or was removed in the same landing",
        "a tool upgrade",
        "a prune dropped it",
        "git worktree add --detach <dir> <commit>",
        "vouch run --against <commit>^",
        "vouch status <commit> --against <commit>^",
        "before the first audit",
    ] {
        assert!(causes[0].contains(word), "{word}: {}", causes[0]);
    }
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1);
    assert_eq!(entry_of(&v, &bad)["pass_may_be_pruned"], true, "{v}");
    assert_eq!(entry_of(&v, &good)["pass_may_be_pruned"], false, "{v}");
}

// Requirement: RF-AUD-4
#[test]
fn without_prune_json_the_message_says_nothing_of_a_prune_but_keeps_the_causes() {
    let (t, base, _good, bad) = passed_then_unpassed();
    let d = t.path();
    let o = audit(d, &base);
    let text = out(&o);
    assert!(!text.contains("may have been pruned"), "{text}");
    assert!(
        text.contains("a missing pass can have these causes"),
        "{text}"
    );
    let (_, v) = audit_json(d, &base);
    assert_eq!(entry_of(&v, &bad)["pass_may_be_pruned"], false, "{v}");
    // The causes come before the verdict.
    assert!(text
        .lines()
        .last()
        .unwrap()
        .starts_with("vouch status: fail"));
}

// Requirement: RF-AUD-4
#[test]
fn a_range_that_passed_prints_no_causes_and_no_pruned_line() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    commit_text(d, "one", true);
    write_prune(
        d,
        r#"{"v":1,"ts":"2026-02-03T04:05:06.000Z","cutoff":"2026-01-02T03:04:05.000Z","dropped":3}"#,
    );
    let o = audit(d, &base);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(!out(&o).contains("pruned"), "{}", out(&o));
    assert!(!out(&o).contains("causes"), "{}", out(&o));
}

// Requirement: RF-AUD-4
#[test]
fn a_corrupt_prune_json_counts_as_no_cutoff_known_and_the_next_prune_rewrites_it() {
    for corrupt in [
        "not json at all",
        r#"{"v":2,"ts":"2026-02-03T04:05:06.000Z","cutoff":"2026-01-02T03:04:05.000Z","dropped":3}"#,
        r#"{"v":1,"ts":"2026-02-03T04:05:06.000Z","dropped":3}"#,
        r#"{"v":1,"ts":"2026-02-03T04:05:06.000Z","cutoff":"yesterday","dropped":3}"#,
        "",
    ] {
        let (t, base, _good, bad) = passed_then_unpassed();
        let d = t.path();
        write_prune(d, corrupt);
        let o = audit(d, &base);
        assert_eq!(code(&o), 1, "{corrupt}: {}{}", out(&o), err(&o));
        let text = out(&o);
        assert!(
            text.contains("vouch: note: prune.json is corrupt"),
            "{text}"
        );
        assert!(
            text.contains("vouch: a pass may have been pruned: no cutoff is known"),
            "{text}"
        );
        let (_, v) = audit_json(d, &base);
        assert_eq!(entry_of(&v, &bad)["pass_may_be_pruned"], true, "{v}");
        let o = vouch(d, &["doctor"]);
        assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
        assert!(out(&o).contains("prune.json"), "{}", out(&o));
        // A prune that drops lines rewrites it.
        append_raw(d, OLD_LINE);
        let o = vouch(d, &["prune"]);
        assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
        assert_eq!(read_prune(d)["v"], 1);
        let o = audit(d, &base);
        assert!(!out(&o).contains("is corrupt"), "{}", out(&o));
        assert!(out(&o).contains("dropped lines older than"), "{}", out(&o));
    }
}

// Requirement: RF-AUD-4
#[test]
fn a_prune_json_that_is_a_directory_stops_a_dropping_prune_and_loses_no_line() {
    let (t, base, _good, _bad) = passed_then_unpassed();
    let d = t.path();
    std::fs::create_dir(prune_path(d)).unwrap();
    let o = audit(d, &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("prune.json is corrupt"), "{}", out(&o));
    append_raw(d, OLD_LINE);
    let before = std::fs::read_to_string(record_path(d)).unwrap();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert_eq!(std::fs::read_to_string(record_path(d)).unwrap(), before);
    // Removed by hand, the next prune writes it.
    std::fs::remove_dir(prune_path(d)).unwrap();
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(read_prune(d)["v"], 1);
}

// Requirement: RF-AUD-4
#[test]
fn a_prune_json_with_a_time_that_is_no_rfc_3339_one_prints_an_unknown_time() {
    let (t, base, _good, bad) = passed_then_unpassed();
    let d = t.path();
    write_prune(
        d,
        r#"{"v":1,"ts":"last tuesday","cutoff":"2026-01-02T03:04:05.000Z","dropped":3}"#,
    );
    let o = audit(d, &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("an unknown time"), "{}", out(&o));
    let (_, v) = audit_json(d, &base);
    assert_eq!(entry_of(&v, &bad)["pass_may_be_pruned"], true, "{v}");
}

// Requirement: RF-AUD-4
#[test]
fn a_corrupt_prune_json_is_noted_also_when_everything_passed() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    commit_text(d, "one", true);
    write_prune(d, "garbage");
    let o = audit(d, &base);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("prune.json is corrupt"), "{}", out(&o));
    assert!(!out(&o).contains("may have been pruned"), "{}", out(&o));
}

// Requirement: RF-AUD-4
#[test]
fn an_unreadable_prune_json_counts_as_corrupt_and_an_untrusted_one_is_exit_2() {
    let (t, base, _good, bad) = passed_then_unpassed();
    let d = t.path();
    write_prune(d, "{}");
    std::fs::set_permissions(prune_path(d), std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read(prune_path(d)).is_ok();
    if !readable {
        let (c, v) = audit_json(d, &base);
        assert_eq!(c, 1, "{v}");
        assert_eq!(entry_of(&v, &bad)["pass_may_be_pruned"], true, "{v}");
    }
    std::fs::set_permissions(prune_path(d), std::fs::Permissions::from_mode(0o666)).unwrap();
    let o = audit(d, &base);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(
        err(&o).contains("the record cannot be trusted"),
        "{}",
        err(&o)
    );
    // A symlink in its place is refused too.
    std::fs::remove_file(prune_path(d)).unwrap();
    std::os::unix::fs::symlink("/dev/null", prune_path(d)).unwrap();
    let o = audit(d, &base);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
}

// Requirement: RF-AUD-4
#[test]
fn prune_beside_an_audit_leaves_whole_files_and_never_hides_a_possible_prune() {
    let (t, base, good, bad) = passed_then_unpassed();
    let d = t.path();
    write(d, "vouch.toml", &format!("[run]\nkeep_days = 30\n{CONFIG}"));
    let bin = assert_cmd::cargo::cargo_bin("vouch");
    for _ in 0..5 {
        append_raw(d, OLD_LINE);
        let spawn = |args: &[&str]| {
            std::process::Command::new(&bin)
                .args(args)
                .arg("--dir")
                .arg(d)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        let a = spawn(&["status", "main", "--since", &base, "--json"]);
        let p = spawn(&["prune"]);
        let ao = a.wait_with_output().unwrap();
        let po = p.wait_with_output().unwrap();
        assert_eq!(code(&po), 0, "{}{}", out(&po), err(&po));
        assert_eq!(code(&ao), 1, "{}{}", out(&ao), err(&ao));
        let v: Value = serde_json::from_str(out(&ao).trim()).unwrap();
        assert_eq!(result_of(&v, &bad), "missing");
        assert!(matches!(
            result_of(&v, &good).as_str(),
            "pass" | "audited" | "missing"
        ));
        for l in record_lines(d) {
            serde_json::from_str::<Value>(&l).unwrap_or_else(|e| panic!("{l}: {e}"));
        }
        read_prune(d);
    }
    // The audited line survives every prune.
    assert_eq!(audited_lines(d).len(), 1);
}

// ---- the cannot-compare message ----

/// A directory for the PATH with a `git` that fails every `merge-base` with
/// `first` (a `printf` format) and a second line on stderr.
fn fake_git_path(dir: &Path, first: &str) -> String {
    let real = std::env::var("PATH")
        .unwrap()
        .split(':')
        .map(|p| Path::new(p).join("git"))
        .find(|p| p.is_file())
        .expect("git on the PATH");
    let script = dir.join("git");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n*merge-base*) printf '{first}\\nsecond line\\n' >&2; exit 128;;\nesac\nexec {} \"$@\"\n",
            real.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{}", dir.display(), std::env::var("PATH").unwrap())
}

/// What the audit prints when its `merge-base` fails with `first`.
fn audit_when_git_fails(first: &str) -> String {
    let (t, base, _good, _bad) = passed_then_unpassed();
    let bin = tempfile::tempdir().unwrap();
    let path = fake_git_path(bin.path(), first);
    let o = std::process::Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["status", "main", "--since", &base, "--dir"])
        .arg(t.path())
        .env("PATH", path)
        .output()
        .unwrap();
    format!("{}{}", out(&o), err(&o))
}

/// What the gate prints when its `merge-base` fails with `first`.
fn gate_when_git_fails(first: &str) -> String {
    let t = setup();
    let d = t.path();
    let old = main_at(d);
    let c = branch_commit(d, "feat", "two", true);
    let bin = tempfile::tempdir().unwrap();
    let path = fake_git_path(bin.path(), first);
    // Git puts its own directory in front of the PATH for a hook, so the
    // hook is started here by hand, as git starts it.
    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["hook", "reference-transaction", "prepared"])
        .current_dir(d)
        .env("PATH", path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{old} {c} refs/heads/main").unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(!o.status.success(), "{}", err(&o));
    err(&o)
}

// Requirement: RF-AUD-1
#[test]
fn the_audit_names_the_first_line_of_gits_error_when_it_cannot_compare() {
    let all = audit_when_git_fails("fatal: simulated trouble");
    assert!(all.contains("cannot compare"), "{all}");
    assert!(all.contains("fatal: simulated trouble"), "{all}");
    assert!(!all.contains("second line"), "{all}");
}

// Requirement: RF-GATE-1
#[test]
fn the_gate_names_the_first_line_of_gits_error_when_it_cannot_compare() {
    let e = gate_when_git_fails("fatal: simulated trouble");
    assert!(e.contains("cannot compare"), "{e}");
    assert!(e.contains("fatal: simulated trouble"), "{e}");
    assert!(!e.contains("second line"), "{e}");
}

/// A first line with a bell, an escape sequence and 400 more characters.
fn noisy_first_line() -> String {
    format!("fatal: bell\\a esc\\033[31m red {}", "x".repeat(400))
}

// Requirement: RF-OUT-1
#[test]
fn the_first_line_of_gits_error_is_cleaned_and_cut_in_the_audit_and_the_gate() {
    for text in [
        audit_when_git_fails(&noisy_first_line()),
        gate_when_git_fails(&noisy_first_line()),
    ] {
        assert!(text.contains("cannot compare"), "{text}");
        assert!(text.contains("fatal: bell"), "{text}");
        assert!(
            !text.chars().any(|c| c == '\u{7}' || c == '\u{1b}'),
            "{text:?}"
        );
        assert!(!text.contains("second line"), "{text}");
        let line = text.lines().find(|l| l.contains("cannot compare")).unwrap();
        assert!(
            line.chars().count() < 300,
            "{}: {line}",
            line.chars().count()
        );
    }
}

// ---- the recovery of a root commit ----

/// The command in backticks that follows `marker` in the causes sentence, with
/// `<commit>` replaced.
fn printed_command(text: &str, marker: &str, commit: &str) -> Vec<String> {
    let at = text
        .find(marker)
        .unwrap_or_else(|| panic!("no {marker:?} in {text}"));
    let cmd = text[at + marker.len()..]
        .split('`')
        .nth(1)
        .unwrap_or_else(|| panic!("no command after {marker:?} in {text}"));
    let words: Vec<String> = cmd
        .split_whitespace()
        .map(|w| w.replace("<commit>", commit))
        .collect();
    assert_eq!(words[0], "vouch", "{cmd}");
    words[1..].to_vec()
}

// Requirement: RF-AUD-4
#[test]
fn the_printed_recovery_of_a_root_commit_leads_to_a_green_audit() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    // An unrelated history is joined in; its root commit has no pass.
    git(d, &["checkout", "-q", "--orphan", "other"]);
    git(d, &["rm", "-rfq", "."]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/z.txt", "root");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "root"]);
    let root = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    git(
        d,
        &[
            "merge",
            "-q",
            "--allow-unrelated-histories",
            "--no-ff",
            "-m",
            "join",
            "other",
        ],
    );
    let (c, v) = audit_json(d, &old);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &root), "missing", "{v}");
    let o = audit(d, &old);
    let text = out(&o);
    // The commands as printed, `<dir>` being a detached worktree of the root.
    let run = printed_command(&text, "A root commit has no parent: in <dir> run ", &root);
    let lists = printed_command(&text, "For a root commit: ", &root);
    let parent = tempfile::tempdir().unwrap();
    let wt = parent.path().join("wt");
    git(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt.to_str().unwrap(),
            &root,
        ],
    );
    let args: Vec<&str> = lists.iter().map(String::as_str).collect();
    let o = vouch(&wt, &args);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("missing"), "{}", out(&o));
    let args: Vec<&str> = run.iter().map(String::as_str).collect();
    let o = vouch(&wt, &args);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let (_, v) = audit_json(d, &old);
    assert_eq!(result_of(&v, &root), "pass", "{v}");
}

// ---- parents that git reports and the commit object does not have ----

const WITH_C: &str = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"true\"\ninputs = [\"docs/**\", \"src/**\"]\n\
[check.c]\nrun = \"false\"\ninputs = [\"src/**\"]\n";

/// A history whose side commit `X` removes the check `c` that its parent has.
/// `X` passes by its own config (`t`) and is missing by its parent's. Returns
/// the repository, the base, `X` and the merge that brings `X` into `main`.
fn weakening_history() -> (tempfile::TempDir, String, String, String) {
    let t = bare_start();
    let d = t.path();
    // The first commit has no `c`: `X` is run against it, so `X` passes.
    git(d, &["branch", "lenient"]);
    write(d, "vouch.toml", WITH_C);
    git(d, &["commit", "-q", "-am", "with c"]);
    git(d, &["checkout", "-q", "-b", "side"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/side.txt", "side");
    let o = vouch(d, &["run", "--against", "lenient"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "side"]);
    let x = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let base = commit_text(d, "main", false);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    (t, base, x, merge)
}

fn forge_shallow(d: &Path, commit: &str) {
    std::fs::write(d.join(".git/shallow"), format!("{commit}\n")).unwrap();
}

// Requirement: RF-AUD-3
#[test]
fn a_forged_shallow_file_makes_no_audited_line_and_no_wrong_pass() {
    let (t, base, x, _merge) = weakening_history();
    let d = t.path();
    // Without the forgery the commit is judged by its parent's config.
    let (_, v) = audit_json(d, &base);
    assert_eq!(result_of(&v, &x), "missing", "{v}");
    forge_shallow(d, &x);
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &x), "error", "{v}");
    assert_eq!(v["audited_written"], 0, "{v}");
    let note = v["audit_note"].as_str().unwrap_or_default();
    assert!(note.contains("shallow"), "{v}");
    assert!(audited_lines(d).is_empty(), "{:?}", audited_lines(d));
    std::fs::remove_file(d.join(".git/shallow")).unwrap();
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &x), "missing", "{v}");
}

// Requirement: RF-AUD-3
#[test]
fn a_shallow_repository_writes_no_audited_line_for_any_commit() {
    let (t, base, _x, _merge) = weakening_history();
    let d = t.path();
    // A boundary no commit of the range is on: every commit is described
    // right, the repository is shallow all the same.
    let root = git(d, &["rev-list", "--max-parents=0", "main"]);
    forge_shallow(d, &root);
    let y = {
        git(d, &["checkout", "-q", "-b", "later", "main"]);
        let y = side_commit_named(d, "src/y.txt");
        git(d, &["checkout", "-q", "main"]);
        git(d, &["merge", "-q", "--ff-only", "later"]);
        y
    };
    let (c, v) = audit_json(d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &y), "pass", "{v}");
    assert_eq!(v["audited_written"], 0, "{v}");
    assert!(
        v["audit_note"]
            .as_str()
            .unwrap_or_default()
            .contains("shallow"),
        "{v}"
    );
    assert!(audited_lines(d).is_empty());
}

fn side_commit_named(d: &Path, file: &str) -> String {
    write(d, file, "y");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "y"]);
    git(d, &["rev-parse", "HEAD"])
}

// Requirement: RF-AUD-3
#[test]
fn a_depth_clone_with_a_merge_writes_no_audited_line_and_no_wrong_pass() {
    let (origin, base, x, merge) = weakening_history();
    let parent = tempfile::tempdir().unwrap();
    let url = format!("file://{}", origin.path().display());
    git(parent.path(), &["clone", "-q", "--depth", "2", &url, "c"]);
    let d = parent.path().join("c");
    git(&d, &["config", "maintenance.auto", "false"]);
    git(&d, &["config", "gc.auto", "0"]);
    // `X` passes by its own config in the clone, as it did in the origin.
    git(&d, &["checkout", "-q", "--detach", &x]);
    let o = vouch(&d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(&d, &["checkout", "-q", "main"]);
    let (c, v) = audit_json(&d, &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &merge), "merge", "{v}");
    assert_eq!(result_of(&v, &x), "error", "{v}");
    assert_eq!(v["audited_written"], 0, "{v}");
    assert!(audited_lines(&d).is_empty());
}
