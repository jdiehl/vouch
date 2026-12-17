use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

mod common;
use common::*;

// Requirement: RF-GATE-1
#[test]
fn a_fast_forward_to_a_passed_commit_lands() {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", true);
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), c);
    // The decision is in the event log.
    let ev = out(&vouch(d, &["events"]));
    assert!(ev.contains(" gate "), "{ev}");
    assert!(ev.contains("hook=reference-transaction"), "{ev}");
    assert!(ev.contains("decision=allowed"), "{ev}");
}

// Requirement: RF-GATE-1
#[test]
fn an_unpassed_commit_is_refused_with_the_first_commit_and_the_remedy() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let c = branch_commit(d, "feat", "two", false);
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success());
    let e = err(&o);
    let short = &c[..7];
    assert!(
        e.contains(&format!(
            "vouch: refused: {short} has no pass for t; main stays at {}",
            &before[..7]
        )),
        "{e}"
    );
    assert!(e.contains("git reset --soft main"), "{e}");
    assert!(e.contains("vouch run"), "{e}");
    // Not a merge: no advice to reset.
    assert!(!e.contains("git reset --merge"), "{e}");
    assert_eq!(main_at(d), before);
    let ev = out(&vouch(d, &["events"]));
    assert!(ev.contains("decision=refused"), "{ev}");
}

#[test]
fn a_refused_merge_says_how_to_undo_the_files_but_a_refused_commit_does_not() {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", false);
    // An unrelated staged change that `git reset --merge` would throw away.
    write(d, "docs/d.md", "staged");
    git(d, &["add", "docs/d.md"]);
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(!e.contains("git reset --merge"), "{e}");
    let line = e
        .lines()
        .find(|l| l.contains("git read-tree -m -u"))
        .unwrap_or_else(|| panic!("no undo advice: {e}"));
    assert!(
        line.ends_with(&format!("git read-tree -m -u {c} HEAD")),
        "{e}"
    );
    // Run the printed command: a.txt is back, the unrelated change stays.
    git(d, &["read-tree", "-m", "-u", &c, "HEAD"]);
    assert_eq!(std::fs::read_to_string(d.join("src/a.txt")).unwrap(), "one");
    assert_eq!(
        std::fs::read_to_string(d.join("docs/d.md")).unwrap(),
        "staged"
    );
    assert_eq!(git(d, &["diff", "--cached", "--name-only"]), "docs/d.md");
    git(d, &["reset", "-q", "--hard"]);

    write(d, "src/a.txt", "three");
    let o = git_try(d, &["commit", "-q", "--no-verify", "-am", "three"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("vouch: refused:"), "{}", err(&o));
    assert!(!err(&o).contains("undo the files"), "{}", err(&o));
}

#[test]
fn a_refused_pull_rebase_with_local_commits_gives_no_undo_advice() {
    let t = setup();
    let d = t.path();
    let up = tempfile::tempdir().unwrap();
    git(up.path(), &["init", "-q", "--bare"]);
    branch_commit(d, "feat", "two", false);
    git(d, &["push", "-q", up.path().to_str().unwrap(), "feat"]);
    // A passed local commit on main makes the rebase a real one.
    write(d, "docs/d.md", "local");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    git(d, &["commit", "-q", "-am", "local"]);
    let o = git_try(
        d,
        &["pull", "--rebase", up.path().to_str().unwrap(), "feat"],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("vouch: refused:"), "{}", err(&o));
    assert!(!err(&o).contains("undo the files"), "{}", err(&o));
    let _ = git_try(d, &["rebase", "--abort"]);
}

// Requirement: RF-GATE-1
#[test]
fn only_the_first_unpassed_commit_of_several_is_named() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    git(d, &["checkout", "-q", "-b", "two", "main"]);
    write(d, "src/a.txt", "x1");
    git(d, &["commit", "-q", "-am", "x1"]);
    let first = git(d, &["rev-parse", "HEAD"]);
    write(d, "src/a.txt", "x2");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    git(d, &["commit", "-q", "-am", "x2"]);
    let tip = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["update-ref", "refs/heads/main", &tip]);
    assert!(!o.status.success());
    assert!(err(&o).contains(&format!("{} has no pass", &first[..7])));
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_merge_commit_is_refused() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    branch_commit(d, "feat", "two", true);
    let o = git_try(d, &["merge", "--no-ff", "-m", "m", "feat"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("is a merge commit"), "{}", err(&o));
    assert_eq!(main_at(d), before);
}

#[test]
fn a_refused_merge_commit_says_to_quit_the_merge_but_a_fast_forward_to_one_does_not() {
    let t = setup();
    let d = t.path();
    branch_commit(d, "feat", "two", true);
    let o = git_try(d, &["merge", "--no-ff", "-m", "m", "feat"]);
    assert!(!o.status.success());
    // The premise: the refused merge left MERGE_HEAD behind.
    assert!(d.join(".git/MERGE_HEAD").exists());
    assert!(err(&o).contains("git merge --quit"), "{}", err(&o));
    assert!(!err(&o).contains("merge --abort"), "{}", err(&o));
    // The printed command ends the merge state.
    let o = git_try(d, &["merge", "--quit"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(!d.join(".git/MERGE_HEAD").exists());
    git(d, &["reset", "-q", "--hard", "main"]);

    // A fast-forward to a tip that is itself a merge commit leaves no
    // MERGE_HEAD, so nothing is advised.
    branch_commit(d, "mfeat", "three", false);
    git(d, &["checkout", "-q", "-b", "other", "main"]);
    write(d, "src/b.txt", "other");
    git(d, &["add", "src/b.txt"]);
    git(d, &["commit", "-q", "-m", "other"]);
    git(d, &["checkout", "-q", "mfeat"]);
    git(d, &["merge", "-q", "--no-ff", "-m", "tip", "other"]);
    git(d, &["checkout", "-q", "main"]);
    let o = git_try(d, &["merge", "--ff-only", "mfeat"]);
    assert!(!o.status.success());
    assert!(!d.join(".git/MERGE_HEAD").exists());
    assert!(!err(&o).contains("git merge --"), "{}", err(&o));
}

#[test]
fn an_invalid_gate_branch_names_the_gate_setting() {
    let t = bare_start();
    let d = t.path();
    write(
        d,
        "vouch.toml",
        "[gate]\nbranch = \"a..b\"\n[check.t]\nrun = \"true\"\ninputs = [\"src/**\"]\n",
    );
    git(d, &["commit", "-q", "-am", "bad branch"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert!(err(&o).contains("invalid [gate] branch"), "{}", err(&o));
}

// Requirement: RF-GATE-1
#[test]
fn a_non_fast_forward_is_refused() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let c = branch_commit(d, "feat", "two", true);
    // main moves on, so feat no longer descends from it.
    git(d, &["checkout", "-q", "-b", "side", "main"]);
    write(d, "src/a.txt", "side");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    git(d, &["commit", "-q", "-am", "side"]);
    let side = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    assert!(git_try(d, &["update-ref", "refs/heads/main", &side])
        .status
        .success());
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success());
    assert!(err(&o).contains("is not on top of main"), "{}", err(&o));
    assert_eq!(main_at(d), side);
    assert_ne!(side, before);
}

// Requirement: RF-GATE-1
#[test]
fn deleting_or_renaming_onto_the_branch_is_refused() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    branch_commit(d, "feat", "two", true);
    git(d, &["checkout", "-q", "feat"]);
    let o = git_try(d, &["branch", "-D", "main"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("main is not deleted or renamed"));
    let o = git_try(d, &["branch", "-M", "feat", "main"]);
    assert!(!o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("main is not deleted or renamed"));
    assert_eq!(main_at(d), before);
}

#[test]
fn pack_refs_and_gc_still_work() {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", true);
    assert!(git_try(d, &["merge", "--ff-only", "feat"]).status.success());
    let o = git_try(d, &["pack-refs", "--all"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), c);
    let o = git_try(d, &["gc", "-q"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), c);
}

// Requirement: RF-GATE-2
#[test]
fn a_no_verify_commit_on_main_with_unpassed_checks_is_refused() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    write(d, "src/a.txt", "two");
    let o = git_try(d, &["commit", "--no-verify", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));
    assert_eq!(main_at(d), before);
}

#[test]
fn pre_commit_refuses_a_path_outside_direct_paths() {
    let t = setup();
    let d = t.path();
    write(d, "src/a.txt", "two");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(e.contains("src/a.txt is not in [gate] direct_paths"), "{e}");
}

#[test]
fn pre_commit_passes_a_direct_path_commit_whose_checks_passed() {
    let t = setup();
    let d = t.path();
    write(d, "docs/d.md", "two");
    // Not yet passed: refused, and the hook recorded nothing.
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("no pass for t"), "{}", err(&o));
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(git(d, &["log", "-1", "--format=%s"]), "x");
}

#[test]
fn pre_commit_judges_the_staged_content_not_the_work_tree() {
    let t = setup();
    let d = t.path();
    write(d, "docs/d.md", "two");
    git(d, &["add", "docs/d.md"]);
    write(d, "docs/d.md", "three");
    let o = git_try(d, &["commit", "-q", "-m", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("no pass for t"), "{}", err(&o));
    assert!(err(&o).contains("vouch run --staged"), "{}", err(&o));
}

#[test]
fn pre_commit_refuses_a_pass_that_counted_an_untracked_input_file() {
    let t = setup();
    let d = t.path();
    write(d, "docs/d.md", "two");
    write(d, "docs/new.md", "new");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("no pass for t"), "{}", err(&o));
}

#[test]
fn pre_commit_does_not_apply_off_the_protected_branch() {
    let t = setup();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "src/a.txt", "two");
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(o.status.success(), "{}", err(&o));
}

/// A bare clone of `d` that carries the hooks and the record of `d`.
fn bare_server(d: &Path) -> TempDir {
    let s = tempfile::tempdir().unwrap();
    git(
        d,
        &["clone", "-q", "--bare", ".", s.path().to_str().unwrap()],
    );
    for h in ["reference-transaction", "pre-commit"] {
        let to = s.path().join("hooks").join(h);
        std::fs::copy(d.join(".git/hooks").join(h), &to).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let rec = s.path().join("vouch");
    std::fs::create_dir(&rec).unwrap();
    std::fs::set_permissions(&rec, std::fs::Permissions::from_mode(0o700)).unwrap();
    let from = d.join(".git/vouch/record.jsonl");
    if from.exists() {
        std::fs::copy(from, rec.join("record.jsonl")).unwrap();
    }
    s
}

#[test]
fn a_push_lands_a_passed_commit_and_refuses_an_unpassed_one() {
    let t = setup();
    let d = t.path();
    // The server is cloned first: the pushed objects arrive in quarantine.
    let s = bare_server(d);
    let c = branch_commit(d, "feat", "two", true);
    let bad = branch_commit(d, "bad", "three", false);
    std::fs::copy(
        d.join(".git/vouch/record.jsonl"),
        s.path().join("vouch/record.jsonl"),
    )
    .unwrap();
    let url = s.path().to_str().unwrap();
    git(d, &["remote", "add", "srv", url]);
    let start = git(s.path(), &["rev-parse", "main"]);
    let o = git_try(d, &["push", "srv", &format!("{bad}:refs/heads/main")]);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass for t"), "{}", err(&o));
    assert_eq!(git(s.path(), &["rev-parse", "main"]), start);
    let o = git_try(d, &["push", "srv", &format!("{c}:refs/heads/main")]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(git(s.path(), &["rev-parse", "main"]), c);
}

/// Moving a case variant of the protected ref is refused, whether the ref is
/// loose or packed.
fn case_variants_are_refused(pack: bool) {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let c = branch_commit(d, "feat", "two", true);
    if pack {
        git(d, &["pack-refs", "--all"]);
    }
    for variant in ["refs/heads/MAIN", "refs/HEADS/main", "refs/Heads/Main"] {
        let o = git_try(d, &["update-ref", variant, &c]);
        assert!(!o.status.success(), "{variant} moved");
        assert!(
            err(&o).contains(&format!(
                "vouch: refused: {variant} is a case variant of refs/heads/main"
            )),
            "{}",
            err(&o)
        );
        assert_eq!(main_at(d), before, "{variant}");
    }
}

// Requirement: RF-GATE-1
#[test]
fn a_case_variant_of_the_protected_ref_is_refused() {
    case_variants_are_refused(false);
}

// Requirement: RF-GATE-1
#[test]
fn a_case_variant_of_a_packed_protected_ref_is_refused() {
    case_variants_are_refused(true);
}

/// A protected branch `name` and an unpassed commit on `feat`; a move to the
/// ref `variant` (a full ref name) must not move the branch. The refusal text
/// is asserted only when the file system really maps `variant` onto the file
/// of `refs/heads/<name>`.
fn unicode_variant_is_refused(name: &str, variant: &str) {
    let t = bare_start();
    let d = t.path();
    if name != "main" {
        git(d, &["branch", "-m", "main", name]);
    }
    write(
        d,
        "vouch.toml",
        &CONFIG.replacen("[gate]", &format!("[gate]\nbranch = \"{name}\""), 1),
    );
    git(d, &["commit", "-q", "-am", "config"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let before = git(d, &["rev-parse", name]);
    git(d, &["checkout", "-q", "-b", "feat"]);
    write(d, "src/a.txt", "two");
    git(d, &["commit", "-q", "-am", "two"]);
    let c = git(d, &["rev-parse", "HEAD"]);
    // Does this file system fold `variant` onto `name`?
    let probe = tempfile::tempdir().unwrap();
    write(probe.path(), &format!("refs/heads/{name}"), "");
    let aliased = probe.path().join(variant).exists();
    let o = git_try(d, &["update-ref", variant, &c]);
    assert_eq!(git(d, &["rev-parse", name]), before, "{variant}");
    if aliased {
        assert!(!o.status.success(), "{variant} moved {name}");
        assert!(
            err(&o).contains("vouch: refused:"),
            "{variant}: {}",
            err(&o)
        );
    }
}

// Requirement: RF-GATE-1
#[test]
fn a_unicode_case_variant_of_the_protected_ref_is_refused() {
    unicode_variant_is_refused("main", "ref\u{17F}/heads/main");
    unicode_variant_is_refused("master", "refs/heads/ma\u{17F}ter");
    unicode_variant_is_refused("trunk", "refs/heads/trun\u{212A}");
}

// Requirement: RN-FAST-1
#[test]
fn an_update_of_another_ref_runs_no_git_in_the_hook() {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", false);
    let trace = tempfile::tempdir().unwrap();
    let log = trace.path().join("trace");
    let o = git_cmd(d)
        .args(["update-ref", "refs/remotes/o/x", &c])
        .env("GIT_TRACE", &log)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    // The hook ran, and only `update-ref` itself is a git process.
    assert!(text.contains("reference-transaction"), "{text}");
    let gits = text.lines().filter(|l| l.contains("built-in: git")).count();
    assert_eq!(gits, 1, "{text}");
    assert!(!text.contains("run_command: git"), "{text}");
}

// Requirement: RF-GATE-1
#[test]
fn deleting_a_packed_main_is_refused() {
    for no_prune in [false, true] {
        let t = setup();
        let d = t.path();
        let before = main_at(d);
        branch_commit(d, "feat", "two", true);
        let mut pack = vec!["pack-refs", "--all"];
        if no_prune {
            pack.push("--no-prune");
        }
        git(d, &pack);
        let o = git_try(d, &["update-ref", "-d", "refs/heads/main", &before]);
        assert!(!o.status.success(), "no_prune={no_prune}");
        assert_eq!(main_at(d), before, "no_prune={no_prune}");
        git(d, &["checkout", "-q", "feat"]);
        let o = git_try(d, &["branch", "-D", "main"]);
        assert!(!o.status.success(), "no_prune={no_prune}");
        assert_eq!(main_at(d), before, "no_prune={no_prune}");
    }
}

// Requirement: RF-GATE-1
#[test]
fn a_main_that_is_no_commit_is_not_treated_as_absent() {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", true);
    let blob = git(d, &["rev-parse", "HEAD:vouch.toml"]);
    std::fs::write(d.join(".git/refs/heads/main"), format!("{blob}\n")).unwrap();
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("does not resolve to a commit"),
        "{}",
        err(&o)
    );
    let on_disk = std::fs::read_to_string(d.join(".git/refs/heads/main")).unwrap();
    assert_eq!(on_disk.trim(), blob);
}

// Requirement: RF-GATE-2
#[test]
fn a_pathspec_commit_is_judged_on_its_own_index() {
    let t = bare_start();
    let d = t.path();
    write(d, "docs/e.md", "one");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "e"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    write(d, "docs/d.md", "two");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    // The real index holds another change to an input that the commit leaves
    // out: only the temporary index of the commit is what gets committed.
    write(d, "docs/e.md", "staged");
    git(d, &["add", "docs/e.md"]);
    write(d, "docs/e.md", "one");
    let o = git_try(d, &["commit", "-q", "-m", "x", "docs/d.md"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(git(d, &["show", "HEAD:docs/d.md"]), "two");
    assert_eq!(git(d, &["show", "HEAD:docs/e.md"]), "one");
}

#[test]
fn a_missing_pinned_binary_makes_the_hook_refuse() {
    let t = bare_start();
    let d = t.path();
    let tmp = tempfile::tempdir().unwrap();
    let copy: PathBuf = tmp.path().join("vouch-copy");
    std::fs::copy(assert_cmd::cargo::cargo_bin("vouch"), &copy).unwrap();
    let o = vouch_bin(&copy, d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let before = main_at(d);
    let c = branch_commit(d, "feat", "two", false);
    std::fs::remove_file(&copy).unwrap();
    let o = git_try(d, &["update-ref", "refs/heads/main", &c]);
    assert!(!o.status.success());
    assert_eq!(main_at(d), before);
}

#[test]
fn install_is_idempotent_and_sets_the_branch_and_the_record_dir() {
    let t = bare_start();
    let d = t.path();
    write(
        d,
        "vouch.toml",
        &CONFIG.replacen("[gate]", "[gate]\nbranch = \"trunk\"", 1),
    );
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(out(&o).contains("first merge needs one full `vouch run`"));
    let first = std::fs::read_to_string(d.join(".git/hooks/pre-commit")).unwrap();
    assert!(
        first.starts_with(&format!(
            "#!/bin/sh\n# vouch-managed {}\nexec '",
            env!("CARGO_PKG_VERSION")
        )),
        "{first}"
    );
    assert!(first.ends_with("' hook pre-commit \"$@\"\n"), "{first}");
    let mode = std::fs::metadata(d.join(".git/hooks/reference-transaction"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(git(d, &["config", "--local", "vouch.branch"]), "trunk");
    let rec = std::fs::metadata(d.join(".git/vouch")).unwrap();
    assert_eq!(rec.permissions().mode() & 0o777, 0o700);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let second = std::fs::read_to_string(d.join(".git/hooks/pre-commit")).unwrap();
    assert_eq!(first, second);
}

#[test]
fn install_refuses_to_overwrite_a_foreign_hook() {
    let t = bare_start();
    let d = t.path();
    std::fs::create_dir_all(d.join(".git/hooks")).unwrap();
    std::fs::write(d.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 2);
    assert!(err(&o).contains("not managed by vouch"), "{}", err(&o));
    // Nothing else was written.
    assert!(!d.join(".git/hooks/reference-transaction").exists());
}

#[test]
fn install_refuses_a_hooks_path_inside_a_work_tree() {
    let t = bare_start();
    let d = t.path();
    git(
        d,
        &[
            "config",
            "core.hooksPath",
            d.join(".githooks").to_str().unwrap(),
        ],
    );
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 2);
    assert!(err(&o).contains("inside a work tree"), "{}", err(&o));
}

#[test]
fn install_refuses_a_relative_hooks_path() {
    let t = bare_start();
    let d = t.path();
    git(d, &["config", "core.hooksPath", "../hooks"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 2);
    assert!(
        err(&o).contains("is relative: make it absolute"),
        "{}",
        err(&o)
    );
    assert!(!d.join(".git/hooks/pre-commit").exists());
}

#[test]
fn install_uses_a_hooks_path_outside_every_work_tree() {
    let t = bare_start();
    let d = t.path();
    let h = tempfile::tempdir().unwrap();
    git(d, &["config", "core.hooksPath", h.path().to_str().unwrap()]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(h.path().join("reference-transaction").exists());
}

/// Break the trust of the record in `d` in one way, then check that `run` and
/// `status` exit 2 naming the path and the reason, and that the gate refuses
/// a fast-forward to a passed commit.
fn trust_case(spoil: impl Fn(&Path), reason: &str) {
    let t = setup();
    let d = t.path();
    let c = branch_commit(d, "feat", "two", true);
    spoil(&d.join(".git/vouch"));
    for args in [&["run"][..], &["status"][..]] {
        let o = vouch(d, args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(err(&o).contains(reason), "{args:?}: {}", err(&o));
        assert!(err(&o).contains(".git/vouch"), "{args:?}: {}", err(&o));
    }
    let o = git_try(d, &["merge", "--ff-only", "feat"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("cannot be trusted"), "{}", err(&o));
    assert_ne!(main_at(d), c);
}

// Requirement: RF-REC-2
#[test]
fn pre_commit_refuses_a_direct_path_commit_on_an_untrusted_record() {
    let t = setup();
    let d = t.path();
    write(d, "docs/d.md", "two");
    assert_eq!(code(&vouch(d, &["run"])), 0);
    std::fs::set_permissions(d.join(".git/vouch"), std::fs::Permissions::from_mode(0o770)).unwrap();
    let o = git_try(d, &["commit", "-q", "-am", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("cannot be trusted"), "{}", err(&o));
    assert_eq!(git(d, &["log", "-1", "--format=%s"]), "init");
}

/// An extended ACL leaves the mode at 0700 yet lets others write.
#[cfg(target_os = "macos")]
// Requirement: RF-REC-2
#[test]
fn an_extended_acl_on_the_record_is_refused() {
    let acl = |path: &Path, rule: &str| {
        let o = Command::new("chmod")
            .args(["+a", rule])
            .arg(path)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    trust_case(
        |rec| {
            acl(
                rec,
                "everyone allow add_file,delete_child,add_subdirectory,write",
            );
            acl(&rec.join("record.jsonl"), "everyone allow write,append");
        },
        "access control list",
    );
}

// Requirement: RF-REC-2
#[test]
fn a_symlinked_record_dir_is_refused() {
    trust_case(
        |rec| {
            let moved = rec.with_file_name("vouch-moved");
            std::fs::rename(rec, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, rec).unwrap();
        },
        "symlink",
    );
}

// Requirement: RF-REC-2
#[test]
fn a_symlinked_record_file_is_refused_by_the_commands_and_the_gate() {
    trust_case(
        |rec| {
            let real = rec.join("real.jsonl");
            std::fs::rename(rec.join("record.jsonl"), &real).unwrap();
            std::os::unix::fs::symlink(&real, rec.join("record.jsonl")).unwrap();
        },
        "symlink",
    );
}

// Requirement: RF-REC-2
#[test]
fn a_group_writable_record_dir_is_refused() {
    trust_case(
        |rec| std::fs::set_permissions(rec, std::fs::Permissions::from_mode(0o770)).unwrap(),
        "group- or world-writable",
    );
}

// Requirement: RF-REC-2
#[test]
fn a_world_writable_record_file_is_refused() {
    trust_case(
        |rec| {
            std::fs::set_permissions(
                rec.join("record.jsonl"),
                std::fs::Permissions::from_mode(0o666),
            )
            .unwrap()
        },
        "group- or world-writable",
    );
}
