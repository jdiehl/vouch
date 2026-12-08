//! Gate cases ported from the bash tests of the example repository, each
//! driving real `git` against the hooks the binary installs.

use std::path::Path;
use std::process::Command;

mod common;
use common::*;

/// `git` must fail; return its stderr.
fn refused(d: &Path, args: &[&str]) -> String {
    let o = git_try(d, args);
    assert!(
        !o.status.success(),
        "git {args:?} should be refused: {}{}",
        out(&o),
        err(&o)
    );
    err(&o)
}

/// `git` must succeed.
fn allowed(d: &Path, args: &[&str]) {
    let o = git_try(d, args);
    assert!(o.status.success(), "git {args:?}: {}", err(&o));
}

fn run_passes(d: &Path) {
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

/// A commit on a new branch `name` from `from` that sets `file` to `text`;
/// passed when `passed`. Leaves the repository on `main`.
fn branch_file(d: &Path, name: &str, from: &str, file: &str, text: &str, passed: bool) -> String {
    git(d, &["checkout", "-q", "-b", name, from]);
    write(d, file, text);
    if passed {
        run_passes(d);
    }
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", text]);
    let c = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    c
}

/// Move main to a passed commit that sets `src/a.txt`.
fn main_moves(d: &Path, name: &str) -> String {
    let c = branch_commit(d, name, name, true);
    allowed(d, &["merge", "-q", "--ff-only", name]);
    assert_eq!(main_at(d), c);
    c
}

// Requirement: RF-GATE-1
#[test]
fn a_refused_ff_only_merge_of_an_unpassed_branch_is_undone_by_reset_merge() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    branch_commit(d, "feat", "two", false);
    let e = refused(d, &["merge", "-q", "--ff-only", "feat"]);
    assert!(e.contains("has no pass for t"), "{e}");
    assert_eq!(main_at(d), before);
    allowed(d, &["reset", "-q", "--merge"]);
    assert_eq!(std::fs::read_to_string(d.join("src/a.txt")).unwrap(), "one");
    assert_eq!(git(d, &["status", "--porcelain"]), "");
}

/// A signed commit on a new branch from main; passed when `passed`.
fn signed_branch(d: &Path, key: &Path, name: &str, passed: bool) -> String {
    git(d, &["checkout", "-q", "-b", name, "main"]);
    write(d, "src/a.txt", name);
    if passed {
        run_passes(d);
    }
    git(
        d,
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.to_str().unwrap()),
            "-c",
            "commit.gpgsign=true",
            "commit",
            "-q",
            "-am",
            name,
        ],
    );
    let c = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    c
}

// Requirement: RF-GATE-1
#[test]
fn signed_commits_are_judged_with_log_show_signature_set() {
    let t = setup();
    let d = t.path();
    let k = tempfile::tempdir().unwrap();
    let key = k.path().join("key");
    let o = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .output()
        .expect("ssh-keygen is needed to sign the commits of this test");
    assert!(o.status.success(), "{}", err(&o));
    git(d, &["config", "log.showSignature", "true"]);
    let before = main_at(d);
    let bad = signed_branch(d, &key, "bad", false);
    let e = refused(d, &["merge", "-q", "--ff-only", "bad"]);
    assert!(e.contains("has no pass for t"), "{e}");
    assert!(e.contains(&bad[..7]), "{e}");
    assert_eq!(main_at(d), before);
    allowed(d, &["reset", "-q", "--merge"]);
    let good = signed_branch(d, &key, "good", true);
    allowed(d, &["merge", "-q", "--ff-only", "good"]);
    assert_eq!(main_at(d), good);
}

// Requirement: RF-GATE-1
#[test]
fn hooks_install_refuses_a_symlink_to_a_hooks_dir_inside_a_work_tree() {
    let t = bare_start();
    let d = t.path();
    std::fs::create_dir_all(d.join(".githooks")).unwrap();
    let l = tempfile::tempdir().unwrap();
    let link = l.path().join("hooks");
    std::os::unix::fs::symlink(d.join(".githooks"), &link).unwrap();
    git(d, &["config", "core.hooksPath", link.to_str().unwrap()]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert!(err(&o).contains("inside a work tree"), "{}", err(&o));
}

// Requirement: RF-GATE-1
#[test]
fn a_passed_tip_over_a_merge_commit_is_refused() {
    let t = setup();
    let d = t.path();
    // work: a passed commit on src/b.txt, from the old main.
    branch_file(d, "work", "main", "src/b.txt", "b1", true);
    main_moves(d, "side");
    let before = main_at(d);
    git(d, &["checkout", "-q", "work"]);
    allowed(d, &["merge", "-q", "-m", "merge main", "main"]);
    run_passes(d);
    write(d, "src/b.txt", "b2");
    run_passes(d);
    git(d, &["commit", "-q", "-am", "tip"]);
    git(d, &["checkout", "-q", "main"]);
    let e = refused(d, &["update-ref", "refs/heads/main", "work"]);
    assert!(e.contains("is a merge commit"), "{e}");
    assert!(e.contains("git reset --soft main"), "{e}");
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_branch_of_two_passed_commits_lands() {
    let t = setup();
    let d = t.path();
    git(d, &["checkout", "-q", "-b", "two"]);
    write(d, "src/a.txt", "d");
    run_passes(d);
    git(d, &["commit", "-q", "-am", "D"]);
    write(d, "src/a.txt", "e");
    run_passes(d);
    git(d, &["commit", "-q", "-am", "E"]);
    let tip = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    allowed(d, &["merge", "-q", "--ff-only", "two"]);
    assert_eq!(main_at(d), tip);
}

// Requirement: RF-GATE-1
#[test]
fn the_squashed_branch_lands_without_a_new_run_and_main_has_no_merge_commit() {
    let t = setup();
    let d = t.path();
    branch_file(d, "work", "main", "src/b.txt", "b1", true);
    main_moves(d, "side");
    git(d, &["checkout", "-q", "work"]);
    allowed(d, &["merge", "-q", "-m", "merge main", "main"]);
    run_passes(d);
    allowed(d, &["reset", "-q", "--soft", "main"]);
    git(d, &["commit", "-q", "-m", "the increment, one commit"]);
    // The squash changes no input: its tree has passed already.
    git(d, &["checkout", "-q", "main"]);
    allowed(d, &["merge", "-q", "--ff-only", "work"]);
    assert_eq!(main_at(d), git(d, &["rev-parse", "work"]));
    assert_eq!(git(d, &["rev-list", "--merges", "main"]), "");
}

// Requirement: RF-GATE-1
#[test]
fn every_way_to_delete_or_rename_main_is_refused() {
    let t = setup();
    let d = t.path();
    let m = main_at(d);
    git(d, &["checkout", "-q", "--detach"]);
    let e = refused(d, &["branch", "-D", "main"]);
    assert!(e.contains("main is not deleted or renamed"), "{e}");
    for args in [
        vec!["update-ref", "-d", "refs/heads/main"],
        vec!["update-ref", "-d", "refs/heads/main", m.as_str()],
        vec!["branch", "-M", "main", "other"],
    ] {
        let e = refused(d, &args);
        assert!(
            e.contains("main is not deleted or renamed"),
            "{args:?}: {e}"
        );
    }
    git(d, &["branch", "spare", &m]);
    let e = refused(d, &["branch", "-M", "spare", "main"]);
    assert!(e.contains("main is not deleted or renamed"), "{e}");
    // Packed, the same.
    allowed(d, &["pack-refs", "--all"]);
    let e = refused(d, &["branch", "-D", "main"]);
    assert!(e.contains("main is not deleted or renamed"), "{e}");
    let e = refused(d, &["branch", "-M", "main", "other"]);
    assert!(e.contains("main is not deleted or renamed"), "{e}");
    assert_eq!(main_at(d), m);
}

// Requirement: RF-GATE-1
#[test]
fn recreating_main_after_an_unseen_deletion_is_judged() {
    let t = setup();
    let d = t.path();
    run_passes(d); // the first commit's inputs have passed
    let unpassed = branch_commit(d, "bad", "bad", false);
    let passed = branch_commit(d, "good", "good", true);
    git(d, &["checkout", "-q", "--detach"]);
    // A deletion the hook does not see.
    git(
        d,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "update-ref",
            "-d",
            "refs/heads/main",
        ],
    );
    let e = refused(d, &["branch", "main", &unpassed]);
    assert!(e.contains("has no pass"), "{e}");
    allowed(d, &["branch", "main", &passed]);
    assert_eq!(main_at(d), passed);
}

// Requirement: RF-GATE-2
#[test]
fn a_direct_commit_with_an_untracked_file_outside_the_inputs_lands() {
    let t = setup();
    let d = t.path();
    write(d, "docs/d.md", "two");
    write(d, "notes.txt", "untracked, not an input");
    run_passes(d);
    allowed(d, &["commit", "-q", "-am", "docs"]);
    assert_eq!(git(d, &["ls-tree", "HEAD", "notes.txt"]), "");
    assert_eq!(git(d, &["log", "-1", "--format=%s"]), "docs");
}

// Requirement: RF-GATE-1
#[test]
fn a_reset_of_main_backwards_is_refused_and_reset_merge_puts_the_files_back() {
    let t = setup();
    let d = t.path();
    let c = main_moves(d, "feat");
    let e = refused(d, &["reset", "-q", "--hard", "HEAD~1"]);
    assert!(e.contains("is not on top of main"), "{e}");
    assert_eq!(main_at(d), c);
    allowed(d, &["reset", "-q", "--merge"]);
    allowed(d, &["diff", "--quiet", "HEAD"]);
}

// Requirement: RF-GATE-1
#[test]
fn an_amend_of_main_is_refused() {
    let t = setup();
    let d = t.path();
    let c = main_moves(d, "feat");
    let e = refused(d, &["commit", "-q", "--amend", "-m", "amended"]);
    assert!(e.contains("is not on top of main"), "{e}");
    assert_eq!(main_at(d), c);
}

// Requirement: RF-GATE-1
#[test]
fn a_cherry_pick_onto_main_is_judged() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let bad = branch_commit(d, "bad", "bad", false);
    let e = refused(d, &["cherry-pick", &bad]);
    assert!(e.contains("has no pass for t"), "{e}");
    allowed(d, &["cherry-pick", "--abort"]);
    assert_eq!(main_at(d), before);
    let good = branch_commit(d, "good", "good", true);
    allowed(d, &["cherry-pick", &good]);
    assert_ne!(main_at(d), before);
    assert_eq!(
        git(d, &["rev-parse", "main^{tree}"]),
        git(d, &["rev-parse", &format!("{good}^{{tree}}")])
    );
}

// Requirement: RF-GATE-1
#[test]
fn a_rebased_branch_needs_its_own_pass_to_land() {
    let t = setup();
    let d = t.path();
    branch_file(d, "feat", "main", "src/b.txt", "b1", true);
    main_moves(d, "side");
    allowed(d, &["rebase", "-q", "main", "feat"]);
    git(d, &["checkout", "-q", "main"]);
    let e = refused(d, &["merge", "-q", "--ff-only", "feat"]);
    assert!(e.contains("has no pass for t"), "{e}");
    allowed(d, &["reset", "-q", "--merge"]);
    git(d, &["checkout", "-q", "feat"]);
    run_passes(d);
    git(d, &["checkout", "-q", "main"]);
    allowed(d, &["merge", "-q", "--ff-only", "feat"]);
    assert_eq!(main_at(d), git(d, &["rev-parse", "feat"]));
}

// Requirement: RF-GATE-1
#[test]
fn a_commit_on_a_detached_head_is_free_but_moving_main_to_it_is_judged() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    git(d, &["checkout", "-q", "--detach"]);
    write(d, "src/a.txt", "det");
    allowed(d, &["commit", "-q", "-am", "det1"]);
    let det1 = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let e = refused(d, &["update-ref", "refs/heads/main", &det1]);
    assert!(e.contains("has no pass"), "{e}");
    assert_eq!(main_at(d), before);
    git(d, &["checkout", "-q", "--detach", &det1]);
    write(d, "src/a.txt", "det2");
    run_passes(d);
    allowed(d, &["commit", "-q", "-am", "det2"]);
    let tip = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    // det1 is unpassed and still between main and the tip.
    let e = refused(d, &["update-ref", "refs/heads/main", &tip]);
    assert!(e.contains("has no pass"), "{e}");
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_worktree_off_main_commits_freely_and_lands_only_when_passed() {
    let t = setup();
    let d = t.path();
    let w = tempfile::tempdir().unwrap();
    let wd = w.path().join("wt");
    allowed(
        d,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wtb",
            wd.to_str().unwrap(),
            "main",
        ],
    );
    write(&wd, "src/a.txt", "wt1");
    allowed(&wd, &["commit", "-q", "-am", "wt1"]);
    let e = refused(d, &["update-ref", "refs/heads/main", "wtb"]);
    assert!(e.contains("has no pass for t"), "{e}");
    write(&wd, "src/a.txt", "wt2");
    run_passes(&wd);
    allowed(&wd, &["commit", "-q", "-am", "wt2"]);
    // Both commits are on the way: the first has no pass still.
    let e = refused(d, &["update-ref", "refs/heads/main", "wtb"]);
    assert!(e.contains("has no pass for t"), "{e}");
    allowed(&wd, &["reset", "-q", "--soft", "main"]);
    allowed(&wd, &["commit", "-q", "-am", "one"]);
    allowed(d, &["merge", "-q", "--ff-only", "wtb"]);
    assert_eq!(main_at(d), git(&wd, &["rev-parse", "HEAD"]));
}

// Requirement: RF-GATE-1
#[test]
fn stash_and_tags_are_untouched() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    write(d, "docs/d.md", "dirty");
    allowed(d, &["stash", "push", "-q"]);
    allowed(d, &["stash", "pop", "-q"]);
    assert_eq!(
        std::fs::read_to_string(d.join("docs/d.md")).unwrap(),
        "dirty"
    );
    let bad = branch_commit(d, "bad", "bad", false);
    allowed(d, &["tag", "light", &bad]);
    allowed(d, &["tag", "-a", "-m", "m", "annotated", &bad]);
    allowed(d, &["tag", "-d", "light"]);
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_revert_to_an_earlier_passed_tree_lands() {
    let t = setup();
    let d = t.path();
    run_passes(d);
    write(d, "docs/d.md", "two");
    run_passes(d);
    allowed(d, &["commit", "-q", "-am", "docs"]);
    allowed(d, &["revert", "--no-edit", "HEAD"]);
    assert_eq!(
        git(d, &["rev-parse", "main^{tree}"]),
        git(d, &["rev-parse", "main~2^{tree}"])
    );
}

// Requirement: RF-GATE-1
#[test]
fn a_non_ff_merge_of_a_passed_branch_is_refused_and_leaves_main() {
    let t = setup();
    let d = t.path();
    branch_file(d, "feat", "main", "src/b.txt", "b1", true);
    main_moves(d, "side");
    let before = main_at(d);
    // -s ours: the merge commit holds main's own tree; only the rule refuses it.
    let e = refused(
        d,
        &[
            "merge", "-q", "--no-ff", "-s", "ours", "-m", "merge", "feat",
        ],
    );
    assert!(e.contains("is a merge commit"), "{e}");
    assert_eq!(main_at(d), before);
}
