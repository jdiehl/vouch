use assert_cmd::Command;
use predicates::prelude::*;
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

fn repo(config: Option<&str>) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "--initial-branch=main"]);
    git(t.path(), &["config", "user.name", "Test"]);
    git(t.path(), &["config", "user.email", "test@example.com"]);
    if let Some(c) = config {
        std::fs::write(t.path().join("vouch.toml"), c).unwrap();
    }
    t
}

fn write(r: &TempDir, rel: &str, text: &str) {
    let p = r.path().join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn vouch() -> Command {
    Command::cargo_bin("vouch").unwrap()
}

const CFG: &str = r#"
[check.chk]
inputs = ["**/*.txt"]
on_file = "grep -q good {file} || { echo 'FAIL: not good'; exit 1; }"
"#;

#[test]
fn file_passes_and_fails_per_path_without_recording() {
    let r = repo(Some(CFG));
    write(&r, "a b.txt", "good\n");
    write(&r, "sub/bad.txt", "nope\n");
    vouch()
        .args(["file", "a b.txt", "--dir"])
        .arg(r.path())
        .current_dir(tempfile::tempdir().unwrap().path())
        .assert()
        .code(0)
        .stdout(
            predicate::str::is_match(r"^pass chk a b\.txt \d+\.\ds\nvouch file: pass\n$").unwrap(),
        );
    vouch()
        .args(["file", "a b.txt", "sub/bad.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout(predicate::str::is_match(
            r"(?s)^pass chk a b\.txt [\d.]+s\nfail chk sub/bad\.txt [\d.]+s\n    \| FAIL: not good\nvouch file: fail\n$",
        )
        .unwrap());
    assert!(
        !r.path().join(".git/vouch").exists(),
        "vouch file must not create the record directory"
    );
}

#[test]
fn file_paths_relative_to_dir_and_subdirectory() {
    let r = repo(Some(CFG));
    write(&r, "sub/x.txt", "good\n");
    // Relative to --dir, which is a subdirectory of the repository.
    vouch()
        .args(["file", "x.txt", "../sub/x.txt", "--dir"])
        .arg(r.path().join("sub"))
        .assert()
        .code(0)
        .stdout(predicate::str::contains("pass chk x.txt"))
        .stdout(predicate::str::contains("pass chk ../sub/x.txt"));
}

#[test]
fn file_without_a_check_is_a_pass() {
    let r = repo(Some(CFG));
    write(&r, "a.rs", "x");
    write(&r, "g.txt", "good");
    std::fs::create_dir(r.path().join("dir.txt")).unwrap();
    vouch()
        .args(["file", "a.rs", "missing.txt", "dir.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(
            "vouch file: no check for a.rs\n\
             vouch file: no check for missing.txt (deleted or missing)\n\
             vouch file: no check for dir.txt (a directory)\n",
        );
}

#[test]
fn file_path_outside_the_repository_exits_2() {
    let r = repo(Some(CFG));
    write(&r, "g.txt", "good");
    let outside = tempfile::NamedTempFile::new().unwrap();
    vouch()
        .arg("file")
        .arg(outside.path())
        .args(["--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("outside the repository"));
    vouch()
        .args(["file", "g.txt", "../elsewhere.txt", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stdout(predicate::str::contains("\"error\""));
}

#[test]
fn file_symlink_leaving_the_repository_exits_2() {
    let r = repo(Some(CFG));
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), r.path().join("link.txt")).unwrap();
    std::fs::write(r.path().join("real.txt"), "good").unwrap();
    std::os::unix::fs::symlink("real.txt", r.path().join("inside.txt")).unwrap();
    vouch()
        .args(["file", "link.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("outside the repository"));
    vouch()
        .args(["file", "inside.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(predicate::str::contains("pass chk inside.txt"));
}

#[test]
fn file_deleted_in_a_deleted_directory_through_a_symlink_is_missing() {
    let r = repo(Some(CFG));
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(r.path(), &link).unwrap();
    vouch()
        .arg("file")
        .arg(link.join("gone/deeper/x.txt"))
        .args(["--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(predicate::str::contains(
            "gone/deeper/x.txt (deleted or missing)",
        ));
    vouch()
        .args(["file", "gone/deeper/../deeper/y.txt", "--dir"])
        .arg(&link)
        .assert()
        .code(0)
        .stdout(predicate::str::contains("(deleted or missing)"));
}

#[test]
fn file_non_utf8_path_exits_2() {
    use std::os::unix::ffi::OsStrExt;
    let r = repo(Some(CFG));
    let bad = std::ffi::OsStr::from_bytes(b"bad\xff.txt");
    // Some file systems refuse such names, so the file is not created.
    vouch()
        .arg("file")
        .arg(bad)
        .args(["--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("not valid UTF-8"));
}

#[test]
fn file_matches_on_the_real_case_of_the_name() {
    let r = repo(Some(CFG));
    write(&r, "a.txt", "good");
    if !r.path().join("A.TXT").exists() {
        eprintln!("case-sensitive file system: nothing to test");
        return;
    }
    vouch()
        .args(["file", "A.TXT", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(predicate::str::contains("pass chk A.TXT"));
    // The glob is case-sensitive: a name that only differs in case from a
    // match must be judged by the spelling the directory holds.
    let cfg = r#"
[check.up]
inputs = ["*.TXT"]
on_file = "true {file}"
"#;
    let r2 = repo(Some(cfg));
    write(&r2, "b.txt", "x");
    vouch()
        .args(["file", "B.TXT", "--dir"])
        .arg(r2.path())
        .assert()
        .code(0)
        .stdout("vouch file: no check for B.TXT\n");
}

#[test]
fn file_pass_then_noisy_fail_shows_the_failure() {
    let cfg = r#"
[check.noisy]
inputs = ["*.txt"]
on_file = '''if grep -q good {file}; then exit 0; fi; i=0; while [ $i -lt 300 ]; do echo "FAIL line $i"; i=$((i+1)); done; exit 1'''
"#;
    let r = repo(Some(cfg));
    let mut args = vec!["file".to_string()];
    // Many passes first, so the lines cap is reached before the failure.
    for i in 0..60 {
        let n = format!("a-long-enough-file-name-for-the-cap-{i}.txt");
        write(&r, &n, "good");
        args.push(n);
    }
    write(&r, "zbad.txt", "nope");
    args.push("zbad.txt".to_string());
    let out = vouch()
        .args(&args)
        .arg("--dir")
        .arg(r.path())
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert!(text.len() < 12_000);
    assert!(text.contains("fail noisy zbad.txt"), "{text}");
    assert!(text.contains("    | FAIL line"), "{text}");
    assert!(text.contains("more results not shown"));
    let out = vouch()
        .args(&args)
        .args(["--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    assert!(out.len() < 12_000);
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let results = v["results"].as_array().unwrap();
    let bad = results.iter().find(|e| e["outcome"] == "fail").unwrap();
    assert_eq!(bad["path"], "zbad.txt");
    assert!(!bad["excerpt"].as_array().unwrap().is_empty());
    assert!(v["omitted"].as_u64().unwrap() > 0);
}

#[test]
fn go_starter_command_fails_on_a_syntax_error() {
    if std::process::Command::new("gofmt")
        .arg("-h")
        .output()
        .is_err()
    {
        eprintln!("gofmt is not on PATH: test skipped");
        return;
    }
    let r = repo(None);
    write(&r, "go.mod", "module x\n");
    write(&r, "good.go", "package x\n");
    write(&r, "ugly.go", "package   x\n");
    write(&r, "bad.go", "package x\nfunc (\n");
    vouch()
        .args(["init", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
    vouch()
        .args(["file", "good.go", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
    for f in ["ugly.go", "bad.go"] {
        vouch()
            .args(["file", f, "--dir"])
            .arg(r.path())
            .assert()
            .code(1)
            .stdout(predicate::str::contains("fail go-fmt"));
    }
}

#[test]
fn huge_output_still_yields_a_fail_line() {
    let cfg = r#"
[check.big]
inputs = ["*.txt"]
on_file = "yes FAIL | head -c 30000000; exit 1 # {file}"
"#;
    let r = repo(Some(cfg));
    write(&r, "a.txt", "x");
    vouch()
        .args(["file", "a.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout(predicate::str::contains("fail big a.txt"));
}

#[test]
fn file_json_has_results() {
    let r = repo(Some(CFG));
    write(&r, "bad.txt", "nope\n");
    write(&r, "a.rs", "x");
    let out = vouch()
        .args(["file", "bad.txt", "a.rs", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 1);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["command"], "file");
    assert_eq!(v["ok"], false);
    assert_eq!(v["message"], "vouch file: fail");
    assert_eq!(v["results"][0]["check"], "chk");
    assert_eq!(v["results"][0]["outcome"], "fail");
    assert_eq!(v["results"][0]["excerpt"][0], "FAIL: not good");
    assert!(v["results"][0]["note"].is_null());
    assert_eq!(v["results"][1]["outcome"], "no_check");
    assert!(v["results"][1]["check"].is_null());
}

#[test]
fn file_quiet_prints_only_the_verdict() {
    let r = repo(Some(CFG));
    write(&r, "bad.txt", "nope\n");
    vouch()
        .args(["file", "bad.txt", "--quiet", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout("vouch file: fail\n");
}

#[test]
fn file_timeout_kills_the_group() {
    let cfg = r#"
[check.slow]
inputs = ["*.txt"]
on_file = "sleep 900 & echo $! > pid.out; sleep 900 # {file}"
timeout = "1s"
"#;
    let r = repo(Some(cfg));
    write(&r, "a.txt", "x");
    let t = Instant::now();
    vouch()
        .args(["file", "a.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(1)
        .stdout(predicate::str::contains("fail slow a.txt"))
        .stdout(predicate::str::contains("timeout after 1s"));
    assert!(t.elapsed() < Duration::from_secs(15));
    let pid: i32 = std::fs::read_to_string(r.path().join("pid.out"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_dead(pid);
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_dead(pid: i32) {
    let start = Instant::now();
    while alive(pid) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "process {pid} still running");
}

#[test]
fn file_ctrl_c_kills_the_command() {
    let cfg = r#"
[check.slow]
inputs = ["*.txt"]
on_file = "sleep 900 & echo $! > pid.out; wait # {file}"
"#;
    let r = repo(Some(cfg));
    write(&r, "a.txt", "x");
    let child = std::process::Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["file", "a.txt", "--dir"])
        .arg(r.path())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pidfile = r.path().join("pid.out");
    let start = Instant::now();
    while std::fs::read_to_string(&pidfile).map_or(true, |s| s.trim().is_empty()) {
        assert!(start.elapsed() < Duration::from_secs(10), "never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: sends SIGINT to the child we started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("vouch file: fail: interrupted"));
    wait_dead(pid);
}

// Requirement: RF-OUT-1
#[test]
fn file_output_stays_under_12_kb_and_is_clean() {
    let cfg = r#"
[check.noisy]
inputs = ["*.txt"]
on_file = '''i=0; while [ $i -lt 400 ]; do printf 'FAIL \033[31mred\033[0m \001 line %s xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n' $i; i=$((i+1)); done; exit 1 # {file}'''
"#;
    let r = repo(Some(cfg));
    let mut args = vec!["file".to_string()];
    for i in 0..40 {
        let name = format!("file-number-{i}.txt");
        write(&r, &name, "x");
        args.push(name);
    }
    for json in [false, true] {
        let mut c = vouch();
        c.args(&args);
        if json {
            c.arg("--json");
        }
        let out = c
            .arg("--dir")
            .arg(r.path())
            .assert()
            .code(1)
            .get_output()
            .stdout
            .clone();
        assert!(out.len() < 12_000, "{} bytes", out.len());
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\u{1b}') && !text.contains('\u{1}'));
        assert!(text.contains("FAIL red"));
        // At most 60 excerpt lines per failure, at most 200 characters each.
        let mut excerpts: Vec<Vec<String>> = Vec::new();
        if json {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            for e in v["results"].as_array().unwrap() {
                excerpts.push(
                    e["excerpt"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|l| l.as_str().unwrap().to_string())
                        .collect(),
                );
            }
        } else {
            for l in text.lines() {
                match l.strip_prefix("    | ") {
                    Some(x) => excerpts.last_mut().unwrap().push(x.to_string()),
                    None => excerpts.push(Vec::new()),
                }
            }
        }
        let mut cut = false;
        for ex in &excerpts {
            assert!(ex.len() <= 60, "{} excerpt lines", ex.len());
            for l in ex {
                assert!(l.chars().count() <= 200, "{}", l.chars().count());
                cut |= l.ends_with('…');
            }
        }
        assert!(
            cut,
            "the generated lines must be longer than 200 characters"
        );
    }
}

#[test]
fn file_config_errors_exit_2() {
    let r = repo(Some("[check.x]\n"));
    write(&r, "a.txt", "x");
    vouch()
        .args(["file", "a.txt", "--dir"])
        .arg(r.path())
        .assert()
        .code(2);
}

#[test]
fn init_detects_the_stack_and_never_overwrites() {
    let r = repo(None);
    write(&r, "Cargo.toml", "[package]\nname = \"x\"\n");
    write(
        &r,
        "package.json",
        "{\"scripts\":{\"test\":\"x\",\"lint\":\"y\"}}",
    );
    write(&r, "pnpm-lock.yaml", "");
    vouch()
        .args(["init", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(predicate::str::starts_with("vouch: wrote "))
        .stdout(predicate::str::contains("detected Cargo, pnpm"));
    let text = std::fs::read_to_string(r.path().join("vouch.toml")).unwrap();
    assert!(text.contains("[check.rust-clippy]"));
    assert!(text.contains("run = \"pnpm run lint\""));
    assert!(text.contains("after = [\"js-lint\"]"));
    assert!(!text.contains("go-test"));
    // The written file is a valid config.
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
    // A second init keeps the file and exits 2.
    std::fs::write(r.path().join("vouch.toml"), "# mine\n").unwrap();
    vouch()
        .args(["init", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains("already exists"));
    assert_eq!(
        std::fs::read_to_string(r.path().join("vouch.toml")).unwrap(),
        "# mine\n"
    );
}

#[test]
fn init_json_and_unknown_stack() {
    let r = repo(None);
    let out = vouch()
        .args(["init", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .get_output()
        .stdout
        .clone();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["command"], "init");
    assert_eq!(v["ok"], true);
    assert!(v["message"].as_str().unwrap().contains("no stack detected"));
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
    // Failure in JSON mode is the generic error object.
    let again = vouch()
        .args(["init", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .get_output()
        .stdout
        .clone();
    let e: serde_json::Value = serde_json::from_slice(&again).unwrap();
    assert_eq!(e["error"]["exit"], 2);
}

#[test]
fn init_detects_go() {
    let r = repo(None);
    write(&r, "go.mod", "module x\n");
    vouch()
        .args(["init", "--dir"])
        .arg(r.path())
        .assert()
        .code(0)
        .stdout(predicate::str::contains("detected Go"));
    vouch()
        .args(["config", "check", "--dir"])
        .arg(r.path())
        .assert()
        .code(0);
}
