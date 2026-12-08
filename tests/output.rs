use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};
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

fn repo(config: &str, files: &[(&str, &str)]) -> TempDir {
    let t = tempfile::tempdir().unwrap();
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

fn vouch_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(assert_cmd::cargo::cargo_bin("vouch"));
    c.args(args).arg("--dir").arg(dir);
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    vouch_env(dir, args, &[])
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

fn json(o: &Output) -> Value {
    let text = out(o);
    assert_eq!(text.lines().count(), 1, "one line expected: {text}");
    serde_json::from_str(&text).unwrap()
}

fn record_lines(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join(".git/vouch/record.jsonl"))
        .unwrap_or_default()
        .lines()
        .count()
}

/// Every file below the vouch directory with its content and mtime.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    fn walk(p: &Path, out: &mut Vec<(String, Vec<u8>, std::time::SystemTime)>) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                let md = std::fs::metadata(&path).unwrap();
                out.push((
                    path.display().to_string(),
                    std::fs::read(&path).unwrap(),
                    md.modified().unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(&dir.join(".git/vouch"), &mut out);
    out.sort();
    out
}

/// The excerpt lines of the text output (`    | ...`).
fn excerpt_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|l| l.strip_prefix("    | "))
        .collect()
}

const NOISY: &str = r#"[check.noisy]
run = '''awk 'BEGIN { for (i = 0; i < 10000; i++) { if (i == 1) print "error " sprintf("%300s", "x"); else if (i % 100 == 0) print "error at " i; else print "line " i } }'; exit 1'''
inputs = ["a.txt"]
"#;

#[test]
// Requirement: RF-OUT-1
fn a_failing_check_with_10k_lines_prints_a_bounded_excerpt() {
    let r = repo(NOISY, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert!(text.len() < 12 * 1024, "{} bytes", text.len());
    let ex = excerpt_lines(&text);
    assert!(ex.len() <= 60, "{} lines", ex.len());
    assert!(ex.iter().all(|l| l.chars().count() <= 200), "{text}");
    // The first pattern lines, the cut line, the marker and the tail stay.
    assert!(ex.contains(&"error at 0"), "{text}");
    assert!(ex
        .iter()
        .any(|l| l.starts_with("error ") && l.ends_with('…')));
    assert!(ex
        .iter()
        .any(|l| l.contains("more lines that name a failure")));
    assert!(ex
        .iter()
        .any(|l| l.starts_with("... the last ") && l.contains(" of 10000 lines:")));
    assert_eq!(*ex.last().unwrap(), "line 9999");
    // Pattern lines are capped at 30: the 31st is not shown.
    assert!(!text.contains("error at 3100\n"), "{text}");
    // The log line follows the excerpt, and the log exists.
    let log = text
        .lines()
        .find_map(|l| l.strip_prefix("    log: "))
        .expect("log line");
    assert!(Path::new(log).is_absolute());
    assert!(std::fs::read_to_string(log)
        .unwrap()
        .starts_with("# vouch: "));
    assert!(text
        .lines()
        .last()
        .unwrap()
        .starts_with("vouch: fail: 1 fail (noisy)"));
}

#[test]
fn findings_show_their_lines_and_a_passing_check_shows_its_warnings() {
    let cfg = "[check.lint]\nrun = \"echo 'src/a.go:3: unused x'; echo 'error: lint found 1'; exit 3\"\ninputs = [\"a.txt\"]\nfindings_exit = 3\n\n[check.build]\nrun = \"echo ok; echo 'warning: deprecated api'; echo done\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    // Findings and no failure: verdict pass, exit 1.
    assert_eq!(code(&o), 1);
    let text = out(&o);
    assert!(text.contains("findings  lint"), "{text}");
    assert!(text.contains("    | error: lint found 1\n"), "{text}");
    assert!(text.contains("    | warning: deprecated api\n"), "{text}");
    assert!(!text.contains("    | ok\n"), "{text}");
    // A passing check has no log line; a findings check has.
    assert_eq!(text.matches("    log: ").count(), 1, "{text}");
    assert!(
        text.contains("vouch: pass: 1 findings (lint), 1 pass ("),
        "{text}"
    );
    // The warning follows its own check's line.
    let at = |s: &str| text.find(s).unwrap();
    assert!(at("pass      build") < at("    | warning: deprecated api"));
}

#[test]
fn many_warnings_are_capped_at_twenty() {
    let cfg = "[check.w]\nrun = \"i=0; while [ $i -lt 50 ]; do echo \\\"warning $i\\\"; i=$((i+1)); done\"\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let text = out(&vouch(r.path(), &["run"]));
    let ex = excerpt_lines(&text);
    assert_eq!(ex.len(), 21, "{text}");
    assert_eq!(ex[20], "... 30 more lines that name a warning");
}

#[test]
fn the_whole_output_stays_under_12_kb_and_later_checks_name_the_log() {
    let mut cfg = String::new();
    for i in 0..8 {
        cfg.push_str(&format!(
            "[check.n{i}]\nrun = '''awk 'BEGIN {{ for (i = 0; i < 400; i++) print \"error \" i \" \" sprintf(\"%150s\", \"y\") }}'; exit 1'''\ninputs = [\"a.txt\"]\n\n"
        ));
    }
    let r = repo(&cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert!(text.len() < 12 * 1024, "{} bytes", text.len());
    assert!(text.contains("    | ... more: vouch log n7"), "{text}");
    assert_eq!(text.matches("    log: ").count(), 8, "{text}");
}

#[test]
fn quiet_prints_only_the_verdict_line() {
    let r = repo(NOISY, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run", "--quiet"]);
    assert_eq!(code(&o), 1);
    assert_eq!(out(&o).lines().count(), 1, "{}", out(&o));
}

#[test]
fn run_json_has_the_shape_for_fail_pass_and_cached() {
    let cfg = "[check.ok]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n[check.bad]\nrun = \"echo 'error: boom'; exit 1\"\ninputs = [\"a.txt\"]\n\n[check.later]\nrun = \"true\"\ninputs = [\"a.txt\"]\nafter = [\"bad\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run", "--json"]);
    assert_eq!(code(&o), 1);
    let v = json(&o);
    assert_eq!(v["version"], 1);
    assert_eq!(v["command"], "run");
    assert!(v["run"].as_str().unwrap().starts_with("r-"));
    assert_eq!(v["verdict"], "fail");
    assert_eq!(v["exit"], 1);
    assert!(v["secs"].is_f64());
    let checks = v["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 3);
    for c in checks {
        for key in [
            "check", "config", "outcome", "secs", "fp", "attempts", "note", "log", "excerpt",
        ] {
            assert!(c.get(key).is_some(), "missing {key} in {c}");
        }
        assert_eq!(c["config"], "local");
    }
    let by = |name: &str| checks.iter().find(|c| c["check"] == name).unwrap();
    let bad = by("bad");
    assert_eq!(bad["outcome"], "fail");
    assert_eq!(bad["fp"].as_str().unwrap().len(), 64);
    assert_eq!(bad["attempts"], 1);
    assert_eq!(bad["note"], "exit 1");
    assert!(Path::new(bad["log"].as_str().unwrap()).is_absolute());
    assert_eq!(bad["excerpt"][0], "error: boom");
    let ok = by("ok");
    assert_eq!(ok["outcome"], "pass");
    assert!(ok["note"].is_null());
    assert_eq!(ok["excerpt"].as_array().unwrap().len(), 0);
    let later = by("later");
    assert_eq!(later["outcome"], "not_run");
    assert!(later["secs"].is_null());
    assert!(later["log"].is_null());
    assert!(later["attempts"].is_null());
    assert_eq!(later["note"], "after bad failed");

    // Fix nothing: a second run has `ok` cached and `bad` failing again.
    let v = json(&vouch(r.path(), &["run", "--json"]));
    let checks = v["checks"].as_array().unwrap();
    let ok = checks.iter().find(|c| c["check"] == "ok").unwrap();
    assert_eq!(ok["outcome"], "cached");
    assert!(ok["secs"].is_null());
    assert!(ok["log"].is_null());
    assert!(ok["attempts"].is_null());
    assert_eq!(ok["fp"].as_str().unwrap().len(), 64);

    // Nothing to run: a pass with no run id.
    let r2 = repo(
        "[check.ok]\nrun = \"true\"\ninputs = [\"a.txt\"]\n",
        &[("a.txt", "a\n")],
    );
    vouch(r2.path(), &["run"]);
    let o = vouch(r2.path(), &["run", "--json"]);
    assert_eq!(code(&o), 0);
    let v = json(&o);
    assert_eq!(v["verdict"], "pass");
    assert!(v["run"].is_null());
    assert_eq!(v["checks"][0]["outcome"], "cached");
}

#[test]
fn json_errors_are_the_generic_error_object() {
    let r = repo(
        "[check.ok]\nrun = \"true\"\ninputs = [\"a.txt\"]\n",
        &[("a.txt", "a\n")],
    );
    let o = vouch(r.path(), &["run", "--only", "nope", "--json"]);
    assert_eq!(code(&o), 2);
    let v = json(&o);
    assert_eq!(v["command"], "run");
    assert_eq!(v["error"]["exit"], 2);
    assert!(v["error"]["message"].as_str().unwrap().contains("nope"));
}

#[test]
fn json_excerpts_follow_the_same_limits() {
    let r = repo(NOISY, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run", "--json"]);
    assert!(out(&o).len() < 12 * 1024, "{} bytes", out(&o).len());
    let v = json(&o);
    let ex = v["checks"][0]["excerpt"].as_array().unwrap();
    assert!(ex.len() <= 60 && ex.len() > 30);
    assert!(ex
        .iter()
        .all(|l| l.as_str().unwrap().chars().count() <= 200));
}

const PLAN_CFG: &str = "[global]\ninputs = [\"g.txt\"]\n\n[env]\nVOUCH_T_VAR = true\n\n[versions]\ntool = \"cat v.txt\"\n\n[check.c]\nrun = \"true\"\ninputs = [\"src/*.txt\"]\n";

fn plan_line(dir: &Path, env: &[(&str, &str)]) -> String {
    let text = out(&vouch_env(dir, &["plan"], env));
    text.lines()
        .find(|l| l.starts_with("run "))
        .unwrap_or_else(|| panic!("no run line: {text}"))
        .to_string()
}

fn plan_repo() -> TempDir {
    let r = repo(PLAN_CFG, &[("g.txt", "g\n"), ("v.txt", "1\n")]);
    std::fs::create_dir(r.path().join("src")).unwrap();
    std::fs::write(r.path().join("src/a.txt"), "a\n").unwrap();
    std::fs::write(r.path().join("src/b.txt"), "b\n").unwrap();
    r
}

#[test]
fn plan_gives_a_reason_for_each_kind() {
    let r = plan_repo();
    let d = r.path();
    // No hint yet.
    assert!(plan_line(d, &[]).ends_with("no pass recorded"));
    assert_eq!(code(&vouch(d, &["run"])), 0);
    // A pass: cached, with its time.
    let text = out(&vouch(d, &["plan"]));
    assert!(text.starts_with("vouch plan: 1 cached\n"), "{text}");
    assert!(text.contains("cached   c passed 20"), "{text}");

    // changed, added, removed.
    std::fs::write(d.join("src/a.txt"), "changed\n").unwrap();
    assert!(plan_line(d, &[]).ends_with("src/a.txt changed"));
    std::fs::write(d.join("src/c.txt"), "new\n").unwrap();
    std::fs::remove_file(d.join("src/b.txt")).unwrap();
    assert!(
        plan_line(d, &[]).ends_with("src/a.txt changed, src/b.txt removed, src/c.txt added"),
        "{}",
        plan_line(d, &[])
    );
    for i in 0..3 {
        std::fs::write(d.join(format!("src/x{i}.txt")), "x\n").unwrap();
    }
    assert!(
        plan_line(d, &[])
            .ends_with("src/a.txt changed, src/b.txt removed, src/c.txt added and 3 more"),
        "{}",
        plan_line(d, &[])
    );
    assert_eq!(code(&vouch(d, &["run"])), 0);

    // global input.
    std::fs::write(d.join("g.txt"), "g2\n").unwrap();
    assert!(plan_line(d, &[]).ends_with("global input g.txt changed"));
    assert_eq!(code(&vouch(d, &["run"])), 0);

    // env.
    assert!(vouch_env(d, &["plan"], &[("VOUCH_T_VAR", "1")])
        .stdout
        .starts_with(b"vouch plan: 1 to run"));
    assert!(plan_line(d, &[("VOUCH_T_VAR", "1")]).ends_with("env VOUCH_T_VAR changed"));
    assert_eq!(code(&vouch_env(d, &["run"], &[("VOUCH_T_VAR", "1")])), 0);

    // version command output.
    std::fs::write(d.join("v.txt"), "2\n").unwrap();
    assert!(plan_line(d, &[("VOUCH_T_VAR", "1")]).ends_with("version tool changed"));
    assert_eq!(code(&vouch_env(d, &["run"], &[("VOUCH_T_VAR", "1")])), 0);

    // definition.
    let cfg = PLAN_CFG.replace("run = \"true\"", "run = \"true # v2\"");
    std::fs::write(d.join("vouch.toml"), cfg).unwrap();
    assert!(plan_line(d, &[("VOUCH_T_VAR", "1")]).ends_with("definition changed"));
}

#[test]
fn a_failed_run_leaves_a_hint_and_the_reason_stays_none() {
    let r = repo(
        "[check.f]\nrun = \"exit 1\"\ninputs = [\"a.txt\"]\n",
        &[("a.txt", "a\n")],
    );
    assert_eq!(code(&vouch(r.path(), &["run"])), 1);
    assert!(plan_line(r.path(), &[]).ends_with("no pass recorded"));
    std::fs::write(r.path().join("a.txt"), "b\n").unwrap();
    assert!(plan_line(r.path(), &[]).ends_with("a.txt changed"));
}

#[test]
fn a_forged_hint_changes_the_text_only_never_the_decision() {
    let r = plan_repo();
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let hints = d.join(".git/vouch/hints");
    assert!(hints.join("c.json").is_file());
    // Garbage and a hint claiming other files: still cached, still no run.
    std::fs::write(hints.join("c.json"), "not json").unwrap();
    assert!(out(&vouch(d, &["plan"])).starts_with("vouch plan: 1 cached"));
    std::fs::write(d.join("src/a.txt"), "changed\n").unwrap();
    assert!(plan_line(d, &[]).ends_with("no pass recorded"));
    std::fs::write(
        hints.join("c.json"),
        r#"{"v":1,"fp":"x","def":"","files":{"src/a.txt":"100644 zzz"},"global":{},"env":{},"versions":{}}"#,
    )
    .unwrap();
    assert!(plan_line(d, &[]).contains("src/a.txt changed"));
    // A hint that says everything is the same cannot make the check pass.
    let o = vouch(d, &["run"]);
    assert!(out(&o).contains("pass      c"), "{}", out(&o));
}

#[test]
fn control_bytes_do_not_blow_up_the_json_budget() {
    let cfg = "[check.ctl]\nrun = '''awk 'BEGIN { for (i = 0; i < 100; i++) { s = \"error \"; for (j = 0; j < 190; j++) s = s sprintf(\"%c\", 1 + j % 8); print s } }'; exit 1'''\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run", "--json"]);
    assert!(out(&o).len() < 12 * 1024, "{} bytes", out(&o).len());
    let v = json(&o);
    for l in v["checks"][0]["excerpt"].as_array().unwrap() {
        assert!(l
            .as_str()
            .unwrap()
            .chars()
            .all(|c| !c.is_control() || c == '\t'));
    }
    let o = vouch(r.path(), &["run", "--only", "ctl"]);
    assert!(out(&o).len() < 12 * 1024);
}

#[test]
fn ansi_coloured_output_is_stripped_and_within_limits() {
    let cfg = "[check.col]\nrun = '''i=0; while [ $i -lt 300 ]; do printf '\\033[31merror %s\\033[0m\\n' $i; i=$((i+1)); done; exit 1'''\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert!(!text.contains('\u{1b}'), "{text}");
    assert!(text.len() < 12 * 1024);
    let ex = excerpt_lines(&text);
    assert!(ex.len() <= 60);
    assert_eq!(*ex.last().unwrap(), "error 299");
    let j = out(&vouch(r.path(), &["run", "--json"]));
    assert!(j.len() < 12 * 1024 && !j.contains("\\u001b"));
}

#[test]
fn a_50_mb_line_without_newline_gives_a_short_excerpt() {
    let cfg = "[check.huge]\nrun = '''head -c 52428800 /dev/zero | tr '\\0' x; exit 1'''\ninputs = [\"a.txt\"]\n";
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 1);
    let text = out(&o);
    let ex = excerpt_lines(&text);
    assert_eq!(ex.len(), 1, "{text}");
    assert_eq!(ex[0].chars().count(), 200);
    assert!(text.len() < 12 * 1024);
}

#[test]
fn a_forged_hint_cannot_inject_lines_into_plan() {
    let r = plan_repo();
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    std::fs::write(d.join("src/a.txt"), "changed\n").unwrap();
    std::fs::write(
        d.join(".git/vouch/hints/c.json"),
        r#"{"v":1,"fp":"x","def":"","files":{"src/a.txt":"1","src/zz\ncached   x":"1"},"global":{},"env":{},"versions":{}}"#,
    )
    .unwrap();
    let text = out(&vouch(d, &["plan"]));
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(!text.lines().any(|l| l.starts_with("cached   x")), "{text}");
    assert!(text.contains("src/zz\u{fffd}cached   x removed"), "{text}");
}

#[test]
fn a_hint_equal_to_the_current_parts_does_not_make_a_pass() {
    let r = plan_repo();
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    // The hint now equals the current components; remove the pass.
    std::fs::remove_file(d.join(".git/vouch/record.jsonl")).unwrap();
    assert!(plan_line(d, &[]).ends_with("no pass recorded"));
    let v = json(&vouch(d, &["plan", "--json"]));
    assert_eq!(v["checks"][0]["action"], "run");
    // And `run` runs it.
    assert!(out(&vouch(d, &["run"])).contains("pass      c"));
}

#[test]
fn plan_output_is_bounded_for_many_checks() {
    let mut cfg = String::new();
    for i in 0..300 {
        cfg.push_str(&format!(
            "[check.a_check_with_a_rather_long_name_number_{i:03}]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n"
        ));
    }
    let r = repo(&cfg, &[("a.txt", "a\n")]);
    let text = out(&vouch(r.path(), &["plan"]));
    assert!(text.len() < 12 * 1024, "{} bytes", text.len());
    assert!(text.trim_end().ends_with("more checks: vouch plan --json"));
    let o = vouch(r.path(), &["plan", "--json"]);
    assert!(out(&o).len() < 12 * 1024, "{} bytes", out(&o).len());
    let v = json(&o);
    assert_eq!(
        v["checks"].as_array().unwrap().len() as u64 + v["omitted"].as_u64().unwrap(),
        300
    );
}

#[test]
fn plan_json_has_the_shape() {
    let r = plan_repo();
    let d = r.path();
    let v = json(&vouch(d, &["plan", "--json"]));
    assert_eq!(v["version"], 1);
    assert_eq!(v["command"], "plan");
    assert_eq!(v["branch"], false);
    let c = &v["checks"][0];
    assert_eq!(c["check"], "c");
    assert_eq!(c["config"], "local");
    assert_eq!(c["action"], "run");
    assert_eq!(c["fp"].as_str().unwrap().len(), 64);
    assert_eq!(c["reason"]["kind"], "none");
    vouch(d, &["run"]);
    std::fs::write(d.join("src/a.txt"), "changed\n").unwrap();
    let v = json(&vouch(d, &["plan", "--json"]));
    assert_eq!(v["checks"][0]["reason"]["kind"], "changed");
    assert_eq!(v["checks"][0]["reason"]["paths"][0], "src/a.txt");
    vouch(d, &["run"]);
    let v = json(&vouch(d, &["plan", "--json"]));
    assert_eq!(v["checks"][0]["action"], "cached");
    assert!(v["checks"][0]["reason"].is_null());
}

#[test]
fn plan_says_run_exactly_for_what_run_runs() {
    let cfg = "[check.cached]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\n[check.changed]\nrun = \"true\"\ninputs = [\"b.txt\"]\n\n[check.fresh]\nrun = \"true\"\ninputs = [\"c.txt\"]\n\n[check.hand]\nrun = \"true\"\nmanual = true\ninputs = [\"a.txt\"]\n\n[check.big]\nrun = \"true\"\ninputs = [\"d.txt\"]\ncovers = [\"small\"]\n\n[check.small]\nrun = \"true\"\ninputs = [\"d.txt\"]\n";
    let r = repo(
        cfg,
        &[
            ("a.txt", "a\n"),
            ("b.txt", "b\n"),
            ("c.txt", "c\n"),
            ("d.txt", "d\n"),
        ],
    );
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run", "--only", "cached,changed"])), 0);
    std::fs::write(d.join("b.txt"), "b2\n").unwrap();
    let before = record_lines(d);
    let state = snapshot(d);

    let plan = out(&vouch(d, &["plan"]));
    assert_eq!(record_lines(d), before, "plan must not record");
    // No run folder, no log, no hint rewrite, no event: nothing changed.
    assert_eq!(snapshot(d), state, "plan must not write anything");
    let word_for = |action: &str| -> Vec<String> {
        plan.lines()
            .skip(1)
            .filter(|l| l.starts_with(action))
            .map(|l| l.split_whitespace().nth(1).unwrap().to_string())
            .collect()
    };
    let mut planned = word_for("run");
    planned.sort();
    assert_eq!(planned, ["big", "changed", "fresh"], "{plan}");
    assert_eq!(word_for("cached"), ["cached"], "{plan}");
    assert_eq!(word_for("manual"), ["hand"], "{plan}");
    assert!(plan.contains("covered  small   by big"), "{plan}");

    let o = vouch(d, &["run", "--json"]);
    let v = json(&o);
    let mut ran: Vec<&str> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["outcome"] != "cached")
        .map(|c| c["check"].as_str().unwrap())
        .collect();
    ran.sort();
    // `run` runs what plan says run; the covered check gets its pass from big.
    assert_eq!(ran, ["big", "changed", "fresh", "small"]);
    let small = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "small")
        .unwrap();
    assert_eq!(small["outcome"], "covered");
    // Afterwards nothing is left to run.
    let plan = out(&vouch(d, &["plan"]));
    assert!(!plan.lines().any(|l| l.starts_with("run ")), "{plan}");
}
