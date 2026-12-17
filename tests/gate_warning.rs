//! The gate-off warning, `gate` and `gate_reason`, and the version in the
//! marker line of a hook.

mod common;
use common::*;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn hook(d: &Path, name: &str) -> PathBuf {
    d.join(".git/hooks").join(name)
}

fn json_of(o: &std::process::Output) -> Value {
    serde_json::from_str(out(o).trim()).unwrap_or_else(|e| panic!("{e}: {}", out(o)))
}

/// `(exit, stderr, json)` of `vouch <args> --json` and the same without it:
/// the text run must warn alike and exit alike.
fn both(d: &Path, args: &[&str]) -> (i32, String, Value) {
    let text = vouch(d, args);
    let mut with_json = args.to_vec();
    with_json.push("--json");
    let j = vouch(d, &with_json);
    assert_eq!(code(&text), code(&j), "{} {}", err(&text), out(&j));
    (code(&j), err(&text), json_of(&j))
}

fn warning(reason: &str) -> String {
    format!("vouch: warning: gate off: {reason}\n")
}

/// The repository with hooks, one passing run recorded: `status` exits 0.
fn passed() -> tempfile::TempDir {
    let t = setup();
    let o = vouch(t.path(), &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    t
}

/// `status` of `d` warns with `reason`, has the fields and exits `exit`.
fn assert_off(d: &Path, reason: &str, exit: i32) {
    let (c, e, v) = both(d, &["status"]);
    assert_eq!(c, exit, "{e}");
    assert!(e.starts_with(&warning(reason)), "{reason}: {e}");
    assert_eq!(v["gate"], "off", "{v}");
    assert_eq!(v["gate_reason"], reason, "{v}");
}

fn rewrite(path: &Path, f: impl Fn(&str) -> String) {
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::write(path, f(&text)).unwrap();
}

#[test]
// Requirement: RF-AUD-5
fn gate_on_has_no_warning_and_a_null_reason() {
    let t = passed();
    let (c, e, v) = both(t.path(), &["status"]);
    assert_eq!(c, 0);
    assert!(!e.contains("gate off"), "{e}");
    assert_eq!(v["gate"], "on");
    assert!(v["gate_reason"].is_null());
    assert!(v.as_object().unwrap().contains_key("gate_reason"));
}

#[test]
// Requirement: RF-AUD-5
fn hooks_never_installed_warn_and_keep_the_exit_code() {
    let t = bare_start();
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    assert_off(d, "reference-transaction hook missing", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_deleted_hook_warns() {
    let t = passed();
    std::fs::remove_file(hook(t.path(), "pre-commit")).unwrap();
    assert_off(t.path(), "pre-commit hook missing", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_foreign_hook_warns() {
    let t = passed();
    std::fs::write(hook(t.path(), "pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
    assert_off(t.path(), "pre-commit hook foreign", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_relative_hooks_path_is_an_invalid_hooks_directory() {
    let t = passed();
    git(t.path(), &["config", "core.hooksPath", "rel/hooks"]);
    assert_off(t.path(), "hooks directory invalid", 0);
}

#[test]
// Requirement: RF-AUD-5
fn an_unreadable_hook_warns() {
    // Root reads a file of mode 000, so the premise does not hold.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = passed();
    let p = hook(t.path(), "pre-commit");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_off(t.path(), "pre-commit hook unreadable", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_hook_without_a_binary_warns() {
    let t = passed();
    std::fs::write(
        hook(t.path(), "pre-commit"),
        format!("#!/bin/sh\n# vouch-managed {VERSION}\nexit 0\n"),
    )
    .unwrap();
    assert_off(t.path(), "pre-commit hook names no binary", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_missing_pinned_binary_warns() {
    let t = passed();
    rewrite(&hook(t.path(), "reference-transaction"), |s| {
        let start = s.find("exec '").unwrap() + 6;
        let end = start + s[start..].find('\'').unwrap();
        format!("{}/nowhere/vouch{}", &s[..start], &s[end..])
    });
    assert_off(t.path(), "pinned vouch missing", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_hook_that_is_not_executable_warns() {
    let t = passed();
    let p = hook(t.path(), "pre-commit");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_off(t.path(), "pre-commit hook not executable", 0);
}

#[test]
// Requirement: RF-AUD-5
fn an_edited_hook_warns() {
    let t = passed();
    rewrite(&hook(t.path(), "pre-commit"), |s| format!("{s}# extra\n"));
    assert_off(t.path(), "pre-commit hook edited", 0);
}

#[test]
// Requirement: RF-AUD-5
fn the_first_problem_in_hook_order_is_the_reason() {
    let t = passed();
    std::fs::remove_file(hook(t.path(), "reference-transaction")).unwrap();
    rewrite(&hook(t.path(), "pre-commit"), |s| format!("{s}# extra\n"));
    git(t.path(), &["config", "vouch.branch", "nope"]);
    assert_off(t.path(), "reference-transaction hook missing", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_hook_is_checked_through_before_the_next_hook() {
    // The reference-transaction hook is edited, the pre-commit hook is gone:
    // the first hook's problem is named, though "missing" would come first if
    // the problems were ordered by kind across both hooks.
    let t = passed();
    rewrite(&hook(t.path(), "reference-transaction"), |s| {
        format!("{s}# extra\n")
    });
    std::fs::remove_file(hook(t.path(), "pre-commit")).unwrap();
    assert_off(t.path(), "reference-transaction hook edited", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_hook_problem_comes_before_a_branch_problem() {
    let t = passed();
    rewrite(&hook(t.path(), "pre-commit"), |s| format!("{s}# extra\n"));
    git(t.path(), &["config", "vouch.branch", "nope"]);
    let (_, e, v) = both(t.path(), &["status"]);
    assert!(e.starts_with(&warning("pre-commit hook edited")), "{e}");
    assert_eq!(v["gate_reason"], "pre-commit hook edited");
}

#[test]
// Requirement: RF-AUD-5
fn a_missing_protected_branch_warns() {
    let t = passed();
    git(t.path(), &["config", "vouch.branch", "nope"]);
    let o = vouch(t.path(), &["status"]);
    assert!(
        err(&o).starts_with(&warning("vouch.branch does not exist")),
        "{}",
        err(&o)
    );
    let v = json_of(&vouch(t.path(), &["status", "--json"]));
    assert_eq!(v["gate"], "off", "{v}");
    assert_eq!(v["gate_reason"], "vouch.branch does not exist");
}

#[test]
// Requirement: RF-AUD-5
fn a_protected_tip_without_a_config_warns() {
    let t = passed();
    let d = t.path();
    git(d, &["checkout", "-q", "--orphan", "bare"]);
    git(d, &["rm", "-rfq", "."]);
    write(d, "x.txt", "x");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "no config"]);
    git(d, &["config", "vouch.branch", "bare"]);
    git(d, &["checkout", "-q", "main"]);
    let o = vouch(d, &["status"]);
    assert!(
        err(&o).starts_with(&warning("no vouch.toml at the protected tip")),
        "{}",
        err(&o)
    );
    let v = json_of(&vouch(d, &["status", "--json"]));
    assert_eq!(v["gate"], "off", "{v}");
    assert_eq!(v["gate_reason"], "no vouch.toml at the protected tip");
}

#[test]
// Requirement: RF-AUD-5
fn an_unreadable_gate_branch_is_an_unreadable_config() {
    let t = passed();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "bad"]);
    write(
        d,
        "vouch.toml",
        &CONFIG.replacen("[gate]", "[gate]\nbranch = \"a b\"", 1),
    );
    git(d, &["commit", "-q", "-am", "bad branch"]);
    git(d, &["config", "vouch.branch", "bad"]);
    let o = vouch(d, &["status"]);
    assert!(
        err(&o).starts_with(&warning("vouch config unreadable")),
        "{}",
        err(&o)
    );
    let v = json_of(&vouch(d, &["status", "--json"]));
    assert_eq!(v["gate"], "off", "{v}");
    assert_eq!(v["gate_reason"], "vouch config unreadable");
}

#[test]
// Requirement: RF-AUD-5
fn a_broken_protected_config_is_an_unreadable_config() {
    let t = passed();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "bad"]);
    write(d, "vouch.toml", "this is [not toml");
    git(d, &["commit", "-q", "-am", "broken"]);
    git(d, &["config", "vouch.branch", "bad"]);
    let o = vouch(d, &["status"]);
    assert!(
        err(&o).starts_with(&warning("vouch config unreadable")),
        "{}",
        err(&o)
    );
}

#[test]
// Requirement: RF-AUD-5
fn a_branch_that_differs_from_the_config_warns() {
    let t = passed();
    let d = t.path();
    git(d, &["config", "vouch.branch", "other"]);
    git(d, &["branch", "other", "main"]);
    let (_, e, v) = both(d, &["status"]);
    assert!(
        e.starts_with(&warning("vouch.branch differs from [gate] branch")),
        "{e}"
    );
    assert_eq!(v["gate"], "off");
    assert_eq!(v["gate_reason"], "vouch.branch differs from [gate] branch");
}

#[test]
// Requirement: RF-AUD-5
fn status_since_warns_too() {
    let t = passed();
    let d = t.path();
    std::fs::remove_file(hook(d, "pre-commit")).unwrap();
    let base = git(d, &["rev-parse", "HEAD"]);
    let (_, e, v) = both(d, &["status", "main", "--since", &base]);
    assert!(e.starts_with(&warning("pre-commit hook missing")), "{e}");
    assert_eq!(v["gate"], "off");
    assert_eq!(v["gate_reason"], "pre-commit hook missing");
}

#[test]
// Requirement: RF-AUD-5
fn status_since_has_the_fields_when_the_gate_is_on() {
    let t = passed();
    let base = git(t.path(), &["rev-parse", "HEAD"]);
    let (_, e, v) = both(t.path(), &["status", "main", "--since", &base]);
    assert!(!e.contains("gate off"), "{e}");
    assert_eq!(v["gate"], "on");
    assert!(v["gate_reason"].is_null());
}

// ---- run ----

#[test]
// Requirement: RF-AUD-5
fn run_warns_first_when_vouch_branch_is_set() {
    let t = setup();
    let d = t.path();
    std::fs::remove_file(hook(d, "pre-commit")).unwrap();
    let (c, e, v) = both(d, &["run"]);
    assert_eq!(c, 0);
    assert!(e.starts_with(&warning("pre-commit hook missing")), "{e}");
    assert_eq!(v["gate"], "off");
    assert_eq!(v["gate_reason"], "pre-commit hook missing");
}

#[test]
// Requirement: RF-AUD-5
fn run_is_quiet_without_vouch_branch_but_has_the_fields() {
    let t = bare_start();
    let (c, e, v) = both(t.path(), &["run"]);
    assert_eq!(c, 0);
    assert!(!e.contains("gate off"), "{e}");
    assert_eq!(v["gate"], "off");
    assert_eq!(v["gate_reason"], "reference-transaction hook missing");
}

#[test]
// Requirement: RF-AUD-5
fn run_has_gate_on_and_a_null_reason() {
    let t = setup();
    let (c, e, v) = both(t.path(), &["run"]);
    assert_eq!(c, 0);
    assert!(!e.contains("gate off"), "{e}");
    assert_eq!(v["gate"], "on");
    assert!(v["gate_reason"].is_null());
    assert!(v.as_object().unwrap().contains_key("gate_reason"));
}

#[test]
// Requirement: RF-AUD-5
fn run_warning_is_not_switched_off_by_quiet_or_a_failing_run() {
    let t = setup();
    let d = t.path();
    std::fs::remove_file(hook(d, "reference-transaction")).unwrap();
    let o = vouch(d, &["run", "--quiet"]);
    assert!(
        err(&o).starts_with(&warning("reference-transaction hook missing")),
        "{}",
        err(&o)
    );
}

// ---- the version in the marker ----

fn set_marker(path: &Path, marker: &str) {
    rewrite(path, |s| {
        s.lines()
            .map(|l| {
                if l.starts_with("# vouch-managed") {
                    marker.to_string()
                } else {
                    l.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    });
}

#[test]
// Requirement: RF-AUD-5
fn install_writes_the_running_version_in_the_marker() {
    let t = setup();
    let text = std::fs::read_to_string(hook(t.path(), "pre-commit")).unwrap();
    assert!(
        text.starts_with(&format!("#!/bin/sh\n# vouch-managed {VERSION}\nexec '")),
        "{text}"
    );
    assert_eq!(code(&vouch(t.path(), &["hooks", "status"])), 0);
}

#[test]
// Requirement: RF-AUD-5
fn an_unedited_older_hook_is_a_problem_but_keeps_the_gate_on() {
    for marker in ["# vouch-managed", "# vouch-managed 0.1.0"] {
        let t = passed();
        let d = t.path();
        set_marker(&hook(d, "pre-commit"), marker);
        let h = vouch(d, &["hooks", "status"]);
        assert_eq!(code(&h), 1, "{marker}: {}", out(&h));
        assert!(!out(&h).contains("edited"), "{marker}: {}", out(&h));
        assert!(out(&h).contains("hooks install"), "{}", out(&h));
        assert_eq!(code(&vouch(d, &["doctor"])), 1, "{marker}");
        let (c, e, v) = both(d, &["status"]);
        assert_eq!(c, 0, "{marker}: {e}");
        assert!(!e.contains("warning: gate off"), "{marker}: {e}");
        assert!(
            e.contains("vouch: note: pre-commit hook is from vouch "),
            "{marker}: {e}"
        );
        assert!(e.contains("; run vouch hooks install"), "{e}");
        assert_eq!(v["gate"], "on", "{marker}");
        assert!(v["gate_reason"].is_null());
        // `hooks install` makes it current again.
        assert_eq!(code(&vouch(d, &["hooks", "install"])), 0);
        assert_eq!(code(&vouch(d, &["hooks", "status"])), 0);
    }
}

#[test]
// Requirement: RF-AUD-5
fn the_note_names_the_version_of_the_hook() {
    let t = passed();
    set_marker(&hook(t.path(), "pre-commit"), "# vouch-managed 0.1.0");
    let o = vouch(t.path(), &["status"]);
    assert!(
        err(&o).contains(
            "vouch: note: pre-commit hook is from vouch 0.1.0; run vouch hooks install\n"
        ),
        "{}",
        err(&o)
    );
}

#[test]
// Requirement: RF-AUD-5
fn run_prints_the_note_when_vouch_branch_is_set() {
    let t = setup();
    set_marker(&hook(t.path(), "pre-commit"), "# vouch-managed 0.1.0");
    let o = vouch(t.path(), &["run"]);
    assert!(
        err(&o).contains("vouch: note: pre-commit hook is from vouch 0.1.0"),
        "{}",
        err(&o)
    );
}

#[test]
// Requirement: RF-AUD-5
fn an_edited_older_hook_is_edited_and_the_gate_is_off() {
    for marker in ["# vouch-managed", "# vouch-managed 0.1.0"] {
        let t = passed();
        let d = t.path();
        let p = hook(d, "pre-commit");
        set_marker(&p, marker);
        rewrite(&p, |s| format!("{s}# extra\n"));
        let h = vouch(d, &["hooks", "status"]);
        assert_eq!(code(&h), 1);
        assert!(out(&h).contains("edited"), "{marker}: {}", out(&h));
        assert_off(d, "pre-commit hook edited", 0);
    }
}

#[test]
// Requirement: RF-AUD-5
fn an_unedited_newer_hook_is_a_problem_with_the_gate_on() {
    let t = passed();
    let d = t.path();
    set_marker(&hook(d, "pre-commit"), "# vouch-managed 99.0.0");
    let h = vouch(d, &["hooks", "status"]);
    assert_eq!(code(&h), 1, "{}", out(&h));
    assert!(out(&h).contains("upgrade vouch"), "{}", out(&h));
    assert!(!out(&h).contains("edited"), "{}", out(&h));
    assert_eq!(code(&vouch(d, &["doctor"])), 1);
    let (c, e, v) = both(d, &["status"]);
    assert_eq!(c, 0);
    assert!(!e.contains("warning: gate off"), "{e}");
    assert_eq!(v["gate"], "on");
    assert!(v["gate_reason"].is_null());
}

#[test]
// Requirement: RF-AUD-5
fn a_newer_hook_with_an_added_exit_is_edited_and_the_gate_is_off() {
    let t = passed();
    let d = t.path();
    let p = hook(d, "pre-commit");
    set_marker(&p, "# vouch-managed 99.0.0");
    rewrite(&p, |s| s.replacen("exec ", "exit 0\nexec ", 1));
    assert_off(d, "pre-commit hook edited", 0);
}

#[test]
// Requirement: RF-AUD-5
fn a_version_that_does_not_parse_is_edited() {
    for marker in [
        "# vouch-managed abc",
        "# vouch-managed 1.2",
        "# vouch-managed 1.2.3.4",
    ] {
        let t = passed();
        set_marker(&hook(t.path(), "pre-commit"), marker);
        assert_off(t.path(), "pre-commit hook edited", 0);
    }
}

#[test]
// Requirement: RF-AUD-5
fn a_marker_with_another_word_attached_is_foreign() {
    let t = passed();
    set_marker(&hook(t.path(), "pre-commit"), "# vouch-managed-by-someone");
    assert_off(t.path(), "pre-commit hook foreign", 0);
}

#[test]
// Requirement: RF-AUD-5
fn install_replaces_a_hook_of_another_version_but_not_a_foreign_one() {
    let t = passed();
    let d = t.path();
    set_marker(&hook(d, "pre-commit"), "# vouch-managed 99.0.0");
    assert_eq!(code(&vouch(d, &["hooks", "install"])), 0);
    let text = std::fs::read_to_string(hook(d, "pre-commit")).unwrap();
    assert!(
        text.contains(&format!("# vouch-managed {VERSION}\n")),
        "{text}"
    );
    std::fs::write(hook(d, "pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
    assert_eq!(code(&vouch(d, &["hooks", "install"])), 2);
}

#[test]
fn uninstall_removes_a_hook_of_another_version() {
    let t = passed();
    let d = t.path();
    set_marker(&hook(d, "pre-commit"), "# vouch-managed 0.1.0");
    assert_eq!(code(&vouch(d, &["hooks", "uninstall"])), 0);
    assert!(!hook(d, "pre-commit").exists());
}

#[test]
// Requirement: RF-AUD-5
fn an_older_hook_still_enforces_the_gate() {
    let t = passed();
    let d = t.path();
    set_marker(&hook(d, "pre-commit"), "# vouch-managed");
    // The marker alone does not stop the hook from running: a commit of a
    // protected-branch change with no pass is still refused.
    write(d, "src/a.txt", "changed");
    git(d, &["add", "."]);
    let o = git_try(d, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("vouch: refused: src/a.txt is not in [gate] direct_paths"),
        "{}",
        err(&o)
    );
}
