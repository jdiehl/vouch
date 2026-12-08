use assert_cmd::Command;
use std::path::Path;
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

fn repo() -> TempDir {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "--initial-branch=main"]);
    git(t.path(), &["config", "user.name", "Test"]);
    git(t.path(), &["config", "user.email", "test@example.com"]);
    std::fs::write(t.path().join("vouch.toml"), "[check.a]\nrun = \"true\"\n").unwrap();
    t
}

fn seed(repo: &TempDir, content: &str) {
    let dir = repo.path().join(".git/vouch");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("events.jsonl"), content).unwrap();
}

fn vouch() -> Command {
    Command::cargo_bin("vouch").unwrap()
}

fn ts_ago(secs: u64) -> String {
    // Seconds-resolution RFC 3339 time `secs` ago.
    let t = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - secs) as i64;
    let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

const OLD: &str = r#"{"v":1,"ts":"2020-12-08T10:15:00.123Z","kind":"run_start","wt":"abc123abc123","run":"r-1","cmd":"vouch run","source":"worktree","checks":["fmt","clippy"]}"#;
const END: &str = r#"{"v":1,"ts":"2020-12-08T10:15:05.000Z","kind":"run_end","wt":"abc123abc123","run":"r-1","verdict":"pass","exit":0,"secs":4.9}"#;

#[test]
fn missing_file_prints_nothing() {
    let r = repo();
    vouch()
        .args(["events", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

#[test]
fn skips_damaged_lines_and_prints_human_form() {
    let r = repo();
    let content = format!(
        "{OLD}\nnot json\n{{\"v\":2,\"ts\":\"2020-12-08T10:15:01.000Z\",\"kind\":\"x\"}}\n{END}\n{{\"v\":1,\"ts\":\"2020-12-08T11:00:00.000Z\",\"kind\":\"run_end\""
    );
    seed(&r, &content);
    vouch()
        .args(["events", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout(
            "2020-12-08T10:15:00.123Z run_start checks=fmt,clippy cmd=\"vouch run\" run=r-1 source=worktree wt=abc123abc123\n\
             2020-12-08T10:15:05.000Z run_end exit=0 run=r-1 secs=4.9 verdict=pass wt=abc123abc123\n",
        );
}

#[test]
fn json_prints_lines_unchanged() {
    let r = repo();
    seed(&r, &format!("{OLD}\ngarbage\n{END}\n"));
    vouch()
        .args(["events", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout(format!("{OLD}\n{END}\n"));
}

#[test]
fn since_rfc3339_and_duration() {
    let r = repo();
    let recent = format!(
        "{{\"v\":1,\"ts\":\"{}\",\"kind\":\"run_end\",\"wt\":\"w\",\"run\":\"r-2\",\"verdict\":\"pass\",\"exit\":0,\"secs\":1.0}}",
        ts_ago(600)
    );
    seed(&r, &format!("{OLD}\n{END}\n{recent}\n"));
    // RFC 3339: only the line after 10:15:03.
    vouch()
        .args([
            "events",
            "--json",
            "--since",
            "2020-12-08T10:15:03Z",
            "--dir",
        ])
        .arg(r.path())
        .assert()
        .success()
        .stdout(format!("{END}\n{recent}\n"));
    // A duration: only the recent line.
    for d in ["2h", "30m", "1d"] {
        vouch()
            .args(["events", "--json", "--since", d, "--dir"])
            .arg(r.path())
            .assert()
            .success()
            .stdout(format!("{recent}\n"));
    }
    vouch()
        .args(["events", "--json", "--since", "5m", "--dir"])
        .arg(r.path())
        .assert()
        .success()
        .stdout("");
}

#[test]
fn bad_since_is_a_usage_error() {
    let r = repo();
    vouch()
        .args(["events", "--since", "yesterday", "--json", "--dir"])
        .arg(r.path())
        .assert()
        .code(2)
        .stdout(predicates::str::contains("\"error\""));
}
