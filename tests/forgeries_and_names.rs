use std::path::Path;
use std::process::Output;

mod common;
use common::*;

/// `feat` holds, on top of main, an unpassed commit B, a passed commit C and
/// a passed tip D (git reads the tip's parents from the real object, so the
/// forgery lies on C). Returns (B, C, D); the repository is on `main`.
fn hidden_middle(d: &Path) -> (String, String, String) {
    git(d, &["checkout", "-q", "-b", "feat", "main"]);
    write(d, "src/a.txt", "two");
    git(d, &["commit", "-q", "-am", "unpassed"]);
    let b = git(d, &["rev-parse", "HEAD"]);
    let mut ids = vec![b];
    for text in ["three", "four"] {
        write(d, "src/a.txt", text);
        let o = vouch(d, &["run"]);
        assert_eq!(code(&o), 0, "{}", out(&o));
        git(d, &["commit", "-q", "-am", text]);
        ids.push(git(d, &["rev-parse", "HEAD"]));
    }
    git(d, &["checkout", "-q", "main"]);
    (ids[0].clone(), ids[1].clone(), ids[2].clone())
}

/// The test's own git is silent about grafts, so a hint on stderr is vouch's.
fn update_main(d: &Path, tip: &str) -> Output {
    git_try(
        d,
        &[
            "-c",
            "advice.graftFileDeprecated=false",
            "update-ref",
            "refs/heads/main",
            tip,
        ],
    )
}

fn assert_refused_naming(d: &Path, tip: &str, hidden: &str, before: &str) {
    let o = update_main(d, tip);
    assert!(!o.status.success(), "the gate let the forgery through");
    let e = err(&o);
    assert!(
        e.contains(&format!("vouch: refused: {} has no pass", &hidden[..7])),
        "{e}"
    );
    assert!(!e.contains("deprecated"), "{e}");
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_graft_cannot_hide_an_unpassed_commit_from_the_gate() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let (b, c, tip) = hidden_middle(d);
    std::fs::write(d.join(".git/info/grafts"), format!("{c} {before}\n")).unwrap();
    // The attack works against plain git: B is no longer in the range.
    let range = git(d, &["rev-list", &format!("{before}..{tip}")]);
    assert_eq!(range, format!("{tip}\n{c}"));
    assert_refused_naming(d, &tip, &b, &before);
}

// Requirement: RF-GATE-1
#[test]
fn a_graft_cannot_make_a_non_ancestor_look_like_one() {
    let t = setup();
    let d = t.path();
    let first = branch_commit(d, "x", "x-side", true);
    assert!(git_try(d, &["merge", "--ff-only", "x"]).status.success());
    assert_eq!(main_at(d), first);
    // A commit beside `first`, not on top of it.
    git(d, &["checkout", "-q", "-b", "side", "HEAD~1"]);
    write(d, "src/a.txt", "side");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "side"]);
    let side = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    std::fs::write(d.join(".git/info/grafts"), format!("{side} {first}\n")).unwrap();
    assert!(git_try(d, &["merge-base", "--is-ancestor", &first, &side])
        .status
        .success());
    let o = update_main(d, &side);
    assert!(!o.status.success(), "the gate let the forgery through");
    let e = err(&o);
    assert!(e.contains("is not on top of main"), "{e}");
    assert!(!e.contains("deprecated"), "{e}");
    assert_eq!(main_at(d), first);
}

/// Patch the commit-graph file so that `child` has `parent` as its first
/// parent.
fn forge_commit_graph(d: &Path, child: &str, parent: &str) {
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

// Requirement: RF-GATE-1
#[test]
fn a_forged_commit_graph_cannot_hide_an_unpassed_commit_from_the_gate() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let (b, c, tip) = hidden_middle(d);
    git(d, &["commit-graph", "write", "--reachable"]);
    forge_commit_graph(d, &c, &before);
    // The attack works against plain git: B is no longer in the range.
    let range = git(d, &["rev-list", &format!("{before}..{tip}")]);
    assert_eq!(range, format!("{tip}\n{c}"));
    assert_refused_naming(d, &tip, &b, &before);
}

/// `git branch -M` in both directions onto or off the protected branch.
fn rename_is_refused(pack: bool, onto: bool) {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    branch_commit(d, "other", "two", true);
    if pack {
        let o = git_try(d, &["pack-refs", "--all"]);
        assert!(o.status.success(), "{}", err(&o));
    }
    let o = if onto {
        git(d, &["checkout", "-q", "other"]);
        git_try(d, &["branch", "-M", "other", "main"])
    } else {
        git_try(d, &["branch", "-M", "main", "other"])
    };
    assert!(!o.status.success(), "{}", err(&o));
    assert!(
        err(&o).contains("main is not deleted or renamed"),
        "{}",
        err(&o)
    );
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn renaming_a_branch_onto_a_loose_main_is_refused() {
    rename_is_refused(false, true);
}

// Requirement: RF-GATE-1
#[test]
fn renaming_a_loose_main_away_is_refused() {
    rename_is_refused(false, false);
}

// Requirement: RF-GATE-1
#[test]
fn renaming_a_branch_onto_a_packed_main_is_refused() {
    rename_is_refused(true, true);
}

// Requirement: RF-GATE-1
#[test]
fn renaming_a_packed_main_away_is_refused() {
    rename_is_refused(true, false);
}

// ---- names of commits ----

/// Three commits on main: (first, second, third).
fn three_commits() -> (tempfile::TempDir, [String; 3]) {
    let t = bare_start();
    let d = t.path();
    let first = git(d, &["rev-parse", "HEAD"]);
    write(d, "src/a.txt", "two");
    git(d, &["commit", "-q", "-am", "two"]);
    let second = git(d, &["rev-parse", "HEAD"]);
    write(d, "src/a.txt", "three");
    git(d, &["commit", "-q", "-am", "three"]);
    let third = git(d, &["rev-parse", "HEAD"]);
    (t, [first, second, third])
}

fn status_of(d: &Path, name: &str) -> Output {
    vouch(d, &["status", name, "--json"])
}

/// The commit `status` judged, or panic when it did not judge one.
fn judged(d: &Path, name: &str) -> String {
    let o = status_of(d, name);
    assert!(code(&o) <= 1, "{name}: {}", err(&o));
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    v["commit"].as_str().unwrap().to_string()
}

fn ambiguous(d: &Path, name: &str) {
    let o = status_of(d, name);
    assert_eq!(code(&o), 2, "{name}: {}{}", out(&o), err(&o));
    assert!(
        err(&o).contains(&format!("ambiguous ref {name}")),
        "{}",
        err(&o)
    );
}

// Requirement: RF-CLI-3
#[test]
fn a_full_id_is_that_commit_even_when_a_branch_has_its_name() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", &format!("refs/heads/{first}"), &third]);
    assert_eq!(judged(d, &first), first);
}

// Requirement: RF-CLI-3
#[test]
fn head_and_at_mean_head_even_when_branches_have_those_names() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", "refs/heads/HEAD", &first]);
    git(d, &["update-ref", "refs/heads/@", &first]);
    assert_eq!(judged(d, "HEAD"), third);
    assert_eq!(judged(d, "@"), third);
}

// Requirement: RF-CLI-3
#[test]
fn a_local_and_a_remote_tracking_branch_of_one_name_are_ambiguous() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", "refs/heads/origin/feat", &first]);
    git(d, &["update-ref", "refs/remotes/origin/feat", &third]);
    ambiguous(d, "origin/feat");
}

// Requirement: RF-CLI-3
#[test]
fn a_local_branch_and_an_abbreviated_id_are_ambiguous() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    let abbrev = &first[..8];
    git(d, &["update-ref", &format!("refs/heads/{abbrev}"), &third]);
    ambiguous(d, abbrev);
}

// Requirement: RF-CLI-3
#[test]
fn an_abbreviated_id_alone_is_that_commit() {
    let (t, [first, ..]) = three_commits();
    assert_eq!(judged(t.path(), &first[..8]), first);
}

// Requirement: RF-CLI-3
#[test]
fn a_tag_named_like_the_branch_does_not_hide_the_branch() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["tag", "main", &first]);
    assert_eq!(judged(d, "main"), third);
    // The expressions use the same rule on `main`.
    let second = git(d, &["rev-parse", "refs/heads/main~1"]);
    assert_eq!(judged(d, "main~1"), second);
    assert_eq!(judged(d, "main^"), second);
    assert_eq!(judged(d, "main@{1}"), second);
}

// Requirement: RF-CLI-3
#[test]
fn a_tag_and_a_remote_tracking_branch_are_ambiguous_with_or_without_the_warning() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["tag", "v1", &first]);
    git(d, &["update-ref", "refs/remotes/v1", &third]);
    ambiguous(d, "v1");
    git(d, &["config", "core.warnAmbiguousRefs", "false"]);
    ambiguous(d, "v1");
}

// Requirement: RF-CLI-3
#[test]
fn a_one_candidate_of_any_kind_is_that_one() {
    let (t, [first, _, third]) = three_commits();
    let d = t.path();
    git(d, &["tag", "v1", &first]);
    git(d, &["update-ref", "refs/remotes/origin/feat", &third]);
    assert_eq!(judged(d, "v1"), first);
    assert_eq!(judged(d, "origin/feat"), third);
    // Nothing exists: git decides.
    assert_eq!(judged(d, "HEAD~2"), first);
    assert_eq!(code(&status_of(d, "nothing")), 2);
}

// Requirement: RF-CLI-3
#[test]
fn an_expression_that_is_no_commit_is_exit_2() {
    let (t, _) = three_commits();
    let o = status_of(t.path(), "main:vouch.toml");
    assert_eq!(code(&o), 2, "{}", err(&o));
    assert!(err(&o).contains("not a commit"), "{}", err(&o));
}

// Requirement: RF-CLI-3
#[test]
fn a_ref_path_means_exactly_that_ref() {
    let (t, [first, second, third]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", "refs/remotes/origin/main", &second]);
    git(
        d,
        &["update-ref", "refs/heads/refs/remotes/origin/main", &first],
    );
    assert_eq!(judged(d, "refs/remotes/origin/main"), second);
    // A `refs/` name that does not exist is not looked up under refs/heads.
    git(
        d,
        &["update-ref", "refs/heads/refs/remotes/origin/gone", &first],
    );
    assert_eq!(code(&status_of(d, "refs/remotes/origin/gone")), 2);
    assert_eq!(judged(d, "refs/heads/main"), third);
}

// Requirement: RF-CLI-3
#[test]
fn a_commit_caret_resolves_normally() {
    let (t, [_, second, third]) = three_commits();
    assert_eq!(judged(t.path(), &format!("{third}^")), second);
}

// Requirement: RF-CLI-3
#[test]
fn an_unborn_head_is_not_looked_up_as_a_branch() {
    let (t, [first, ..]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", "refs/heads/HEAD", &first]);
    git(d, &["symbolic-ref", "HEAD", "refs/heads/unborn"]);
    let o = status_of(d, "HEAD");
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
}

// Requirement: RF-CLI-3
#[test]
fn upstream_expressions_use_the_short_branch_name() {
    let (t, [first, second, _]) = three_commits();
    let d = t.path();
    git(d, &["update-ref", "refs/heads/other", &first]);
    git(d, &["config", "branch.main.remote", "."]);
    git(d, &["config", "branch.main.merge", "refs/heads/other"]);
    git(d, &["tag", "main", &second]);
    assert_eq!(judged(d, "main@{u}"), first);
    assert_eq!(judged(d, "main@{upstream}"), first);
    assert_eq!(judged(d, "main@{UPSTREAM}"), first);
    git(d, &["config", "push.default", "upstream"]);
    git(
        d,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(d, &["config", "remote.origin.url", "."]);
    git(d, &["config", "branch.main.remote", "origin"]);
    git(d, &["update-ref", "refs/remotes/origin/other", &first]);
    assert_eq!(judged(d, "main@{push}"), first);
}

// Requirement: RF-CLI-3
#[test]
fn a_search_expression_resolves_and_a_negated_one_is_unknown() {
    let (t, [_, second, _]) = three_commits();
    let d = t.path();
    assert_eq!(judged(d, ":/two"), second);
    let o = status_of(d, "^main");
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains("unknown ref"), "{}", err(&o));
}

// Requirement: RF-CLI-3
#[test]
fn a_branch_named_like_a_file_of_the_git_directory_is_not_ambiguous() {
    let (t, [first, second, _]) = three_commits();
    let d = t.path();
    assert!(d.join(".git/COMMIT_EDITMSG").is_file());
    git(d, &["update-ref", "refs/heads/COMMIT_EDITMSG", &first]);
    assert_eq!(judged(d, "COMMIT_EDITMSG"), first);
    git(d, &["update-ref", "ORIG_HEAD", &second]);
    assert_eq!(judged(d, "ORIG_HEAD"), second);

    // A branch or a tag of the same name as a file of the git directory.
    git(d, &["update-ref", "refs/heads/ORIG_HEAD", &first]);
    ambiguous(d, "ORIG_HEAD");
    git(d, &["config", "core.warnAmbiguousRefs", "false"]);
    ambiguous(d, "ORIG_HEAD");
    git(d, &["config", "--unset", "core.warnAmbiguousRefs"]);
    std::fs::write(d.join(".git/MERGE_HEAD"), format!("{second}\n")).unwrap();
    git(d, &["tag", "MERGE_HEAD", &first]);
    ambiguous(d, "MERGE_HEAD");
    git(d, &["config", "core.warnAmbiguousRefs", "false"]);
    ambiguous(d, "MERGE_HEAD");
}

// Requirement: RF-GATE-1
#[test]
fn a_git_variable_of_the_caller_does_not_reach_the_gates_git() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let (b, _, tip) = hidden_middle(d);
    let shallow = d.join("forged-shallow");
    std::fs::write(&shallow, format!("{b}\n")).unwrap();
    let o = git_cmd(d)
        .env("GIT_SHALLOW_FILE", &shallow)
        .args(["update-ref", "refs/heads/main", &tip])
        .output()
        .unwrap();
    assert!(!o.status.success());
    let e = err(&o);
    assert!(e.contains(&format!("{} has no pass", &b[..7])), "{e}");
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn a_shallow_file_cannot_hide_a_commit_from_the_gate() {
    let t = setup();
    let d = t.path();
    let before = main_at(d);
    let (_, c, tip) = hidden_middle(d);
    std::fs::write(d.join(".git/shallow"), format!("{c}\n")).unwrap();
    let o = update_main(d, &tip);
    assert!(!o.status.success(), "the gate let the forgery through");
    assert!(err(&o).contains("is not on top of main"), "{}", err(&o));
    assert_eq!(main_at(d), before);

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
    let o = update_main(d, &merge);
    assert!(!o.status.success(), "the gate let the forgery through");
    assert!(err(&o).contains("is a merge commit"), "{}", err(&o));
    assert_eq!(main_at(d), before);
}

// Requirement: RF-GATE-1
#[test]
fn the_gate_works_in_a_depth_1_clone() {
    let src = setup();
    let parent = tempfile::tempdir().unwrap();
    git(
        parent.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", src.path().display()),
            "clone",
        ],
    );
    let d = &parent.path().join("clone");
    assert_eq!(git(d, &["rev-parse", "--is-shallow-repository"]), "true");
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let before = main_at(d);

    git(d, &["checkout", "-q", "-b", "unpassed"]);
    write(d, "src/a.txt", "unpassed");
    git(d, &["commit", "-q", "-am", "unpassed"]);
    let u = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = update_main(d, &u);
    assert!(!o.status.success());
    assert!(err(&o).contains("has no pass"), "{}", err(&o));
    assert_eq!(main_at(d), before);

    git(d, &["checkout", "-q", "-b", "passed", "main"]);
    write(d, "src/a.txt", "passed");
    let o = vouch(d, &["run"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
    git(d, &["commit", "-q", "-am", "passed"]);
    let p = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "main"]);
    let o = update_main(d, &p);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(main_at(d), p);
}
