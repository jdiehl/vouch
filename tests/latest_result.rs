//! The latest recorded result decides: a `fail` or `timeout` ends a pass, a
//! newer pass restores it, and `prune` never turns a missing entry into a pass.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

mod common;
use common::*;

const TS: &str = "2026-12-08T10:15:00.000Z";

/// A repository on `main` holding `vouch.toml` and `src/a.txt`, with the hooks
/// installed after the first commit.
fn gated(config: &str) -> TempDir {
    gated_in(tempfile::tempdir().unwrap(), config)
}

fn gated_in(t: TempDir, config: &str) -> TempDir {
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", config);
    write(d, "src/a.txt", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    t
}

fn json(o: &std::process::Output) -> serde_json::Value {
    serde_json::from_str(out(o).trim()).unwrap_or_else(|e| panic!("{e}: {}", out(o)))
}

/// The fingerprint of every check, from `plan --json`.
fn fps(d: &Path) -> HashMap<String, String> {
    let o = vouch(d, &["plan", "--json"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    json(&o)["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["check"].as_str().unwrap().to_string(),
                c["fp"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn record_file(d: &Path) -> PathBuf {
    d.join(".git/vouch/record.jsonl")
}

/// One record line; `by` makes it a `covered` line.
fn line(check: &str, fp: &str, outcome: &str, ts: &str, by: Option<&str>) -> String {
    let by = by.map_or(String::new(), |b| format!(",\"by\":\"{b}\""));
    format!(
        "{{\"v\":1,\"ts\":\"{ts}\",\"check\":\"{check}\",\"fp\":\"{fp}\",\"outcome\":\"{outcome}\",\"attempts\":1,\"secs\":0.1,\"run\":\"r\",\"wt\":\"w\"{by}}}"
    )
}

/// Replace the record by `lines`, in this order.
fn set_record(d: &Path, lines: &[String]) {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(record_file(d))
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn append(d: &Path, lines: &[String]) {
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(record_file(d))
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

const ONE: &str = "[check.t]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

/// The `status --json` entry of check `name`, `None` when it is not missing.
fn missing(d: &Path, name: &str) -> Option<serde_json::Value> {
    let v = json(&vouch(d, &["status", "--json"]));
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .cloned()
}

fn plan_row(d: &Path, name: &str) -> serde_json::Value {
    json(&vouch(d, &["plan", "--json"]))["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .cloned()
        .unwrap()
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_pass_then_a_fail_is_reported_planned_rerun_and_refused_until_it_passes_again() {
    let aux = tempfile::tempdir().unwrap();
    let counter = aux.path().join("runs");
    let cfg = format!(
        "[check.t]\nrun = \"echo ran >> {}\"\ninputs = [\"src/**\"]\n",
        counter.display()
    );
    let t = gated(&cfg);
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "src/a.txt", "two");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "two"]);
    let fp = fps(d)["t"].clone();
    assert_eq!(code(&vouch(d, &["status"])), 0);
    let o = vouch(d, &["plan"]);
    assert!(out(&o).contains("cached   t"), "{}", out(&o));

    // The same inputs fail afterwards.
    append(d, &[line("t", &fp, "fail", TS, None)]);

    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    let text = out(&o);
    assert_eq!(
        text.lines().next().unwrap(),
        "missing   t commit config: failed after its last pass"
    );
    let v = json(&vouch(d, &["status", "--json"]));
    assert_eq!(v["checks"][0]["reason"], "failed after its last pass");

    let o = vouch(d, &["plan"]);
    assert!(
        out(&o).contains("run      t failed after its last pass"),
        "{}",
        out(&o)
    );
    let row = plan_row(d, "t");
    assert_eq!(row["action"], "run");
    assert_eq!(row["reason"]["kind"], "failed");

    // The gate refuses the merge and the ref update, naming the reason.
    git(d, &["checkout", "-q", "main"]);
    let before = main_at(d);
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(!o.status.success(), "{}", err(&o));
    assert!(
        err(&o).contains("failed after its last pass"),
        "{}",
        err(&o)
    );
    assert_eq!(main_at(d), before);
    let feat = git(d, &["rev-parse", "feat"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &feat]);
    assert!(!o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), before);

    // `run` runs the check again; the new pass restores it.
    git(d, &["checkout", "-q", "feat"]);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2
    );
    assert_eq!(code(&vouch(d, &["status"])), 0);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), feat);
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_pass_fail_pass_passes_again_whatever_the_timestamps() {
    let t = gated(ONE);
    let d = t.path();
    let fp = fps(d)["t"].clone();
    // Timestamps run backwards: the file order decides.
    set_record(
        d,
        &[
            line("t", &fp, "pass", "2026-12-10T00:00:00.000Z", None),
            line("t", &fp, "fail", "2026-12-01T00:00:00.000Z", None),
        ],
    );
    let m = missing(d, "t").expect("failed");
    assert_eq!(m["reason"], "failed after its last pass");
    set_record(
        d,
        &[
            line("t", &fp, "fail", "2026-12-10T00:00:00.000Z", None),
            line("t", &fp, "pass", "2026-12-01T00:00:00.000Z", None),
        ],
    );
    assert!(missing(d, "t").is_none());
    assert_eq!(code(&vouch(d, &["status"])), 0);
    // Pass, fail, pass.
    set_record(
        d,
        &[
            line("t", &fp, "pass", "2026-12-01T00:00:00.000Z", None),
            line("t", &fp, "fail", "2026-12-02T00:00:00.000Z", None),
            line("t", &fp, "pass", "2026-12-03T00:00:00.000Z", None),
        ],
    );
    assert!(missing(d, "t").is_none());
    // Fail, pass, timeout.
    set_record(
        d,
        &[
            line("t", &fp, "fail", "2026-12-01T00:00:00.000Z", None),
            line("t", &fp, "pass", "2026-12-02T00:00:00.000Z", None),
            line("t", &fp, "timeout", "2026-12-03T00:00:00.000Z", None),
        ],
    );
    let m = missing(d, "t").expect("timed out");
    assert_eq!(m["reason"], "failed after its last pass");
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_check_that_only_failed_has_no_reason() {
    let t = gated(ONE);
    let d = t.path();
    let fp = fps(d)["t"].clone();
    for outcome in ["fail", "timeout"] {
        set_record(d, &[line("t", &fp, outcome, TS, None)]);
        let o = vouch(d, &["status"]);
        assert_eq!(code(&o), 1);
        assert_eq!(out(&o).lines().next().unwrap(), "missing   t commit config");
        assert!(missing(d, "t").unwrap()["reason"].is_null());
        let row = plan_row(d, "t");
        assert_eq!(row["action"], "run");
        assert_eq!(row["reason"]["kind"], "none");
        let o = vouch(d, &["plan"]);
        assert!(
            out(&o).contains("run      t no pass recorded"),
            "{}",
            out(&o)
        );
    }
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_flaky_and_findings_stay_a_pass_and_a_later_failure_ends_each() {
    let t = gated(ONE);
    let d = t.path();
    let fp = fps(d)["t"].clone();
    for outcome in ["flaky", "findings", "pass"] {
        set_record(d, &[line("t", &fp, outcome, TS, None)]);
        assert_eq!(code(&vouch(d, &["status"])), 0, "{outcome}");
        let o = vouch(d, &["plan"]);
        assert!(out(&o).contains("cached   t"), "{outcome}: {}", out(&o));
        for end in ["fail", "timeout"] {
            set_record(
                d,
                &[
                    line("t", &fp, outcome, TS, None),
                    line("t", &fp, end, TS, None),
                ],
            );
            let m = missing(d, "t").unwrap_or_else(|| panic!("{outcome} then {end}"));
            assert_eq!(m["reason"], "failed after its last pass");
        }
    }
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_the_fingerprint_matters_a_failure_of_other_inputs_does_not_end_a_pass() {
    let t = gated(ONE);
    let d = t.path();
    let fp = fps(d)["t"].clone();
    let other = "0".repeat(64);
    set_record(
        d,
        &[
            line("t", &fp, "pass", TS, None),
            line("t", &other, "fail", TS, None),
        ],
    );
    assert_eq!(code(&vouch(d, &["status"])), 0);
}

/// `big` is manual and covers `small`.
const MANUAL_COVER: &str =
    "[check.big]\nrun = \"true\"\ninputs = [\"src/**\"]\nmanual = true\ncovers = [\"small\"]\n\
[check.small]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_covered_line_that_does_not_hold_is_skipped_and_the_last_effective_line_decides() {
    let t = gated(MANUAL_COVER);
    let d = t.path();
    let f = fps(d);
    let (big, small) = (&f["big"], &f["small"]);
    let wrong = "1".repeat(64);

    // `big` has no pass: nothing is left after skipping.
    set_record(d, &[line("small", small, "covered", TS, Some(big))]);
    assert!(missing(d, "small").unwrap()["reason"].is_null());
    let row = plan_row(d, "small");
    assert_eq!(row["action"], "run");
    assert_eq!(row["reason"]["kind"], "none");

    // `by` names a fingerprint that is not the covering entry's.
    set_record(
        d,
        &[
            line("big", big, "pass", TS, None),
            line("small", small, "covered", TS, Some(&wrong)),
        ],
    );
    assert!(missing(d, "small").unwrap()["reason"].is_null());

    // A pass, then a covered line that does not hold: the pass decides.
    set_record(
        d,
        &[
            line("small", small, "pass", TS, None),
            line("small", small, "covered", TS, Some(&wrong)),
        ],
    );
    assert!(missing(d, "small").is_none());

    // A fail, then a covered line that does not hold: the fail decides.
    set_record(
        d,
        &[
            line("small", small, "pass", TS, None),
            line("small", small, "fail", TS, None),
            line("small", small, "covered", TS, Some(&wrong)),
        ],
    );
    assert_eq!(
        missing(d, "small").unwrap()["reason"],
        "failed after its last pass"
    );

    // A covered line that holds is a pass and restores one that failed.
    set_record(
        d,
        &[
            line("small", small, "pass", TS, None),
            line("small", small, "fail", TS, None),
            line("big", big, "pass", TS, None),
            line("small", small, "covered", TS, Some(big)),
        ],
    );
    assert!(missing(d, "small").is_none());
    let o = vouch(d, &["plan"]);
    assert!(out(&o).contains("cached   small"), "{}", out(&o));
}

const COVER: &str = "[check.big]\nrun = \"true\"\ninputs = [\"src/**\"]\ncovers = [\"small\"]\n\
[check.small]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_covering_check_that_fails_after_its_pass_stops_covering_until_it_passes_again() {
    let t = gated(COVER);
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(std::fs::read_to_string(record_file(d))
        .unwrap()
        .contains("\"outcome\":\"covered\""));
    assert_eq!(code(&vouch(d, &["status"])), 0);

    let big = fps(d)["big"].clone();
    append(d, &[line("big", &big, "fail", TS, None)]);
    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert_eq!(
        missing(d, "big").unwrap()["reason"],
        "failed after its last pass"
    );
    // `small` lost the pass it had through `big`; it has no pass line left.
    assert!(missing(d, "small").unwrap()["reason"].is_null());
    let o = vouch(d, &["plan"]);
    assert!(
        out(&o).contains("run      big   failed after its last pass"),
        "{}",
        out(&o)
    );
    assert!(out(&o).contains("covered  small by big"), "{}", out(&o));

    // `big` passes again: both pass.
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_eq!(code(&vouch(d, &["status"])), 0);
    assert!(missing(d, "small").is_none());
}

const CHAIN: &str = "[check.a]\nrun = \"true\"\ninputs = [\"src/**\"]\ncovers = [\"b\"]\n\
[check.b]\nrun = \"true\"\ninputs = [\"src/**\"]\ncovers = [\"c\"]\n\
[check.c]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_coverage_does_not_chain() {
    let t = gated(CHAIN);
    let d = t.path();
    let f = fps(d);
    // `a` passes and covers `b`; `b` is only covered, so it does not cover `c`.
    set_record(
        d,
        &[
            line("a", &f["a"], "pass", TS, None),
            line("b", &f["b"], "covered", TS, Some(&f["a"])),
            line("c", &f["c"], "covered", TS, Some(&f["b"])),
        ],
    );
    assert!(missing(d, "a").is_none());
    assert!(missing(d, "b").is_none());
    let c = missing(d, "c").expect("c is not covered through b");
    assert!(c["reason"].is_null());

    // No pass of its own at the top: nothing holds.
    set_record(
        d,
        &[
            line("b", &f["b"], "covered", TS, Some(&f["a"])),
            line("c", &f["c"], "covered", TS, Some(&f["b"])),
        ],
    );
    for n in ["a", "b", "c"] {
        assert!(missing(d, n).is_some(), "{n}");
    }
}

/// The protected branch has `big` cover `small`; the branch only makes `big`
/// manual. `small` runs on the branch side, `big@main` covers `small@main`,
/// and both are the same name and fingerprint.
fn failing_and_covered(big: &str, small: &str) -> (TempDir, String) {
    // The checks wait for a line of the record, and give up after 20 seconds
    // by leaving a mark that the test looks for.
    let t = tempfile::tempdir().unwrap();
    let record = t.path().join(".git/vouch/record.jsonl");
    let mark = t.path().join(".git/gave-up");
    let (big, small) = (
        big.replace("RECORD", record.to_str().unwrap())
            .replace("MARK", mark.to_str().unwrap()),
        small
            .replace("RECORD", record.to_str().unwrap())
            .replace("MARK", mark.to_str().unwrap()),
    );
    let cfg = |manual: &str| {
        format!(
            "[check.big]\nrun = \"{big}\"\ninputs = [\"src/**\"]\n{manual}covers = [\"small\"]\n\
             [check.small]\nrun = \"{small}\"\ninputs = [\"src/**\"]\n"
        )
    };
    let t = gated_in(t, &cfg(""));
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "vouch.toml", &cfg("manual = true\n"));
    git(d, &["commit", "-q", "-am", "big is manual here"]);
    let feat = git(d, &["rev-parse", "feat"]);
    (t, feat)
}

/// Whether the record has a `covered` line for `small` and where it stands
/// against the `fail` line of `small`.
fn covered_and_fail_positions(d: &Path) -> (Option<usize>, Option<usize>) {
    let lines = record_lines(d);
    let at = |o: &str| {
        lines
            .iter()
            .position(|l| l.contains("\"check\":\"small\"") && l.contains(o))
    };
    (at("\"outcome\":\"covered\""), at("\"outcome\":\"fail\""))
}

fn a_failure_is_not_undone_and_a_later_run_restores_it(
    big: &str,
    small: &str,
    covered_first: bool,
) {
    let (t, feat) = failing_and_covered(big, small);
    let d = t.path();
    let o = vouch(d, &["run", "--jobs", "4"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(!d.join(".git/gave-up").exists(), "a wait ran out");
    assert!(out(&o).contains("fail      small"), "{}", out(&o));
    let (covered, fail) = covered_and_fail_positions(d);
    let fail = fail.expect("small failed");
    if covered_first {
        assert!(covered.is_some_and(|c| c < fail), "{:?}", record_lines(d));
    } else {
        assert_eq!(covered, None, "{:?}", record_lines(d));
        assert!(
            out(&o).contains("small failed on the same inputs"),
            "{}",
            out(&o)
        );
        assert!(out(&o).contains("not_run   small@main"), "{}", out(&o));
    }

    // Whatever order they finished in, the failure decides.
    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 1, "{}", out(&o));
    assert!(out(&o).contains("missing   small"), "{}", out(&o));
    git(d, &["checkout", "-q", "main"]);
    let before = main_at(d);
    let o = git_try(d, &["update-ref", "refs/heads/main", &feat]);
    assert!(!o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), before);
    git(d, &["checkout", "-q", "feat"]);

    // A later run in which `small` does not fail: `big@main` covers it again
    // and that line restores the pass.
    let o = vouch(d, &["run", "--only", "big@main,small@main"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("covered   small@main"), "{}", out(&o));
    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &feat]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), feat);
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_failure_of_the_run_is_not_undone_by_a_covered_line_that_finishes_after_it() {
    a_failure_is_not_undone_and_a_later_run_restores_it(&wait_for("fail", "true"), "exit 1", false);
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_a_failure_of_the_run_is_not_undone_by_a_covered_line_that_finishes_before_it() {
    a_failure_is_not_undone_and_a_later_run_restores_it(
        "true",
        &wait_for("covered", "exit 1"),
        true,
    );
}

/// A command that waits until the record has a line with the outcome, then
/// runs `then`. After 20 seconds it leaves a mark and fails.
fn wait_for(outcome: &str, then: &str) -> String {
    format!(
        "n=0; until grep -q :.{outcome} RECORD; do n=$((n+1)); \
         if test $n -gt 400; then touch MARK; exit 3; fi; sleep 0.05; done; {then}"
    )
}

const OLD: &str = "2000-01-01T00:00:00.000Z";
const NEW: &str = "2999-01-01T00:00:00.000Z";

fn record_lines(d: &Path) -> Vec<String> {
    std::fs::read_to_string(record_file(d))
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
// Requirement: AC-11
// Requirement: RF-REC-3
fn ac11_prune_with_timestamps_out_of_order_never_leaves_a_pass_without_its_later_fail() {
    let t = gated(ONE);
    let d = t.path();
    let fp = fps(d)["t"].clone();
    // The pass is recent by `ts`, the fail written after it is old by `ts`.
    // Dropping the old fail would restore the pass.
    let lines = [
        line("t", &fp, "pass", NEW, None),
        line("t", &fp, "fail", OLD, None),
    ];
    set_record(d, &lines);
    assert!(missing(d, "t").is_some());
    let o = vouch(d, &["prune"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(out(&o).contains("pruned 0 record line(s)"), "{}", out(&o));
    assert_eq!(record_lines(d), lines);
    assert_eq!(
        missing(d, "t").unwrap()["reason"],
        "failed after its last pass"
    );

    // The other way: an old pass stays while a newer line of its group stays.
    let lines = [
        line("t", &fp, "fail", NEW, None),
        line("t", &fp, "pass", OLD, None),
        line("t", &fp, "fail", OLD, None),
    ];
    set_record(d, &lines);
    let o = vouch(d, &["prune"]);
    assert!(out(&o).contains("pruned 0 record line(s)"), "{}", out(&o));
    assert_eq!(record_lines(d), lines);

    // A group that is old throughout goes whole; another fingerprint and
    // another check are judged apart.
    let other = "2".repeat(64);
    let lines = [
        line("t", &other, "pass", OLD, None),
        line("t", &fp, "pass", NEW, None),
        line("t", &other, "fail", OLD, None),
        line("x", &fp, "pass", OLD, None),
    ];
    set_record(d, &lines);
    let o = vouch(d, &["prune"]);
    assert!(out(&o).contains("pruned 3 record line(s)"), "{}", out(&o));
    assert_eq!(record_lines(d), [lines[1].clone()]);
}
