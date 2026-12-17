use std::path::Path;
use std::process::Output;

use serde_json::Value;

mod common;
use common::*;

/// A commit on the current branch with `src/a.txt` set to `text`; its checks
/// have passed when `passed`.
fn commit_text(d: &Path, text: &str, passed: bool) -> String {
    write(d, "src/a.txt", text);
    if passed {
        let o = vouch(d, &["run"]);
        assert_eq!(code(&o), 0, "{}", out(&o));
    }
    git(d, &["commit", "-q", "-am", text]);
    git(d, &["rev-parse", "HEAD"])
}

fn audit(d: &Path, rev: &str, base: &str) -> Output {
    vouch(d, &["status", rev, "--since", base])
}

fn audit_json(d: &Path, rev: &str, base: &str) -> (i32, Value) {
    let o = vouch(d, &["status", rev, "--since", base, "--json"]);
    let v = serde_json::from_str(out(&o).trim()).unwrap_or_else(|e| {
        panic!("not json ({e}): {}{}", out(&o), err(&o));
    });
    (code(&o), v)
}

fn short(id: &str) -> &str {
    &id[..7]
}

fn lines_starting<'a>(text: &'a str, word: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.starts_with(word)).collect()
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

// ---- the copy that skips the gate ----

fn branch_copy_is_audited(pack: bool, drop_check: bool) {
    let t = setup();
    let d = t.path();
    let old = main_at(d);
    git(d, &["checkout", "-q", "-b", "evil", "main"]);
    write(d, "src/a.txt", "evil");
    if drop_check {
        write(d, "vouch.toml", "[gate]\ndirect_paths = [\"docs/**\"]\n");
    }
    git(d, &["commit", "-q", "-am", "evil"]);
    let evil = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "-b", "other", "main"]);
    if pack {
        let o = git_try(d, &["pack-refs", "--all"]);
        assert!(o.status.success(), "{}", err(&o));
    }
    let o = git_try(d, &["branch", "-C", "evil", "main"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), evil);

    let o = audit(d, "main", &old);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        lines_starting(&text, "missing")
            .iter()
            .any(|l| l.contains(short(&evil))),
        "{text}"
    );
    assert!(text.contains("vouch status: fail"), "{text}");
    assert!(text.contains(short(&evil)), "{text}");
}

// Requirement: RF-AUD-1
#[test]
fn a_branch_copied_over_a_loose_main_is_audited() {
    branch_copy_is_audited(false, false);
}

// Requirement: RF-AUD-1
#[test]
fn a_branch_copied_over_a_packed_main_is_audited() {
    branch_copy_is_audited(true, false);
}

// Requirement: RF-AUD-1
#[test]
fn a_copied_commit_that_drops_the_failing_check_is_still_judged_by_its_parent() {
    branch_copy_is_audited(false, true);
    branch_copy_is_audited(true, true);
}

// ---- the range ----

// Requirement: RF-AUD-1
#[test]
fn a_passed_range_exits_0_and_prints_the_base() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let one = commit_text(d, "first", true);
    let two = commit_text(d, "second", true);
    let o = audit(d, "main", "HEAD~2");
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert_eq!(
        text.lines().next().unwrap(),
        format!("vouch: base: HEAD~2 -> {base}")
    );
    assert!(
        text.contains("vouch status: pass: 2 commits passed"),
        "{text}"
    );
    assert!(text.contains("(0 audited earlier)"), "{text}");
    // The text run kept both passes.
    let (c, v) = audit_json(d, "main", "HEAD~2");
    assert_eq!(c, 0);
    assert_eq!(v["since"], base);
    assert_eq!(v["ancestor"], true);
    assert_eq!(v["verdict"], "pass");
    assert_eq!(result_of(&v, &one), "audited");
    assert_eq!(result_of(&v, &two), "audited");
    // No hooks in this repository: the gate is off, and the fields say so.
    assert_eq!(v["gate"], "off");
    assert_eq!(v["gate_reason"], "reference-transaction hook missing");
    assert_eq!(v["audited_written"], 0);
    assert!(v["audit_note"].is_null());
    assert_eq!(v["commits"][0]["pass_may_be_pruned"], false);
}

// Requirement: RF-AUD-1
#[test]
fn an_empty_range_exits_0() {
    let t = bare_start();
    let d = t.path();
    let o = audit(d, "main", "main");
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains("vouch status: pass: 0 commits"),
        "{}",
        out(&o)
    );
    let (c, v) = audit_json(d, "main", "main");
    assert_eq!(c, 0);
    assert_eq!(v["commits"].as_array().unwrap().len(), 0);
}

// Requirement: RF-AUD-1
#[test]
fn an_unknown_ref_or_base_exits_2() {
    let t = bare_start();
    let d = t.path();
    let o = audit(d, "nowhere", "main");
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    let o = audit(d, "main", "nowhere");
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
}

// Requirement: RF-AUD-1
#[test]
fn a_base_that_is_not_an_ancestor_exits_1_with_ancestry() {
    let t = bare_start();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "side", "main"]);
    let side = commit_text(d, "side", true);
    git(d, &["checkout", "-q", "main"]);
    let main = commit_text(d, "main-two", true);
    let o = audit(d, "main", "side");
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains(&format!("vouch: base: side -> {side}")),
        "{text}"
    );
    assert_eq!(lines_starting(&text, "ancestry").len(), 1, "{text}");
    assert!(text.contains("is not an ancestor"), "{text}");
    let (c, v) = audit_json(d, "main", "side");
    assert_eq!(c, 1);
    assert_eq!(v["ancestor"], false);
    assert_eq!(v["commit"], main);
    assert_eq!(v["verdict"], "fail");
}

/// A merge commit on `main` after `old`, with a passed commit on each side.
fn merged(d: &Path) -> (String, String, String) {
    let old = main_at(d);
    git(d, &["checkout", "-q", "-b", "side", "main"]);
    write(d, "src/b.txt", "side");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "side"]);
    git(d, &["checkout", "-q", "main"]);
    let after = commit_text(d, "main-two", true);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    (old, after, merge)
}

// Requirement: RF-AUD-1
#[test]
fn a_merge_commit_in_the_range_exits_1_and_the_others_are_still_judged() {
    let t = bare_start();
    let d = t.path();
    let (old, after, merge) = merged(d);
    let o = audit(d, "main", &old);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    let merges = lines_starting(&text, "merge");
    assert_eq!(merges.len(), 1, "{text}");
    assert!(merges[0].contains(short(&merge)), "{text}");
    let (_, v) = audit_json(d, "main", &old);
    assert_eq!(result_of(&v, &merge), "merge");
    // The first audit kept the pass of the commit before the merge.
    assert_eq!(result_of(&v, &after), "audited");
}

// ---- budget ----

fn fifty_unpassed(d: &Path) -> String {
    let old = main_at(d);
    for i in 0..50 {
        commit_text(d, &format!("unpassed {i}"), false);
    }
    old
}

// Requirement: RF-AUD-1
#[test]
fn fifty_unpassed_commits_stay_under_12000_bytes() {
    let t = bare_start();
    let d = t.path();
    let old = fifty_unpassed(d);
    let o = audit(d, "main", &old);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(text.len() < 12_000, "{} bytes", text.len());
    let shown = lines_starting(&text, "missing").len();
    assert!(shown <= 20 && shown > 0, "{text}");
    assert!(
        text.contains(&format!("... {} more commits not passed", 50 - shown)),
        "{text}"
    );
    let verdict = text.lines().last().unwrap();
    assert!(
        verdict.starts_with("vouch status: fail: 50 of 50 commits not passed"),
        "{verdict}"
    );
    assert!(verdict.contains("and 45 more"), "{verdict}");
    // The "more" line stands before the causes sentence and the verdict.
    let more = text
        .lines()
        .position(|l| l.contains("more commits"))
        .unwrap();
    assert_eq!(more + 3, text.lines().count(), "{text}");
    assert!(
        text.lines()
            .nth(more + 1)
            .unwrap()
            .starts_with("vouch: a missing pass can have these causes"),
        "{text}"
    );
}

// Requirement: RF-AUD-1
#[test]
fn json_output_keeps_to_the_budget_and_counts_the_omitted() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    for i in 0..120 {
        commit_text(d, &format!("unpassed {i}"), false);
    }
    let o = vouch(d, &["status", "main", "--since", &old, "--json"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).len() <= 12_000 + 1, "{} bytes", out(&o).len());
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    let listed = v["commits"].as_array().unwrap().len();
    assert!(listed < 120);
    assert_eq!(v["omitted"], 120 - listed);
    // Nothing was dropped: no `omitted`.
    let (_, v) = audit_json(d, "main", "main~2");
    assert!(v.get("omitted").is_none(), "{v}");
}

// Requirement: RF-AUD-1
#[test]
fn long_non_ascii_names_and_config_errors_are_cut_on_a_character() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    let ascii = "n".repeat(400);
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[check.{ascii}]\nrun = \"true\"\ninputs = [\"src/**\"]\n"),
    );
    git(d, &["commit", "-q", "-am", "long ascii name"]);
    let name = "é".repeat(300);
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[check.\"{name}\"]\nrun = \"true\"\ninputs = [\"src/**\"]\n"),
    );
    git(d, &["commit", "-q", "-am", "long name"]);
    let long = git(d, &["rev-parse", "HEAD"]);
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}\n\"{}\" = [\n", "ü".repeat(400)),
    );
    git(d, &["commit", "-q", "-am", "broken"]);
    let o = audit(d, "main", &old);
    assert_eq!(code(&o), 1, "{}", err(&o));
    let text = String::from_utf8(o.stdout.clone()).expect("stdout is UTF-8");
    assert!(text.len() < 12_000);
    // Every line but the causes sentence and the verdict is cut to 200.
    for l in text.lines() {
        if !l.starts_with("vouch: a missing pass can have") {
            assert!(l.chars().count() <= 200, "{l}");
        }
    }
    let (_, v) = audit_json(d, "main", &old);
    assert_eq!(result_of(&v, &long), "error");
    assert_eq!(lines_starting(&text, "error").len(), 2, "{text}");
    // A long valid name in a `missing` line is cut like the error lines.
    let missing = lines_starting(&text, "missing");
    assert_eq!(missing.len(), 1, "{text}");
    assert_eq!(missing[0].chars().count(), 200, "{}", missing[0]);
    assert!(missing[0].ends_with('…'), "{}", missing[0]);
    assert!(
        lines_starting(&text, "error")
            .iter()
            .any(|l| l.chars().count() == 200),
        "{text}"
    );
    // The plain form too.
    let o = vouch(d, &["status", "HEAD~1"]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert!(!err(&o).contains("panicked"), "{}", err(&o));
    assert!(String::from_utf8(o.stderr.clone()).is_ok());
}

// ---- the changed-config list ----

const T_ONLY: &str = "[gate]\ndirect_paths = [\"docs/**\"]\n\
[check.t]\nrun = \"true\"\ninputs = [\"docs/**\", \"src/**\"]\n";

const WITH_U: &str = "[check.u]\nrun = \"true\"\ninputs = [\"src/**\"]\n";

fn weakening(old: &str, new: Option<&str>) -> (i32, Value, String) {
    let t = bare_start();
    let d = t.path();
    write(d, "vouch.toml", old);
    git(d, &["commit", "-q", "--allow-empty", "-am", "old config"]);
    let base = git(d, &["rev-parse", "HEAD"]);
    match new {
        Some(n) => write(d, "vouch.toml", n),
        None => std::fs::remove_file(d.join("vouch.toml")).unwrap(),
    }
    git(d, &["commit", "-q", "-am", "new config"]);
    let o = audit(d, "main", &base);
    let (c, v) = audit_json(d, "main", &base);
    (c, v, out(&o))
}

fn assert_weakened(old: &str, new: Option<&str>, check: Option<&str>, change: &str, text: &str) {
    let (_, v, plain) = weakening(old, new);
    let list = v["weakened"].as_array().unwrap();
    let hit = list
        .iter()
        .any(|w| w["change"] == change && w["check"] == check.map_or(Value::Null, Value::from));
    assert!(hit, "{change}: {v}");
    assert!(plain.contains(text), "{text}: {plain}");
    assert!(
        plain.contains("config changed in"),
        "no warning block: {plain}"
    );
}

// Requirement: RF-AUD-2
#[test]
fn every_change_word_is_listed() {
    let two = format!("{T_ONLY}{WITH_U}");
    let with_t = |extra: &str| {
        format!("{CONFIG_HEAD}[check.t]\nrun = \"true\"\ninputs = [\"docs/**\", \"src/**\"]\n{extra}{WITH_U}")
    };
    const CONFIG_HEAD: &str = "[gate]\ndirect_paths = [\"docs/**\"]\n";
    assert_weakened(&two, Some(T_ONLY), Some("u"), "removed", "removed u");
    assert_weakened(
        T_ONLY,
        Some(&T_ONLY.replace("\"true\"", "\"false\"")),
        Some("t"),
        "definition",
        "definition changed t",
    );
    assert_weakened(
        T_ONLY,
        Some(&T_ONLY.replace(
            "inputs = [\"docs/**\", \"src/**\"]",
            "inputs = [\"docs/**\"]",
        )),
        Some("t"),
        "definition",
        "definition changed t",
    );
    assert_weakened(
        &two,
        Some(&with_t("manual = true\n")),
        Some("t"),
        "manual",
        "made manual t",
    );
    assert_weakened(
        &two,
        Some(&with_t("covers = [\"u\"]\n")),
        Some("t"),
        "coverage",
        "coverage changed t",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("[global]\ninputs = [\"x\"]\n{T_ONLY}")),
        None,
        "global",
        "global inputs changed",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("[env]\nFOO = true\n{T_ONLY}")),
        None,
        "env",
        "env changed",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("[versions]\ngo = \"go version\"\n{T_ONLY}")),
        None,
        "versions",
        "versions changed",
    );
    assert_weakened(
        T_ONLY,
        Some(&T_ONLY.replace("direct_paths = [\"docs/**\"]", "direct_paths = []")),
        None,
        "gate",
        "gate changed",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!(
            "[gate]\nbranch = \"trunk\"\ndirect_paths = [\"docs/**\"]\n{}",
            &T_ONLY[T_ONLY.find("[check").unwrap()..]
        )),
        None,
        "gate",
        "gate changed",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("{T_ONLY}retries = 2\n")),
        Some("t"),
        "retries",
        "retries changed t",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("{T_ONLY}require = \"true\"\n")),
        Some("t"),
        "require",
        "require changed t",
    );
    assert_weakened(
        T_ONLY,
        Some(&format!("{T_ONLY}timeout = \"5m\"\n")),
        Some("t"),
        "timeout",
        "timeout changed t",
    );
    assert_weakened(T_ONLY, None, None, "config_deleted", "config deleted");
}

// Requirement: RF-AUD-2
#[test]
fn a_changed_config_does_not_change_the_exit_code() {
    // The commit itself is passed under its own config and its parent's.
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    write(d, "vouch.toml", &format!("{CONFIG}[env]\nFOO = true\n"));
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "env"]);
    let (c, v) = audit_json(d, "main", &base);
    let text = out(&audit(d, "main", &base));
    assert!(text.contains("config changed in"), "{text}");
    assert_eq!(v["weakened"][0]["change"], "env");
    assert_eq!(c, 0, "{v}");
    assert_eq!(v["verdict"], "pass", "{v}");
}

// Requirement: RF-AUD-2
#[test]
fn an_added_check_is_listed_only_when_it_covers_another() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[check.x]\nrun = \"true\"\ncovers = [\"t\"]\n"),
    );
    git(d, &["commit", "-q", "-am", "x covers t"]);
    let add_covering = git(d, &["rev-parse", "HEAD"]);
    let (_, v) = audit_json(d, "main", &base);
    let list = v["weakened"].as_array().unwrap();
    assert!(
        list.iter()
            .any(|w| w["commit"] == add_covering && w["check"] == "x" && w["change"] == "coverage"),
        "{v}"
    );
    let text = out(&audit(d, "main", &base));
    assert!(text.contains("coverage changed x"), "{text}");
    // An added check without `covers` only tightens: not listed.
    write(
        d,
        "vouch.toml",
        &format!(
            "{CONFIG}[check.x]\nrun = \"true\"\ncovers = [\"t\"]\n[check.y]\nrun = \"true\"\n"
        ),
    );
    git(d, &["commit", "-q", "-am", "y added"]);
    let (_, v) = audit_json(d, "main", &add_covering);
    assert_eq!(v["weakened"], serde_json::json!([]), "{v}");
}

// Requirement: RF-AUD-2
#[test]
fn a_merge_commit_is_compared_with_its_first_parent() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    git(d, &["checkout", "-q", "-b", "side", "main"]);
    write(d, "vouch.toml", &format!("{CONFIG}[env]\nFOO = true\n"));
    git(d, &["commit", "-q", "-am", "side env"]);
    git(d, &["checkout", "-q", "main"]);
    commit_text(d, "main-two", false);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    let (_, v) = audit_json(d, "main", &old);
    let hits: Vec<_> = v["weakened"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["commit"] == merge)
        .collect();
    assert_eq!(hits.len(), 1, "{v}");
    assert_eq!(hits[0]["change"], "env");
}

// ---- forgeries ----

/// Three commits on `feat` over main: B unpassed, C and D passed. Returns
/// (main before, B, C, D); the repository is on `main`.
fn hidden_middle(d: &Path) -> (String, String, String, String) {
    let before = main_at(d);
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    let b = commit_text(d, "two", false);
    let c = commit_text(d, "three", true);
    let tip = commit_text(d, "four", true);
    git(d, &["checkout", "-q", "main"]);
    (before, b, c, tip)
}

fn assert_names(d: &Path, rev: &str, base: &str, hidden: &str) {
    let o = vouch(d, &["status", rev, "--since", base]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        lines_starting(&text, "missing")
            .iter()
            .any(|l| l.contains(short(hidden))),
        "{text}"
    );
    assert!(!err(&o).contains("deprecated"), "{}", err(&o));
}

// Requirement: RF-AUD-1
#[test]
fn a_graft_cannot_hide_an_unpassed_commit_from_the_audit() {
    let t = setup();
    let d = t.path();
    let (before, b, c, _) = hidden_middle(d);
    std::fs::write(d.join(".git/info/grafts"), format!("{c} {before}\n")).unwrap();
    assert_names(d, "feat", &before, &b);
}

// Requirement: RF-AUD-1
#[test]
fn a_graft_cannot_make_a_non_ancestor_look_like_one_to_the_audit() {
    let t = setup();
    let d = t.path();
    let first = branch_commit(d, "x", "x-side", true);
    git(d, &["merge", "-q", "--ff-only", "x"]);
    git(d, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    let side = commit_text(d, "side", true);
    git(d, &["checkout", "-q", "main"]);
    std::fs::write(d.join(".git/info/grafts"), format!("{side} {first}\n")).unwrap();
    assert!(git_try(d, &["merge-base", "--is-ancestor", &first, &side])
        .status
        .success());
    let o = audit(d, &side, &first);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert_eq!(lines_starting(&out(&o), "ancestry").len(), 1, "{}", out(&o));
    assert!(!err(&o).contains("deprecated"), "{}", err(&o));
}

fn patch_commit_graph(d: &Path, child: &str, parent: &str) {
    let path = d.join(".git/objects/info/commit-graph");
    let mut b = std::fs::read(&path).unwrap();
    let chunks = b[6] as usize;
    let offset_of = |id: &[u8; 4]| -> usize {
        (0..chunks)
            .find(|i| &b[8 + 12 * i..12 + 12 * i] == id)
            .map(|i| u64::from_be_bytes(b[12 + 12 * i..20 + 12 * i].try_into().unwrap()) as usize)
            .unwrap()
    };
    let (oidf, oidl, cdat) = (offset_of(b"OIDF"), offset_of(b"OIDL"), offset_of(b"CDAT"));
    let count = u32::from_be_bytes(b[oidf + 255 * 4..oidf + 256 * 4].try_into().unwrap()) as usize;
    let position = |hex: &str| -> usize {
        (0..count)
            .find(|i| {
                b[oidl + 20 * i..oidl + 20 * i + 20]
                    .iter()
                    .map(|x| format!("{x:02x}"))
                    .collect::<String>()
                    == hex
            })
            .unwrap()
    };
    let at = cdat + position(child) * 36 + 20;
    let new = (position(parent) as u32).to_be_bytes();
    b[at..at + 4].copy_from_slice(&new);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(path, b).unwrap();
}

// Requirement: RF-AUD-1
#[test]
fn a_forged_commit_graph_cannot_hide_an_unpassed_commit_from_the_audit() {
    let t = setup();
    let d = t.path();
    let (before, b, c, _) = hidden_middle(d);
    git(d, &["commit-graph", "write", "--reachable"]);
    patch_commit_graph(d, &c, &before);
    let range = git(d, &["rev-list", &format!("{before}..feat")]);
    assert!(
        !range.contains(&b),
        "the forgery does not work on plain git"
    );
    assert_names(d, "feat", &before, &b);
}

// Requirement: RF-AUD-1
#[test]
fn a_shallow_file_cannot_hide_a_commit_from_the_audit() {
    let t = setup();
    let d = t.path();
    let (before, _, c, _) = hidden_middle(d);
    std::fs::write(d.join(".git/shallow"), format!("{c}\n")).unwrap();
    let o = audit(d, "feat", &before);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    // The cut hides the base from the range: it is no ancestor any more.
    assert_eq!(lines_starting(&out(&o), "ancestry").len(), 1, "{}", out(&o));
    assert!(
        lines_starting(&out(&o), "missing").is_empty(),
        "{}",
        out(&o)
    );

    // A merged side branch cut off: the merge commit is still seen.
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    git(d, &["checkout", "-q", "-b", "side", "main"]);
    write(d, "src/b.txt", "side");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "unpassed side"]);
    let side = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "-b", "feature", "main"]);
    write(d, "src/c.txt", "feature");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "feature"]);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let merge = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    std::fs::write(d.join(".git/shallow"), format!("{side}\n")).unwrap();
    let o = audit(d, "feature", &before);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(
        lines_starting(&out(&o), "merge")
            .iter()
            .any(|l| l.contains(short(&merge))),
        "{}",
        out(&o)
    );
}

// ---- names ----

// Requirement: RF-CLI-3
#[test]
fn a_tag_named_like_the_branch_does_not_hide_the_branch_in_the_audit() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    git(d, &["tag", "main", "HEAD"]);
    let tip = commit_text(d, "first", false);
    let o = audit(d, "main", "main");
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = audit(d, "main", &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains(short(&tip)), "{}", out(&o));
}

// ---- landing two commits together ----

/// The pair of commits of the two landing tests: the first adds the check `u`
/// and runs it, the second drops `u` again and changes a file. Both are made
/// on the current branch, after `vouch run`.
fn add_u(d: &Path) -> String {
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[check.u]\nrun = \"true\"\ninputs = [\"src/**\"]\n"),
    );
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "add u"]);
    git(d, &["rev-parse", "HEAD"])
}

fn drop_u(d: &Path) -> String {
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "second");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "drop u"]);
    git(d, &["rev-parse", "HEAD"])
}

fn fast_forward_main(d: &Path, branch: &str) {
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["merge", "-q", "--ff-only", branch]);
    assert!(o.status.success(), "{}", err(&o));
}

// Requirement: RF-AUD-2
#[test]
fn a_red_landing_is_missing_on_the_commit_that_drops_a_check_its_parent_requires() {
    let t = setup();
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let base = main_at(d);
    // The gate judges every commit of the update by the config main had
    // before, so it accepts both together; the audit judges the second by the
    // config of its parent, which still requires u.
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    let first = add_u(d);
    let second = drop_u(d);
    fast_forward_main(d, "feat");
    assert_eq!(main_at(d), second);
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &first), "pass", "{v}");
    assert_eq!(result_of(&v, &second), "missing", "{v}");
    let weak: Vec<_> = v["weakened"].as_array().unwrap().iter().collect();
    assert!(
        weak.iter()
            .any(|w| w["change"] == "removed" && w["check"] == "u"),
        "{v}"
    );
}

// Requirement: RF-AUD-1
#[test]
fn the_same_two_commits_landed_one_at_a_time_pass_the_audit() {
    let t = setup();
    let d = t.path();
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    let base = main_at(d);
    // The commits of the red landing, each on a branch of its own made from
    // the main of the time.
    git(d, &["checkout", "-q", "-b", "one", "main"]);
    let first = add_u(d);
    fast_forward_main(d, "one");
    git(d, &["checkout", "-q", "-b", "two", "main"]);
    let second = drop_u(d);
    fast_forward_main(d, "two");
    assert_eq!(main_at(d), second);
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 0, "{v}");
    assert_eq!(v["verdict"], "pass", "{v}");
    assert_eq!(result_of(&v, &first), "pass", "{v}");
    assert_eq!(result_of(&v, &second), "pass", "{v}");
}

// ---- other violations ----

// Requirement: RF-AUD-1
#[test]
fn each_bad_commit_gets_its_own_line_and_the_others_are_still_judged() {
    let t = bare_start();
    let d = t.path();
    let base = main_at(d);
    let good = commit_text(d, "good", true);
    write(d, "vouch.toml", "this is = not [ valid\n");
    git(d, &["commit", "-q", "-am", "invalid"]);
    let invalid = git(d, &["rev-parse", "HEAD"]);
    // No vouch.toml in the commit nor in its parent: needs two commits.
    git(d, &["rm", "-q", "vouch.toml"]);
    git(d, &["commit", "-q", "-m", "no config"]);
    let none = git(d, &["rev-parse", "HEAD"]);
    git(d, &["commit", "-q", "--allow-empty", "-m", "still none"]);
    let still = git(d, &["rev-parse", "HEAD"]);
    let o = audit(d, "main", &base);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let (_, v) = audit_json(d, "main", &base);
    assert_eq!(result_of(&v, &good), "audited");
    assert_eq!(result_of(&v, &invalid), "error");
    assert_eq!(result_of(&v, &none), "error");
    assert_eq!(result_of(&v, &still), "error");
    let text = out(&o);
    assert_eq!(lines_starting(&text, "error").len(), 3, "{text}");
}

// Requirement: RF-AUD-2
#[test]
fn a_root_commit_is_judged_by_its_own_config() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    // An unrelated history merged in; its root commit has no parent.
    git(d, &["checkout", "-q", "--orphan", "other"]);
    git(d, &["rm", "-rfq", "."]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/z.txt", "root");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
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
    let (c, v) = audit_json(d, "main", &old);
    assert_eq!(c, 1);
    assert_eq!(result_of(&v, &root), "pass");
    assert_eq!(result_of(&v, &git(d, &["rev-parse", "HEAD"])), "merge");
}

// ---- sha256 ----

// Requirement: RF-AUD-1
#[test]
fn a_sha256_repository_is_audited() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let o = git_try(
        d,
        &[
            "init",
            "-q",
            "--initial-branch=main",
            "--object-format=sha256",
        ],
    );
    if !o.status.success() {
        eprintln!("git cannot make a sha256 repository here");
        return;
    }
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let base = git(d, &["rev-parse", "HEAD"]);
    assert_eq!(base.len(), 64);
    let good = commit_text(d, "two", true);
    let bad = commit_text(d, "three", false);
    let (c, v) = audit_json(d, "main", &base);
    assert_eq!(c, 1, "{v}");
    assert_eq!(v["since"], base);
    assert_eq!(result_of(&v, &good), "pass");
    assert_eq!(result_of(&v, &bad), "missing");
}

// ---- ref names and the plain form ----

// Requirement: RF-CLI-3
#[test]
fn a_broken_branch_beside_a_tag_of_its_name_is_exit_2() {
    let t = bare_start();
    let d = t.path();
    git(d, &["tag", "feat", "HEAD"]);
    let linked = tempfile::tempdir().unwrap();
    let wt = linked.path().join("wt");
    git(
        d,
        &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()],
    );
    for content in [
        format!("{}\n", "a".repeat(40)),
        "garbage\n".to_string(),
        String::new(),
        "ref: refs/heads/nothing\n".to_string(),
        format!("{}\n", "0".repeat(40)),
    ] {
        std::fs::write(d.join(".git/refs/heads/feat"), &content).unwrap();
        for dir in [d, wt.as_path()] {
            for args in [
                vec!["status", "feat"],
                vec!["status", "feat", "--since", "main"],
                vec!["status", "main", "--since", "feat"],
            ] {
                let o = vouch(dir, &args);
                assert_eq!(
                    code(&o),
                    2,
                    "{content:?} {args:?} in {}: {}{}",
                    dir.display(),
                    out(&o),
                    err(&o)
                );
            }
        }
    }
    // A directory at the place of the branch is a branch like `feat/x`, not
    // a broken `feat`: the tag is found.
    std::fs::remove_file(d.join(".git/refs/heads/feat")).unwrap();
    git(d, &["branch", "feat/x", "main"]);
    let o = vouch(d, &["status", "feat", "--since", "main"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

// Requirement: RF-CLI-3
#[test]
fn a_symbolic_pseudo_ref_beside_a_branch_of_its_name_is_exit_2() {
    let t = bare_start();
    let d = t.path();
    let head = git(d, &["rev-parse", "HEAD"]);
    git(d, &["update-ref", "refs/heads/ORIG_HEAD", &head]);
    git(d, &["symbolic-ref", "ORIG_HEAD", "refs/heads/main"]);
    let o = vouch(d, &["status", "ORIG_HEAD"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
}

// Requirement: RF-OUT-1
#[test]
fn plain_status_prints_at_most_20_missing_lines() {
    let t = bare_start();
    let d = t.path();
    let mut cfg = String::from("[gate]\ndirect_paths = [\"docs/**\"]\n");
    for i in 0..30 {
        cfg.push_str(&format!(
            "[check.c{i:02}]\nrun = \"true\"\ninputs = [\"src/**\"]\n"
        ));
    }
    write(d, "vouch.toml", &cfg);
    git(d, &["commit", "-q", "-am", "many"]);
    let o = vouch(d, &["status"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert_eq!(lines_starting(&text, "missing").len(), 20, "{text}");
    assert!(text.contains("... 10 more entries"), "{text}");
    let verdict = text.lines().last().unwrap();
    assert!(verdict.contains("and 25 more"), "{verdict}");
    assert!(text.len() < 12_000);
}

fn many_checks(n: usize) -> String {
    let mut cfg = String::from("[gate]\ndirect_paths = [\"docs/**\"]\n");
    for i in 0..n {
        cfg.push_str(&format!(
            "[check.c{i:04}]\nrun = \"true\"\ninputs = [\"src/**\"]\n"
        ));
    }
    cfg
}

// Requirement: RF-OUT-1
#[test]
fn one_commit_with_a_very_long_missing_list_is_still_named_in_json() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    write(d, "vouch.toml", &many_checks(2000));
    git(d, &["commit", "-q", "-am", "many"]);
    let tip = git(d, &["rev-parse", "HEAD"]);
    let o = vouch(d, &["status", "main", "--since", &old, "--json"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).len() <= 12_000 + 1, "{} bytes", out(&o).len());
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(result_of(&v, &tip), "missing", "{v}");
    let c = &v["commits"][0];
    let listed = c["missing"].as_array().unwrap().len();
    assert!(listed > 0 && listed < 2001);
    assert_eq!(c["missing_omitted"], 2001 - listed, "{c}");
}

// Requirement: RF-OUT-1
#[test]
fn three_commits_with_150_missing_checks_each_are_all_named_in_json() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    write(d, "vouch.toml", &many_checks(150));
    git(d, &["commit", "-q", "-am", "many"]);
    let a = git(d, &["rev-parse", "HEAD"]);
    let b = commit_text(d, "two", false);
    let c = commit_text(d, "three", false);
    let o = vouch(d, &["status", "main", "--since", &old, "--json"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).len() <= 12_000 + 1, "{} bytes", out(&o).len());
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    for id in [&a, &b, &c] {
        assert_eq!(result_of(&v, id), "missing", "{v}");
    }
    for entry in v["commits"].as_array().unwrap() {
        let listed = entry["missing"].as_array().unwrap().len() as u64;
        let all = if entry["commit"] == a { 151 } else { 150 };
        assert_eq!(entry["missing_omitted"].as_u64().unwrap() + listed, all);
    }
    assert!(v.get("omitted").is_none(), "{v}");
}

// Requirement: RF-OUT-1
#[test]
fn a_very_long_ref_or_base_is_cut_wherever_it_is_echoed() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    commit_text(d, "uno", false);
    let long = format!("main{}", "~0".repeat(8000));
    let o = vouch(d, &["status", "main", "--since", &long]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).len() < 600, "{} bytes", out(&o).len());
    let o = vouch(d, &["status", &long, "--since", &old, "--json"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert!(v["ref"].as_str().unwrap().chars().count() <= 80, "{v}");
    let o = vouch(d, &["status", &long, "--json"]);
    let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert!(v["ref"].as_str().unwrap().chars().count() <= 80, "{v}");
    for name in [
        format!("nosuch{}", "x".repeat(8000)),
        format!("{}~1", "y".repeat(8000)),
    ] {
        for args in [
            vec!["status", name.as_str()],
            vec!["status", "main", "--since", name.as_str()],
        ] {
            let o = vouch(d, &args);
            assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
            assert!(err(&o).len() < 600, "{} bytes", err(&o).len());
        }
    }
}

// Requirement: RF-CLI-1
#[test]
fn config_cannot_be_combined_with_since() {
    let t = bare_start();
    let d = t.path();
    let o = vouch(
        d,
        &[
            "status",
            "main",
            "--since",
            "main",
            "--config",
            "vouch.toml",
        ],
    );
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("--config"), "{}", err(&o));
    assert!(err(&o).contains("--since"), "{}", err(&o));
}

// Requirement: RF-REC-3
#[test]
fn versions_commands_run_once_for_the_whole_audit() {
    let t = bare_start();
    let d = t.path();
    let counter = tempfile::tempdir().unwrap();
    let file = counter.path().join("calls");
    let cfg = format!(
        "[versions]\nv = \"echo x >> {}; echo 1\"\n{CONFIG}",
        file.display()
    );
    write(d, "vouch.toml", &cfg);
    git(d, &["commit", "-q", "-am", "versions"]);
    let old = main_at(d);
    for i in 0..10 {
        commit_text(d, &format!("unpassed {i}"), false);
    }
    let (c, v) = audit_json(d, "main", &old);
    assert_eq!(c, 1, "{v}");
    assert_eq!(v["commits"].as_array().unwrap().len(), 10);
    let calls = std::fs::read_to_string(&file).unwrap().lines().count();
    assert_eq!(calls, 1, "the command ran {calls} times");

    // A failing command gives the same verdicts as it does without the cache.
    let bad = tempfile::tempdir().unwrap();
    let d = bad.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "user.name", "t"]);
    git(d, &["config", "user.email", "t@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    write(
        d,
        "vouch.toml",
        &format!("[versions]\nv = \"echo no; exit 3\"\n{CONFIG}"),
    );
    write(d, "src/a.txt", "zero");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let old = git(d, &["rev-parse", "HEAD"]);
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let good = commit_text(d, "one", true);
    let unpassed = commit_text(d, "two", false);
    let (c, v) = audit_json(d, "main", &old);
    assert_eq!(c, 1, "{v}");
    assert_eq!(result_of(&v, &good), "pass", "{v}");
    assert_eq!(result_of(&v, &unpassed), "missing", "{v}");
    // Every commit object carries the count of the entries left out.
    for entry in v["commits"].as_array().unwrap() {
        assert!(entry["missing_omitted"].is_u64(), "{entry}");
    }
}

// Requirement: RF-AUD-1
#[test]
fn the_config_of_a_commit_is_read_once_per_audit() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    for i in 0..6 {
        commit_text(d, &format!("unpassed {i}"), false);
    }
    // A git on the PATH that logs its arguments before it runs the real one.
    let real = std::env::var("PATH")
        .unwrap()
        .split(':')
        .map(|p| Path::new(p).join("git"))
        .find(|p| p.is_file())
        .expect("git on the PATH");
    let bin = tempfile::tempdir().unwrap();
    let log = bin.path().join("calls");
    let script = bin.path().join("git");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
            log.display(),
            real.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap()
    );
    let o = std::process::Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(["status", "main", "--since", &old, "--json"])
        .arg("--dir")
        .arg(d)
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let calls = std::fs::read_to_string(&log).unwrap();
    let mut shows: Vec<&str> = calls
        .lines()
        .filter(|l| l.contains(" show ") && l.ends_with(":vouch.toml"))
        .map(|l| l.rsplit(' ').next().unwrap())
        .collect();
    // Six commits and the base, which is the parent of the first.
    assert_eq!(shows.len(), 7, "{calls}");
    shows.sort_unstable();
    shows.dedup();
    assert_eq!(shows.len(), 7, "{calls}");
}

/// A repository of 40 commits whose `vouch.toml` has one key that the parser
/// rejects; `key` is that key. Returns the base and the commits.
fn forty_broken(key: &str) -> (tempfile::TempDir, String, Vec<String>) {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    let mut ids = Vec::new();
    for i in 0..40 {
        write(d, "vouch.toml", &format!("{CONFIG}\"{key}{i}\" = 1\n"));
        git(d, &["commit", "-q", "-am", &format!("broken {i}")]);
        ids.push(git(d, &["rev-parse", "HEAD"]));
    }
    (t, old, ids)
}

// Requirement: RF-OUT-1
#[test]
fn forty_commits_with_a_long_config_error_are_all_named_in_json() {
    for key in ["k".repeat(400), "a\\\"".repeat(150), "😀".repeat(300)] {
        let (t, old, ids) = forty_broken(&key);
        let o = vouch(t.path(), &["status", "main", "--since", &old, "--json"]);
        assert_eq!(code(&o), 1, "{}", err(&o));
        assert!(out(&o).len() <= 12_000 + 1, "{} bytes", out(&o).len());
        let v: Value = serde_json::from_str(out(&o).trim()).unwrap();
        for id in &ids {
            assert_eq!(result_of(&v, id), "error", "{id} for {key}");
        }
        assert!(v.get("omitted").is_none(), "{key}: {v}");
    }
}

// Requirement: RF-OUT-1
#[test]
fn a_removed_check_with_a_very_long_name_is_still_listed() {
    let t = bare_start();
    let d = t.path();
    let old = main_at(d);
    let name = "n".repeat(13_000);
    write(
        d,
        "vouch.toml",
        &format!("{CONFIG}[check.{name}]\nrun = \"true\"\ninputs = [\"src/**\"]\n"),
    );
    git(d, &["commit", "-q", "-am", "add"]);
    write(d, "vouch.toml", CONFIG);
    git(d, &["commit", "-q", "-am", "remove"]);
    let (_, v) = audit_json(d, "main", &old);
    let weak = v["weakened"].as_array().unwrap();
    assert_eq!(weak.len(), 1, "{v}");
    assert_eq!(weak[0]["change"], "removed");
    let shown = weak[0]["check"].as_str().unwrap();
    assert!(shown.chars().count() <= 80, "{shown}");
    assert!(v.get("omitted").is_none(), "{v}");
    let o = audit(d, "main", &old);
    let text = out(&o);
    let lines = lines_starting(&text, "weakened");
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].chars().count() <= 200, "{}", lines[0]);
    assert!(lines[0].contains("removed"), "{}", lines[0]);
}

// Requirement: RF-CLI-3
#[test]
fn a_tag_named_heads_is_not_ambiguous_in_a_reftable_repository() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let o = git_try(
        d,
        &[
            "init",
            "-q",
            "--ref-format=reftable",
            "--initial-branch=main",
        ],
    );
    if !o.status.success() {
        // This git has no reftable.
        return;
    }
    git(d, &["config", "commit.gpgsign", "false"]);
    write(d, "vouch.toml", CONFIG);
    write(d, "src/a.txt", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    git(d, &["tag", "heads"]);
    git(d, &["branch", "tags"]);
    let o = vouch(d, &["status", "heads"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(!err(&o).contains("ambiguous"), "{}", err(&o));
    let o = vouch(d, &["status", "tags"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let o = vouch(d, &["status", "main", "--since", "heads"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}
