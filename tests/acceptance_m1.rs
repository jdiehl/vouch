use std::path::{Path, PathBuf};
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

/// A repository on `main` with `vouch.toml` and the given files committed.
fn repo(config: &str, files: &[(&str, &str)]) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "user.name", "Test"]);
    git(d, &["config", "user.email", "test@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    std::fs::write(d.join("vouch.toml"), config).unwrap();
    write(d, files);
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (p, c) in files {
        let path = dir.join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, c).unwrap();
    }
}

fn commit_all(dir: &Path, msg: &str) {
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", msg]);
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

/// The first line of the output that names the check as its subject.
fn line_of<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find(|l| l.split_whitespace().nth(1) == Some(name))
        .unwrap_or_else(|| panic!("no line for {name} in:\n{text}"))
}

fn outcome_of<'a>(text: &'a str, name: &str) -> &'a str {
    line_of(text, name).split_whitespace().next().unwrap()
}

#[test]
// Requirement: AC-1
fn ac1_a_change_runs_only_the_checks_whose_inputs_match() {
    let aux = tempfile::tempdir().unwrap();
    let ran = aux.path().join("ran");
    let cfg = format!(
        "[check.go-test]\nrun = \"echo go-test >> {r}\"\ninputs = [\"internal/**\"]\n\n\
         [check.go-vet]\nrun = \"echo go-vet >> {r}\"\ninputs = [\"internal/**\"]\n\n\
         [check.web-lint]\nrun = \"echo web-lint >> {r}\"\ninputs = [\"web/**\"]\n\n\
         [check.web-test]\nrun = \"echo web-test >> {r}\"\ninputs = [\"web/**\"]\n",
        r = ran.display()
    );
    let r = repo(
        &cfg,
        &[
            ("internal/a.go", "package a\n"),
            ("web/b.ts", "export {}\n"),
        ],
    );
    // A baseline on main, so the branch's run depends on fingerprints.
    let base = vouch(r.path(), &["run"]);
    assert_eq!(code(&base), 0, "{}", out(&base));
    std::fs::remove_file(&ran).unwrap();
    git(r.path(), &["checkout", "-q", "-b", "feature"]);
    write(
        r.path(),
        &[
            ("internal/a.go", "package a\n// changed\n"),
            ("web/b.ts", "export const b = 1\n"),
        ],
    );
    commit_all(r.path(), "change both");

    let first = vouch(r.path(), &["run"]);
    assert_eq!(code(&first), 0, "{}", out(&first));
    let mut names: Vec<String> = std::fs::read_to_string(&ran)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    names.sort();
    assert_eq!(names, ["go-test", "go-vet", "web-lint", "web-test"]);
    for n in ["go-test", "go-vet", "web-lint", "web-test"] {
        assert_eq!(outcome_of(&out(&first), n), "pass", "{}", out(&first));
    }
    std::fs::remove_file(&ran).unwrap();
    write(r.path(), &[("web/b.ts", "export const b = 2\n")]);
    commit_all(r.path(), "change web");
    let second = vouch(r.path(), &["run"]);
    let text = out(&second);
    assert_eq!(code(&second), 0, "{text}");
    let mut names: Vec<String> = std::fs::read_to_string(&ran)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    names.sort();
    assert_eq!(names, ["web-lint", "web-test"], "{text}");
    assert_eq!(outcome_of(&text, "go-test"), "cached", "{text}");
    assert_eq!(outcome_of(&text, "go-vet"), "cached", "{text}");
    assert_eq!(outcome_of(&text, "web-lint"), "pass", "{text}");
    assert_eq!(outcome_of(&text, "web-test"), "pass", "{text}");
}

#[test]
// Requirement: AC-4
fn ac4_an_input_changed_during_the_run_is_discarded_and_not_recorded() {
    let aux = tempfile::tempdir().unwrap();
    let marker = aux.path().join("edited");
    // The first execution edits its own input while running; later ones do not.
    let cfg = format!(
        "[check.reader]\nrun = \"if [ ! -e {m} ]; then touch {m}; echo changed >> a.txt; fi\"\ninputs = [\"a.txt\"]\n",
        m = marker.display()
    );
    let r = repo(&cfg, &[("a.txt", "a\n")]);

    let first = vouch(r.path(), &["run"]);
    let text = out(&first);
    assert_eq!(code(&first), 1, "{text}\n{}", err(&first));
    assert_eq!(outcome_of(&text, "reader"), "discarded", "{text}");
    assert_eq!(
        record(r.path()),
        "",
        "a discarded result must not be recorded"
    );

    // Nothing was recorded, so the next run executes the check again.
    let second = vouch(r.path(), &["run"]);
    let text = out(&second);
    assert_eq!(code(&second), 0, "{text}");
    assert_eq!(outcome_of(&text, "reader"), "pass", "{text}");
    assert_eq!(record(r.path()).lines().count(), 1);
}

#[test]
// Requirement: AC-5
fn ac5_a_revert_to_earlier_content_is_cached() {
    let aux = tempfile::tempdir().unwrap();
    let ran = aux.path().join("ran");
    let cfg = format!(
        "[check.t]\nrun = \"echo t >> {r}\"\ninputs = [\"a.txt\"]\n",
        r = ran.display()
    );
    let r = repo(&cfg, &[("a.txt", "one\n")]);
    let runs = || {
        std::fs::read_to_string(&ran)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };

    let o = vouch(r.path(), &["run"]);
    assert_eq!(outcome_of(&out(&o), "t"), "pass", "{}", out(&o));
    assert_eq!(runs(), 1);

    write(r.path(), &[("a.txt", "two\n")]);
    commit_all(r.path(), "change");
    let o = vouch(r.path(), &["run"]);
    assert_eq!(outcome_of(&out(&o), "t"), "pass", "{}", out(&o));
    assert_eq!(runs(), 2);

    write(r.path(), &[("a.txt", "one\n")]);
    commit_all(r.path(), "revert");
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert!(out(&o).contains("nothing to run, 1 cached"), "{}", out(&o));
    assert_eq!(runs(), 2, "a cached check must not execute");
    assert_eq!(record(r.path()).lines().count(), 2);
}

#[test]
// Requirement: AC-7
fn ac7_not_with_and_after_are_respected_with_eight_jobs() {
    let aux = tempfile::tempdir().unwrap();
    let f = aux.path().join("stamps");
    let cmd = |n: &str| {
        format!(
            "echo start {n} >> {s}; sleep 1; echo end {n} >> {s}",
            s = f.display()
        )
    };
    let mut cfg = String::from("[run]\njobs = 8\n");
    for n in ["p1", "p2", "free1", "free2"] {
        cfg.push_str(&format!("\n[check.{n}]\nrun = \"{}\"\n", cmd(n)));
    }
    cfg.push_str(&format!(
        "\n[check.n1]\nrun = \"{}\"\nnot_with = [\"n2\", \"n3\"]\n",
        cmd("n1")
    ));
    cfg.push_str(&format!("\n[check.n2]\nrun = \"{}\"\n", cmd("n2")));
    cfg.push_str(&format!(
        "\n[check.n3]\nrun = \"{}\"\nnot_with = [\"n2\"]\n",
        cmd("n3")
    ));
    cfg.push_str(&format!(
        "\n[check.d1]\nrun = \"{}\"\nafter = [\"p1\", \"p2\"]\n",
        cmd("d1")
    ));
    cfg.push_str(&format!(
        "\n[check.d2]\nrun = \"{}\"\nafter = [\"d1\"]\n",
        cmd("d2")
    ));
    let r = repo(&cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));

    let text = std::fs::read_to_string(&f).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 18, "{lines:?}");
    let pos = |l: String| {
        lines
            .iter()
            .position(|x| *x == l)
            .unwrap_or_else(|| panic!("{l} missing in {lines:?}"))
    };
    let start = |n: &str| pos(format!("start {n}"));
    let end = |n: &str| pos(format!("end {n}"));
    // `after`: dependents start after every predecessor ended.
    assert!(
        end("p1") < start("d1") && end("p2") < start("d1"),
        "{lines:?}"
    );
    assert!(end("d1") < start("d2"), "{lines:?}");
    // `not_with`: no pair overlaps, whichever side names the other.
    for (a, b) in [("n1", "n2"), ("n1", "n3"), ("n2", "n3")] {
        assert!(
            end(a) < start(b) || end(b) < start(a),
            "{a} overlaps {b}: {lines:?}"
        );
    }
    // Unconstrained checks do run together: with 8 jobs all of these start
    // before the first one ends.
    let first_end = lines.iter().position(|l| l.starts_with("end")).unwrap();
    for n in ["p1", "p2", "free1", "free2"] {
        assert!(start(n) < first_end, "{lines:?}");
    }
}

#[test]
// Requirement: AC-7
fn ac7_an_after_cycle_fails_the_config_load_with_exit_2() {
    let cfg = "[check.a]\nrun = \"true\"\nafter = [\"b\"]\n\n[check.b]\nrun = \"true\"\nafter = [\"a\"]\n";
    let r = repo(cfg, &[]);
    let o = vouch(r.path(), &["run"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("cycle"), "{}", err(&o));
    assert_eq!(record(r.path()), "");
}

#[test]
// Requirement: AC-8
// Requirement: RF-OUT-1
fn ac8_a_failing_check_prints_a_bounded_excerpt_and_its_log_path() {
    let cfg = r#"[check.noisy]
run = '''awk 'BEGIN { for (i = 0; i < 20000; i++) { if (i % 50 == 0) print "error at " i " " sprintf("%400s", "x"); else print "line " i " " sprintf("%250s", "y") } }'; exit 1'''
inputs = ["a.txt"]
"#;
    let r = repo(cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    assert_eq!(code(&o), 1, "{}", &text[..text.len().min(500)]);
    assert_eq!(outcome_of(&text, "noisy"), "fail");
    assert!(text.len() < 12 * 1024, "{} bytes", text.len());
    let excerpt: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("    | "))
        .collect();
    assert!(!excerpt.is_empty());
    assert!(excerpt.len() <= 60, "{} excerpt lines", excerpt.len());
    assert!(
        excerpt.iter().all(|l| l.chars().count() <= 200),
        "an excerpt line is longer than 200 characters"
    );
    let log = text
        .lines()
        .find_map(|l| l.strip_prefix("    log: "))
        .expect("log path line");
    let content = std::fs::read_to_string(log).unwrap();
    assert!(
        content.lines().count() >= 20000,
        "the log keeps the whole output"
    );
}

#[test]
// Requirement: AC-8
// Requirement: RF-OUT-1
fn ac8_many_failing_checks_share_one_output_budget() {
    let mut cfg = String::new();
    let names = ["n1", "n2", "n3", "n4", "n5"];
    for n in names {
        cfg.push_str(&format!(
            "[check.{n}]\nrun = '''awk 'BEGIN {{ for (i = 0; i < 2000; i++) {{ if (i % 20 == 0) print \"error at \" i \" \" sprintf(\"%300s\", \"x\"); else print \"line \" i \" \" sprintf(\"%250s\", \"y\") }} }}'; exit 1'''\ninputs = [\"a.txt\"]\n\n"
        ));
    }
    let r = repo(&cfg, &[("a.txt", "a\n")]);
    let o = vouch(r.path(), &["run"]);
    let text = out(&o);
    eprintln!("stdout bytes: {}", text.len());
    assert_eq!(code(&o), 1);
    assert!(text.len() < 12288, "{} bytes", text.len());
    for n in names {
        assert_eq!(outcome_of(&text, n), "fail", "{n}");
    }
    // Every check names its log, however little room is left.
    assert_eq!(
        text.lines().filter(|l| l.starts_with("    log: ")).count(),
        5,
        "{text}"
    );
    // The checks after the budget ran out send to the log, with no header
    // of an empty tail.
    assert!(!text.contains("the last 0 of"), "{text}");
    let more: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("    | ... more: vouch log "))
        .collect();
    assert!(!more.is_empty(), "the budget never ran out:\n{text}");
    assert_eq!(
        more.last().copied(),
        Some("    | ... more: vouch log n5"),
        "{text}"
    );
    // A check with a `more` line shows nothing else.
    for l in &more {
        let n = l.rsplit(' ').next().unwrap();
        let block: Vec<&str> = text
            .lines()
            .skip_while(|x| x.split_whitespace().nth(1) != Some(n))
            .skip(1)
            .take_while(|x| x.starts_with("    "))
            .filter(|x| x.starts_with("    | "))
            .collect();
        assert_eq!(block, [*l], "{text}");
    }
}
