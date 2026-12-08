use serde_json::Value;
use std::path::Path;

mod common;
use common::*;

fn repo(config: &str) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", config);
    write(d, "src/a.txt", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

fn events(d: &Path) -> Vec<Value> {
    std::fs::read_to_string(d.join(".git/vouch/events.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn kinds(ev: &[Value]) -> Vec<&str> {
    ev.iter().map(|e| e["kind"].as_str().unwrap()).collect()
}

const CFG: &str = "[check.t]\nrun = \"echo hi\"\ninputs = [\"src/**\"]\n";

#[test]
fn a_run_writes_its_events_with_the_documented_fields() {
    let t = repo(CFG);
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let ev = events(d);
    assert_eq!(
        kinds(&ev),
        ["run_start", "check_start", "check_end", "run_end"]
    );
    let run = ev[0]["run"].as_str().unwrap();
    for e in &ev {
        assert_eq!(e["v"], 1);
        assert!(e["ts"].is_string() && e["wt"].is_string());
        assert_eq!(e["run"], run);
    }
    assert_eq!(ev[0]["source"], "worktree");
    assert!(ev[0]["cmd"].as_str().unwrap().starts_with("vouch run"));
    assert_eq!(ev[0]["checks"], serde_json::json!(["t"]));
    assert_eq!(ev[1]["check"], "t");
    assert_eq!(ev[1]["attempt"], 1);
    let fp = ev[1]["fp"].as_str().unwrap();
    assert_eq!(fp.len(), 64);
    assert_eq!(ev[2]["fp"], fp);
    assert_eq!(ev[2]["outcome"], "pass");
    assert_eq!(ev[2]["attempts"], 1);
    assert!(ev[2]["secs"].is_number());
    assert!(std::path::Path::new(ev[2]["log"].as_str().unwrap()).is_file());
    assert_eq!(ev[3]["verdict"], "pass");
    assert_eq!(ev[3]["exit"], 0);
    assert!(ev[3]["secs"].is_number());
}

#[test]
fn a_failing_run_and_each_retry_attempt_are_events() {
    let t = repo("[check.t]\nrun = \"exit 3\"\nretries = 1\ninputs = [\"src/**\"]\n");
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let ev = events(d);
    assert_eq!(
        kinds(&ev),
        [
            "run_start",
            "check_start",
            "check_start",
            "check_end",
            "run_end"
        ]
    );
    assert_eq!(ev[2]["attempt"], 2);
    assert_eq!(ev[3]["outcome"], "fail");
    assert_eq!(ev[3]["attempts"], 2);
    assert_eq!(ev[4]["verdict"], "fail");
    assert_eq!(ev[4]["exit"], 1);
}

#[test]
fn a_cached_run_still_writes_start_end_and_a_logless_cached_result() {
    let t = repo(CFG);
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let ev = events(d);
    let second = &ev[4..];
    assert_eq!(kinds(second), ["run_start", "check_end", "run_end"]);
    assert_eq!(second[0]["checks"], serde_json::json!([]));
    assert_eq!(second[1]["outcome"], "cached");
    assert_eq!(second[1]["secs"].as_f64(), Some(0.0));
    assert!(second[1].get("log").is_none());
    assert_eq!(second[1]["attempts"], 0);
    assert_eq!(second[2]["verdict"], "pass");
    assert_eq!(second[2]["exit"], 0);
}

#[test]
fn vouch_events_shows_run_events_in_both_forms() {
    let t = repo(CFG);
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = vouch(d, &["events"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    for k in ["run_start", "check_start", "check_end", "run_end"] {
        assert!(text.contains(&format!(" {k} ")), "{text}");
    }
    let o = vouch(d, &["events", "--json"]);
    assert_eq!(out(&o).lines().count(), 4);
}

#[test]
fn an_unwritable_event_log_makes_the_run_exit_2_after_recording() {
    let t = repo(CFG);
    let d = t.path();
    std::fs::create_dir_all(d.join(".git/vouch/events.jsonl")).unwrap();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    let rec = std::fs::read_to_string(d.join(".git/vouch/record.jsonl")).unwrap();
    assert_eq!(rec.lines().count(), 1, "{rec}");
}

fn record_lines(d: &Path) -> Vec<Value> {
    std::fs::read_to_string(d.join(".git/vouch/record.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn check_end<'a>(ev: &'a [Value], name: &str) -> &'a Value {
    ev.iter()
        .find(|e| e["kind"] == "check_end" && e["check"] == name)
        .unwrap_or_else(|| panic!("no check_end for {name}"))
}

#[test]
fn a_record_write_failure_is_not_reported_as_a_passing_run() {
    use std::os::unix::fs::PermissionsExt;
    let t = repo(CFG);
    let d = t.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let rec = d.join(".git/vouch/record.jsonl");
    std::fs::set_permissions(&rec, std::fs::Permissions::from_mode(0o400)).unwrap();
    write(d, "src/a.txt", "two");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert_eq!(record_lines(d).len(), 1);
    let ev = events(d);
    let last = ev.last().unwrap();
    assert_eq!(last["kind"], "run_end");
    assert_eq!(last["verdict"], "fail");
    assert_eq!(last["exit"], 2);
}

#[test]
fn an_early_error_still_pairs_run_start_with_run_end() {
    let t = repo(CFG);
    let d = t.path();
    let vdir = d.join(".git/vouch");
    std::fs::create_dir_all(&vdir).unwrap();
    std::fs::write(vdir.join("logs"), "not a directory").unwrap();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    let ev = events(d);
    assert_eq!(kinds(&ev), ["run_start", "run_end"]);
    assert_eq!(ev[1]["verdict"], "fail");
    assert_eq!(ev[1]["exit"], 2);
}

#[test]
fn check_end_agrees_with_the_record_for_covered_not_run_and_timeout() {
    let cfg = "[check.big]\nrun = \"true\"\ncovers = [\"small\"]\ninputs = [\"src/**\"]\n\n\
               [check.small]\nrun = \"true\"\ninputs = [\"src/**\"]\n\n\
               [check.bad]\nrun = \"exit 1\"\ninputs = [\"src/**\"]\n\n\
               [check.after_bad]\nrun = \"true\"\nafter = [\"bad\"]\ninputs = [\"src/**\"]\n\n\
               [check.slow]\nrun = \"sleep 5\"\ntimeout = \"1s\"\ninputs = [\"src/**\"]\n";
    let t = repo(cfg);
    let d = t.path();
    let o = vouch(d, &["run", "--all"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let ev = events(d);
    let rec = record_lines(d);
    let outcome_of = |n: &str| {
        rec.iter()
            .find(|r| r["check"] == n)
            .map(|r| r["outcome"].clone())
    };
    let small = check_end(&ev, "small");
    assert_eq!(small["outcome"], "covered");
    assert_eq!(outcome_of("small"), Some(small["outcome"].clone()));
    assert!(small.get("log").is_none());
    let slow = check_end(&ev, "slow");
    assert_eq!(slow["outcome"], "timeout");
    assert_eq!(outcome_of("slow"), Some(slow["outcome"].clone()));
    assert!(slow["log"].is_string());
    let nr = check_end(&ev, "after_bad");
    assert_eq!(nr["outcome"], "not_run");
    assert!(nr.get("log").is_none());
    assert_eq!(nr["attempts"], 0);
    assert_eq!(outcome_of("after_bad"), None);
    assert_eq!(check_end(&ev, "bad")["outcome"], "fail");
}
