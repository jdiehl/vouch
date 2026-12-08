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

fn commit_file(dir: &Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", name]);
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

fn json(o: &Output) -> Value {
    let text = out(o);
    assert_eq!(text.lines().count(), 1, "one line expected: {text}");
    serde_json::from_str(&text).unwrap()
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

const TWO: &str = r#"
[check.fmt]
run = "true"
inputs = ["src/**", "!src/gen/**"]

[check.docs]
run = "true"
inputs = ["docs/*.md"]
"#;

fn two() -> TempDir {
    let r = repo(TWO, &[]);
    let d = r.path();
    std::fs::create_dir_all(d.join("src/gen")).unwrap();
    std::fs::create_dir_all(d.join("docs")).unwrap();
    std::fs::write(d.join("src/a.rs"), "a").unwrap();
    std::fs::write(d.join("src/gen/g.rs"), "g").unwrap();
    std::fs::write(d.join("docs/x.md"), "x").unwrap();
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "files"]);
    r
}

#[test]
fn plan_branch_lists_checks_touched_by_the_branch() {
    let r = two();
    let d = r.path();
    git(d, &["checkout", "-q", "-b", "feature"]);
    commit_file(d, "docs/y.md", "y");
    let o = vouch(d, &["plan", "--branch"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.starts_with("vouch plan: 1 to run\n"), "{text}");
    assert!(text.contains("run      docs"), "{text}");
    assert!(text.contains("docs/y.md"), "{text}");
    assert!(!text.contains("fmt"), "{text}");

    let o = vouch(d, &["plan", "--branch", "--json"]);
    let v = json(&o);
    assert_eq!(v["branch"], true);
    assert_eq!(v["checks"].as_array().unwrap().len(), 1);
    assert_eq!(v["checks"][0]["check"], "docs");
    assert_eq!(v["checks"][0]["action"], "run");
    assert_eq!(v["checks"][0]["reason"]["kind"], "changed");
    assert_eq!(v["checks"][0]["reason"]["paths"][0], "docs/y.md");
}

#[test]
fn plan_branch_takes_a_base() {
    let r = two();
    let d = r.path();
    commit_file(d, "src/b.rs", "b");
    // From main itself nothing differs; from the first commit the new file does.
    let o = vouch(d, &["plan", "--branch"]);
    assert!(out(&o).contains("nothing to run"), "{}", out(&o));
    let o = vouch(d, &["plan", "--branch", "--base", "HEAD~1"]);
    assert_eq!(code(&o), 0);
    assert!(out(&o).contains("run      fmt"), "{}", out(&o));
    let o = vouch(d, &["plan", "--branch", "--base", "--evil"]);
    assert_eq!(code(&o), 2);
}

#[test]
fn which_names_the_check_and_the_glob() {
    let r = two();
    let d = r.path();
    let o = vouch(d, &["which", "src/a.rs", "src/gen/g.rs", "docs/x.md"]);
    assert_eq!(code(&o), 0);
    assert_eq!(
        out(&o),
        "src/a.rs: run fmt (src/**)\nsrc/gen/g.rs: no check\ndocs/x.md: run docs (docs/*.md)\n",
    );
    let o = vouch(d, &["which", "src/a.rs", "--json"]);
    let v = json(&o);
    assert_eq!(v["command"], "which");
    assert_eq!(v["paths"][0]["path"], "src/a.rs");
    assert_eq!(v["paths"][0]["run"][0]["check"], "fmt");
    assert_eq!(v["paths"][0]["run"][0]["glob"], "src/**");
    assert_eq!(v["paths"][0]["file"].as_array().unwrap().len(), 0);
}

#[test]
fn which_refuses_a_path_outside_the_repository() {
    let r = two();
    let o = vouch(r.path(), &["which", "/etc/hosts"]);
    assert_eq!(code(&o), 2);
}

#[test]
fn run_files_runs_only_the_checks_the_files_touch() {
    let r = two();
    let d = r.path();
    let o = vouch(d, &["run", "--files", "docs/x.md"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let text = out(&o);
    assert!(text.contains("docs"), "{text}");
    assert!(!text.contains("fmt"), "{text}");
    let o = vouch(d, &["run", "--files", "docs/new.md", "--json"]);
    assert_eq!(code(&o), 0);
}

#[test]
fn list_shows_one_line_per_check() {
    let r = two();
    let d = r.path();
    let o = vouch(d, &["list"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.contains("fmt - - after= not_with= timeout="), "{text}");
    assert_eq!(text.lines().count(), 2);
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let text = out(&vouch(d, &["list"]));
    assert!(text.contains("fmt - pass "), "{text}");
    let v = json(&vouch(d, &["list", "--json"]));
    assert_eq!(v["checks"].as_array().unwrap().len(), 2);
    assert_eq!(v["checks"][0]["last"], "pass");
}

#[test]
fn explain_shows_status_and_inputs() {
    let r = two();
    let d = r.path();
    let o = vouch(d, &["explain", "fmt"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.contains("check fmt (local config)"), "{text}");
    assert!(text.contains("status: run"), "{text}");
    assert!(text.contains("inputs: src/**, !src/gen/**"), "{text}");
    assert!(text.contains("files: 1"), "{text}");
    assert!(text.len() < 12_000);
    let o = vouch(d, &["explain", "nope"]);
    assert_eq!(code(&o), 2);
    let v = json(&vouch(d, &["explain", "fmt", "--json"]));
    assert_eq!(v["ok"], true);
}

const FAILING: &str = r#"
[check.bad]
run = "echo 'error: broke'; exit 1"
inputs = ["a.txt"]

[check.good]
run = "true"
inputs = ["a.txt"]
"#;

#[test]
fn last_and_log_read_the_newest_run() {
    let r = repo(FAILING, &[("a.txt", "a")]);
    let d = r.path();
    let o = vouch(d, &["last"]);
    assert_eq!(code(&o), 2, "no run yet");
    assert_eq!(code(&vouch(d, &["run"])), 1);

    let o = vouch(d, &["last"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.starts_with("vouch last: run r-"), "{text}");
    assert!(text.contains("fail"), "{text}");
    assert!(text.contains("pass"), "{text}");
    assert!(text.contains("vouch last: "), "{text}");

    let o = vouch(d, &["log"]);
    assert_eq!(code(&o), 0);
    assert!(out(&o).contains("error: broke"), "{}", out(&o));

    let o = vouch(d, &["log", "bad"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.starts_with("vouch log: bad (run r-"), "{text}");
    assert!(text.contains("error: broke"), "{text}");
    assert!(text.contains("    log: "), "{text}");
    assert_eq!(code(&vouch(d, &["log", "missing"])), 2);
    assert_eq!(code(&vouch(d, &["log", "bad", "--run", "../x"])), 2);

    let v = json(&vouch(d, &["last", "--json"]));
    assert_eq!(v["command"], "last");
    assert_eq!(v["ok"], true);
}

#[test]
// Requirement: RF-OUT-1
fn log_of_a_noisy_check_stays_within_the_budget() {
    let cfg = r#"[check.noisy]
run = '''awk 'BEGIN { for (i = 0; i < 20000; i++) print "error line " i }'; exit 1'''
inputs = ["a.txt"]
"#;
    let r = repo(cfg, &[("a.txt", "a")]);
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 1);
    for args in [vec!["log", "noisy"], vec!["log"], vec!["last"]] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 0);
        assert!(out(&o).len() < 12_000, "{args:?}: {} bytes", out(&o).len());
    }
}

#[test]
// Requirement: RF-OUT-1
fn many_checks_stay_within_the_budget_with_a_count_of_the_rest() {
    let mut cfg = String::new();
    for i in 0..600 {
        cfg.push_str(&format!(
            "[check.check_with_a_rather_long_name_{i:04}]\nrun = \"true\"\ninputs = [\"a.txt\"]\n"
        ));
    }
    let r = repo(&cfg, &[("a.txt", "a")]);
    let d = r.path();
    git(d, &["checkout", "-q", "-b", "f"]);
    commit_file(d, "a.txt", "b");
    for args in [
        vec!["list"],
        vec!["plan", "--branch"],
        vec!["list", "--json"],
        vec!["plan", "--branch", "--json"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(code(&o), 0);
        assert!(out(&o).len() < 12_000, "{args:?}: {} bytes", out(&o).len());
    }
    assert!(out(&vouch(d, &["list"])).contains("more checks: vouch list --json"));
    let v = json(&vouch(d, &["list", "--json"]));
    assert!(v["omitted"].as_u64().unwrap() > 0);
    let v = json(&vouch(d, &["plan", "--branch", "--json"]));
    assert!(v["omitted"].as_u64().unwrap() > 0);
}

#[test]
// Requirement: RF-OUT-1
fn control_bytes_from_the_config_do_not_reach_the_output() {
    // An ESC in a run command and in globs (TOML escapes); the config does
    // not accept one in a check name.
    let cfg = "[check.a]\nrun = \"echo \\u001b[31mred\"\ninputs = [\"a\\u001b*.txt\", \"a.txt\"]\n\
               [check.c]\nrun = \"true\"\ninputs = [\"a.txt\", \"x\\u001b/**\"]\n";
    let r = repo(cfg, &[("a.txt", "a")]);
    let d = r.path();
    for args in [
        vec!["list"],
        vec!["explain", "a"],
        vec!["explain", "c"],
        vec!["which", "a.txt"],
        vec!["list", "--json"],
        vec!["explain", "a", "--json"],
        vec!["explain", "c", "--json"],
        vec!["which", "a.txt", "--json"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(
            code(&o),
            0,
            "{args:?}: {:?}",
            String::from_utf8_lossy(&o.stderr)
        );
        let text = out(&o);
        // JSON escapes ESC as \u001b; no raw control byte may remain.
        assert!(
            !text.bytes().any(|b| b < 0x20 && b != b'\n'),
            "{args:?}: {text:?}"
        );
        assert!(!text.contains('\u{1b}'), "{args:?}: {text:?}");
    }
}

#[test]
fn queries_write_nothing() {
    let r = two();
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    git(d, &["checkout", "-q", "-b", "f"]);
    commit_file(d, "src/c.rs", "c");
    let before = snapshot(d);
    assert!(!before.is_empty());
    for args in [
        vec!["plan", "--branch"],
        vec!["plan", "--branch", "--json"],
        vec!["which", "src/c.rs"],
        vec!["list"],
        vec!["explain", "fmt"],
        vec!["last"],
        vec!["log"],
        vec!["log", "fmt"],
    ] {
        let o = vouch(d, &args);
        assert_eq!(
            code(&o),
            0,
            "{args:?}: {:?}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    assert_eq!(snapshot(d), before);
}

/// Names of the checks in a `plan --branch --json` answer, by action.
fn plan_names(d: &Path, args: &[&str]) -> Vec<(String, String, String)> {
    let mut a = vec!["plan", "--branch", "--json"];
    a.extend_from_slice(args);
    let v = json(&vouch(d, &a));
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["check"].as_str().unwrap().to_string(),
                c["action"].as_str().unwrap().to_string(),
                c["reason"]["kind"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

const GLOBAL: &str = r#"
[global]
inputs = ["Cargo.lock"]

[check.build]
run = "true"
inputs = ["src/**"]

[check.always]
run = "true"
"#;

fn global_repo() -> TempDir {
    let r = repo(GLOBAL, &[("Cargo.lock", "1")]);
    std::fs::create_dir_all(r.path().join("src")).unwrap();
    std::fs::write(r.path().join("src/a.rs"), "a").unwrap();
    git(r.path(), &["add", "."]);
    git(r.path(), &["commit", "-q", "-m", "src"]);
    git(r.path(), &["checkout", "-q", "-b", "f"]);
    r
}

#[test]
fn a_global_input_touches_every_check() {
    let r = global_repo();
    let d = r.path();
    commit_file(d, "Cargo.lock", "2");
    let names = plan_names(d, &[]);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().all(|n| n.1 == "run" && n.2 == "global"));
    let text = out(&vouch(d, &["plan", "--branch"]));
    assert!(text.contains("global input Cargo.lock"), "{text}");

    let o = vouch(d, &["run", "--files", "Cargo.lock", "--json"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.contains("build") && text.contains("always"), "{text}");
}

#[test]
fn a_changed_config_touches_every_check() {
    let r = global_repo();
    let d = r.path();
    let cfg = std::fs::read_to_string(d.join("vouch.toml"))
        .unwrap()
        .replace(
            "run = \"true\"\ninputs = [\"src/**\"]",
            "run = \"exit 0\"\ninputs = [\"src/**\"]",
        );
    commit_file(d, "vouch.toml", &cfg);
    let names = plan_names(d, &[]);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().any(|n| n.2 == "config"), "{names:?}");
    let text = out(&vouch(d, &["plan", "--branch"]));
    assert!(text.contains("vouch.toml changed"), "{text}");

    let o = vouch(d, &["run", "--files", "vouch.toml"]);
    let text = out(&o);
    assert!(text.contains("build") && text.contains("always"), "{text}");
}

#[test]
fn a_check_without_inputs_or_with_computed_inputs_is_always_touched() {
    let cfg = "[check.none]\nrun = \"true\"\n\n[check.comp]\nrun = \"true\"\ninputs = [\"zzz\"]\n\
               computed = \"echo a.txt\"\n\n[check.own]\nrun = \"true\"\ninputs = [\"own.txt\"]\n";
    let r = repo(cfg, &[("own.txt", "o"), ("other.txt", "x")]);
    let d = r.path();
    git(d, &["checkout", "-q", "-b", "f"]);
    commit_file(d, "other.txt", "y");
    let names = plan_names(d, &[]);
    let got: Vec<_> = names.iter().map(|n| (n.0.as_str(), n.2.as_str())).collect();
    assert!(got.contains(&("none", "no_inputs")), "{got:?}");
    assert!(got.contains(&("comp", "computed")), "{got:?}");
    assert!(!got.iter().any(|g| g.0 == "own"), "{got:?}");
    let text = out(&vouch(d, &["plan", "--branch"]));
    assert!(text.contains("no inputs: always"), "{text}");
    assert!(text.contains("computed inputs"), "{text}");

    let o = vouch(d, &["run", "--files", "other.txt"]);
    let text = out(&o);
    assert!(text.contains("none") && text.contains("comp"), "{text}");
    assert!(!text.contains("own"), "{text}");
}

#[test]
fn plan_branch_counts_uncommitted_and_untracked_changes() {
    let r = two();
    let d = r.path();
    git(d, &["checkout", "-q", "-b", "f"]);
    assert!(plan_names(d, &[]).is_empty());
    std::fs::write(d.join("src/a.rs"), "edited").unwrap();
    let names = plan_names(d, &[]);
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(names[0].0, "fmt");
    git(d, &["checkout", "--", "src/a.rs"]);
    std::fs::write(d.join("docs/new.md"), "n").unwrap();
    let names = plan_names(d, &[]);
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(names[0].0, "docs");
    std::fs::remove_file(d.join("docs/new.md")).unwrap();
    std::fs::remove_file(d.join("docs/x.md")).unwrap();
    let names = plan_names(d, &[]);
    assert_eq!(names[0].0, "docs", "a deletion counts");
}

#[test]
// Requirement: RF-FP-1
fn run_files_keeps_a_touched_check_with_a_pass_cached() {
    let r = two();
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = vouch(d, &["run", "--files", "docs/x.md", "--json"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.contains("cached"), "{text}");
    let o = vouch(d, &["plan", "--branch", "--json"]);
    assert_eq!(code(&o), 0);
}

#[test]
fn a_directory_argument_stands_for_the_files_under_it() {
    let r = two();
    let d = r.path();
    std::fs::write(d.join("docs/untracked.md"), "u").unwrap();
    let o = vouch(d, &["which", "docs"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(text.contains("docs/x.md: run docs"), "{text}");
    assert!(text.contains("docs/untracked.md: run docs"), "{text}");
    let o = vouch(d, &["run", "--files", "src"]);
    let text = out(&o);
    assert!(text.contains("fmt"), "{text}");
    assert!(!text.contains("docs"), "{text}");
}

#[test]
fn a_deleted_directory_still_selects_the_checks_of_its_tracked_files() {
    let r = two();
    let d = r.path();
    std::fs::remove_dir_all(d.join("docs")).unwrap();
    let o = vouch(d, &["which", "docs"]);
    assert_eq!(code(&o), 0);
    assert!(out(&o).contains("docs/x.md: run docs"), "{}", out(&o));
    let o = vouch(d, &["run", "--files", "docs"]);
    let text = out(&o);
    assert!(text.contains("docs"), "{text}");
    assert!(!text.contains("nothing to run"), "{text}");
}

#[test]
fn a_path_is_literal_to_git() {
    let r = two();
    let d = r.path();
    std::fs::create_dir_all(d.join(":(glob)docs")).unwrap();
    std::fs::write(d.join(":(glob)docs/z.md"), "z").unwrap();
    let o = vouch(d, &["which", ":(glob)docs"]);
    assert_eq!(code(&o), 0, "{:?}", String::from_utf8_lossy(&o.stderr));
    let text = out(&o);
    assert!(text.contains(":(glob)docs/z.md: no check"), "{text}");
    assert!(!text.contains("docs/x.md"), "{text}");
}

#[test]
fn a_changed_alternate_config_is_named_by_its_path() {
    let r = global_repo();
    let d = r.path();
    std::fs::create_dir_all(d.join("cfg")).unwrap();
    let cfg = std::fs::read_to_string(d.join("vouch.toml")).unwrap();
    std::fs::write(d.join("cfg/alt.toml"), &cfg).unwrap();
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "alt"]);
    commit_file(d, "cfg/alt.toml", &format!("{cfg}\n# edit\n"));
    let o = vouch(d, &["plan", "--branch", "--config", "cfg/alt.toml"]);
    let text = out(&o);
    assert!(text.contains("cfg/alt.toml changed"), "{text}");
    assert!(!text.contains("vouch.toml changed"), "{text}");
}

#[test]
fn which_reports_global_inputs_and_unions_the_protected_config() {
    let r = global_repo();
    let d = r.path();
    let o = vouch(d, &["which", "Cargo.lock", "src/a.rs"]);
    let text = out(&o);
    assert!(
        text.contains("Cargo.lock: every check (global input Cargo.lock)"),
        "{text}"
    );
    assert!(text.contains("src/a.rs: run build (src/**)"), "{text}");
    let v = json(&vouch(d, &["which", "Cargo.lock", "--json"]));
    assert_eq!(v["paths"][0]["global"], "Cargo.lock");
}

#[cfg(unix)]
#[test]
fn a_symlink_inside_the_repository_is_not_followed() {
    let r = two();
    let d = r.path();
    std::os::unix::fs::symlink("../src/a.rs", d.join("docs/link.md")).unwrap();
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "link"]);
    let o = vouch(d, &["which", "docs/link.md"]);
    let text = out(&o);
    assert_eq!(text, "docs/link.md: run docs (docs/*.md)\n", "{text}");
    let o = vouch(d, &["which", "./docs/../docs/link.md"]);
    assert_eq!(out(&o), text);

    // A link to a directory outside: a path through it is a repository path.
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("f.md"), "f").unwrap();
    std::os::unix::fs::symlink(outside.path(), d.join("docs/out")).unwrap();
    let o = vouch(d, &["which", "docs/out/f.md"]);
    assert_eq!(code(&o), 0, "{:?}", String::from_utf8_lossy(&o.stderr));
    // A path that climbs above the root is outside.
    let o = vouch(d, &["which", "../x"]);
    assert_eq!(code(&o), 2);
}

#[cfg(unix)]
#[test]
fn a_symlinked_run_folder_is_neither_listed_nor_read() {
    let r = repo(FAILING, &[("a.txt", "a")]);
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 1);
    let logs = d.join(".git/vouch/logs");
    let wt = std::fs::read_dir(&logs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("bad.log"), "SECRET_OUTSIDE\n").unwrap();
    std::fs::write(outside.path().join("done"), "").unwrap();
    std::os::unix::fs::symlink(outside.path(), wt.join("r-99990101T000000000-ffffff")).unwrap();
    let o = vouch(d, &["last"]);
    assert_eq!(code(&o), 0);
    assert!(!out(&o).contains("ffffff"), "{}", out(&o));
    let o = vouch(d, &["log", "bad"]);
    assert!(!out(&o).contains("SECRET_OUTSIDE"), "{}", out(&o));
    let o = vouch(d, &["log", "bad", "--run", "r-99990101T000000000-ffffff"]);
    assert_eq!(code(&o), 2);
    assert!(!out(&o).contains("SECRET_OUTSIDE"));
}

#[test]
fn last_shows_the_newer_of_two_runs_back_to_back() {
    let r = repo(FAILING, &[("a.txt", "a")]);
    let d = r.path();
    for round in 0..8 {
        assert_eq!(code(&vouch(d, &["run", "--all"])), 1);
        let first = out(&vouch(d, &["last"]));
        assert_eq!(code(&vouch(d, &["run", "--all"])), 1);
        let second = out(&vouch(d, &["last"]));
        let id = |t: &str| t.split_whitespace().nth(3).unwrap().to_string();
        assert!(
            id(&second) > id(&first),
            "round {round}: {first} / {second}"
        );
    }
}

#[test]
fn a_run_without_a_done_marker_is_in_progress() {
    let r = repo(FAILING, &[("a.txt", "a")]);
    let d = r.path();
    assert_eq!(code(&vouch(d, &["run"])), 1);
    let wt = std::fs::read_dir(d.join(".git/vouch/logs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let id = "r-99990101T000000000-aaaaaa";
    std::fs::create_dir(wt.join(id)).unwrap();
    let o = vouch(d, &["last"]);
    assert_eq!(code(&o), 0);
    let text = out(&o);
    assert!(!text.contains(id), "{text}");
    assert!(text.contains("1 run in progress"), "{text}");
    let o = vouch(d, &["log", "--run", id]);
    assert_eq!(code(&o), 2);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("in progress"),
        "{:?}",
        o.stderr
    );
}
