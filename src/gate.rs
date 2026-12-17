//! `vouch hook <name>`: what the installed git hooks run. They only read the
//! record, ignore every `VOUCH_*` variable and fail closed on any error.

use crate::config::PathMatcher;
use crate::events::{self, Event};
use crate::record::{self, Record};
use crate::repo::{self, git};
use crate::run;
use crate::status;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// What a hook resolves once, from the environment git gave it.
struct Ctx {
    /// The git directory git gave the hook.
    git_dir: PathBuf,
    /// The top directory of the work tree (the hook's working directory).
    root: PathBuf,
    /// The protected branch, a short name.
    branch: String,
    record: Record,
}

fn absolute(cwd: &Path, p: &str) -> PathBuf {
    cwd.join(p)
}

/// Keep the variables a hook needs for every git call: the git directory,
/// the quarantine of a push in progress (its objects are visible only
/// through these) and, for `pre-commit`, the index being committed.
fn hook_env(with_index: bool) -> Result<(PathBuf, PathBuf), String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot get the current directory: {e}"))?;
    let git_dir = match std::env::var("GIT_DIR") {
        Ok(v) if !v.is_empty() => absolute(&cwd, &v),
        _ => {
            let o = git(&cwd)
                .args(["rev-parse", "--absolute-git-dir"])
                .output()
                .map_err(|e| format!("cannot run git: {e}"))?;
            if !o.status.success() {
                return Err("cannot find the git directory".to_string());
            }
            PathBuf::from(String::from_utf8_lossy(&o.stdout).trim_end())
        }
    };
    let mut vars: Vec<(&'static str, OsString)> = vec![("GIT_DIR", git_dir.clone().into())];
    if let Some(v) = std::env::var_os("GIT_OBJECT_DIRECTORY").filter(|v| !v.is_empty()) {
        vars.push((
            "GIT_OBJECT_DIRECTORY",
            absolute(&cwd, &v.to_string_lossy()).into(),
        ));
    }
    if let Some(v) = std::env::var_os("GIT_ALTERNATE_OBJECT_DIRECTORIES").filter(|v| !v.is_empty())
    {
        let joined: Vec<String> = v
            .to_string_lossy()
            .split(':')
            .map(|d| absolute(&cwd, d).to_string_lossy().into_owned())
            .collect();
        vars.push(("GIT_ALTERNATE_OBJECT_DIRECTORIES", joined.join(":").into()));
    }
    if with_index {
        if let Some(v) = std::env::var_os("GIT_INDEX_FILE").filter(|v| !v.is_empty()) {
            vars.push((
                "GIT_INDEX_FILE",
                absolute(&cwd, &v.to_string_lossy()).into(),
            ));
        }
    }
    repo::set_hook_env(vars);
    Ok((cwd, git_dir))
}

fn context(with_index: bool) -> Result<Ctx, String> {
    let (root, git_dir) = hook_env(with_index)?;
    let raw = record::protected_branch(&root)?;
    let branch = run::normalize_branch(&root, &raw, "vouch.branch")?;
    // The record is seen through the GIT_DIR git gave the hook. Its trust
    // checks (owner, mode, symlink) live in `Record::verify_trust`, which
    // `read` calls.
    let record = Record::open_for_git_dir(&git_dir)?;
    Ok(Ctx {
        git_dir,
        root,
        branch,
        record,
    })
}

fn git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    let o = git(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn is_zero(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

/// Set once a refusal was printed: the hook says it once.
static REFUSAL_PRINTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set once `conclude` has recorded a decision: its exit code is the answer,
/// whatever signal comes later.
static DECIDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Print a refusal; every refusal goes through here.
fn print_refusal(reason: &str) {
    REFUSAL_PRINTED.store(true, std::sync::atomic::Ordering::SeqCst);
    eprintln!("vouch: refused: {reason}");
}

/// Record the decision (best effort) and print a refusal. Returns whether the
/// update is refused: a signal that came while the hook decided makes it so,
/// whatever the decision was, and the event says what the exit code says.
fn conclude(
    ctx: &Ctx,
    hook: &str,
    git_ref: &str,
    old: &str,
    new: Option<&str>,
    result: &Result<(), String>,
) -> bool {
    let interrupted = crate::run::SIGNALLED.load(std::sync::atomic::Ordering::SeqCst);
    let (decision, reason) = match result {
        Ok(()) if interrupted => ("refused", "interrupted".to_string()),
        Ok(()) => ("allowed", String::new()),
        Err(r) => ("refused", r.clone()),
    };
    if !reason.is_empty() {
        print_refusal(&reason);
        // A `git merge --ff-only` or `git pull` that fast-forwards the checked
        // out branch has already updated the index and the work tree when this
        // hook refuses the ref. `git reset --merge` would also drop an
        // unrelated staged change, and after a refused commit it would drop
        // the user's changes, so the advice is the two-tree read-tree that
        // keeps them. It is printed only where it was verified: the action
        // starts with merge or pull (not an autostash) and HEAD is on the
        // refused branch (a `pull --rebase` with local commits refuses with
        // HEAD detached, mid-rebase: no advice). The variable only decides
        // which advice is printed, so a forged value costs nothing.
        let action = std::env::var("GIT_REFLOG_ACTION").unwrap_or_default();
        if let (true, Some(new)) = (hook == "reference-transaction", new) {
            let head = git_text(&ctx.root, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
            if matches!(action.split(' ').next(), Some("merge" | "pull"))
                && !action.contains("autostash")
                && head.trim_end() == git_ref
            {
                eprintln!("vouch: undo the files and keep your other changes: git read-tree -m -u {new} HEAD");
                // A refused merge that made a merge commit leaves MERGE_HEAD,
                // which would turn the next commit into a merge. `--quit`
                // drops only that state; `--abort` would reset the tree.
                let merge_head = git_text(&ctx.root, &["rev-parse", "--git-path", "MERGE_HEAD"])
                    .map(|p| ctx.root.join(p.trim_end()))
                    .unwrap_or_default();
                if merge_head.is_file() {
                    eprintln!(
                        "vouch: end the merge so the next commit is not one: git merge --quit"
                    );
                }
            }
        }
    }
    // The hook never creates the record directory.
    if ctx.record.dir().is_dir() {
        let wt = events::worktree_id(&ctx.root);
        events::append_best_effort(
            &ctx.record,
            &Event::gate(&wt, hook, git_ref, old, new, decision, &reason),
        );
    }
    DECIDED.store(true, std::sync::atomic::Ordering::SeqCst);
    decision == "refused"
}

/// `packed-refs` holds `old` for `refs/heads/<branch>`: the deletion of the
/// loose file by `pack-refs` or `gc`.
fn packed_holds(ctx: &Ctx, old: &str) -> Result<bool, String> {
    let common = git_text(
        &ctx.root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let file = PathBuf::from(common.trim_end()).join("packed-refs");
    let want = format!("{old} refs/heads/{}", ctx.branch);
    match std::fs::read_to_string(&file) {
        Ok(text) => Ok(text.lines().any(|l| l == want)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot read {}: {e}", file.display())),
    }
}

/// The git directory of the hook's working directory without a git call:
/// `GIT_DIR`, else `.git` (a directory, or a file `gitdir: <path>`), else the
/// directory itself when it is a bare repository. `None` when unsure.
fn quick_git_dir() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    if let Some(v) = std::env::var_os("GIT_DIR").filter(|v| !v.is_empty()) {
        return Some(cwd.join(v));
    }
    let dot = cwd.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    if let Ok(text) = std::fs::read_to_string(&dot) {
        let path = text.lines().next()?.strip_prefix("gitdir: ")?;
        return Some(cwd.join(path.trim_end()));
    }
    (cwd.join("HEAD").is_file() && cwd.join("objects").is_dir()).then_some(cwd)
}

/// The common git directory: `commondir` of a linked work tree's git
/// directory, else the git directory itself. No git call.
fn common_dir_of(git_dir: &Path) -> PathBuf {
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(t) => git_dir.join(t.trim_end()),
        Err(_) => git_dir.to_path_buf(),
    }
}

/// `vouch.branch` of `<common>/config` read without git: a plain
/// `branch = name` of a `[vouch]` section (default `main`). `None` when the
/// file holds anything this cannot read with certainty (escapes, quotes, an
/// unusual name): the caller then takes the slow path through git.
fn quick_branch(common: &Path) -> Option<String> {
    let text = std::fs::read_to_string(common.join("config")).ok()?;
    quick_branch_text(&text)
}

fn quick_branch_text(text: &str) -> Option<String> {
    // A strict whitelist: anything else (a BOM or any non-ASCII byte, a
    // quote or backslash anywhere, which opens continuations and escapes,
    // trailing comments, subsections, includes, bare keys, keys outside a
    // section) is "unsure", so git itself decides.
    if !text.is_ascii() || text.contains(['"', '\\']) {
        return None;
    }
    let blank = |c: char| c == ' ' || c == '\t';
    let mut section: Option<bool> = None; // Some(true): inside `[vouch]`
    let mut found: Option<String> = None;
    for line in text.lines() {
        if line.chars().any(|c| c.is_ascii_control() && c != '\t') {
            return None;
        }
        let t = line.trim_matches(blank);
        if t.is_empty() || t.starts_with(['#', ';']) {
            continue;
        }
        if let Some(h) = t.strip_prefix('[') {
            let name = h.strip_suffix(']')?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            {
                return None;
            }
            let first = name.split('.').next().unwrap_or("");
            if first.eq_ignore_ascii_case("include")
                || first.eq_ignore_ascii_case("includeif")
                || (first.eq_ignore_ascii_case("vouch") && name.contains('.'))
            {
                return None;
            }
            section = Some(name.eq_ignore_ascii_case("vouch"));
            continue;
        }
        let (k, v) = t.split_once('=')?;
        let k = k.trim_matches(blank);
        let v = v.trim_matches(blank);
        let key_ok = k.starts_with(|c: char| c.is_ascii_alphabetic())
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !key_ok || v.contains(['#', ';']) || section.is_none() {
            return None;
        }
        if section == Some(true) && k.eq_ignore_ascii_case("branch") {
            found = Some(v.to_string());
        }
    }
    let raw = found.unwrap_or_else(|| "main".to_string());
    let name = raw.strip_prefix("refs/heads/").unwrap_or(&raw);
    let plain = !name.is_empty()
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(".lock")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    plain.then(|| name.to_string())
}

/// Device and inode of `path`; `None` when it does not exist.
fn file_id(path: &Path) -> Result<Option<(u64, u64)>, String> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Ok(m) => Ok(Some((m.dev(), m.ino()))),
        // ENOTDIR: a parent of the name is a file, so the path is no lock.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => {
            Ok(None)
        }
        Err(e) => Err(format!("cannot stat {}: {e}", path.display())),
    }
}

/// The identity of the lock file of the protected ref, if git holds it.
///
/// Invariant: in phase `prepared` git holds `<ref>.lock` for every ref of the
/// transaction, so a ref that is the protected ref on this file system (any
/// case or Unicode variant, any prefix the file system folds) holds this very
/// file. No lock: nothing in the transaction can alias the protected ref.
fn protected_lock(common: &Path, branch: &str) -> Result<Option<(u64, u64)>, String> {
    file_id(&common.join(format!("refs/heads/{branch}.lock")))
}

/// Does `r` (not byte-equal to the protected ref) hold the protected lock,
/// whether git put its lock under the git directory or the common one?
fn holds_protected_lock(ctx: &Ctx, common: &Path, id: (u64, u64), r: &str) -> Result<bool, String> {
    for base in [common, ctx.git_dir.as_path()] {
        if file_id(&base.join(format!("{r}.lock")))? == Some(id) {
            return Ok(true);
        }
    }
    Ok(false)
}

const REMEDY: &str = "run vouch on that commit (check it out and `vouch run`), or collapse the branch: `git reset --soft <branch>` and commit once";

/// May the protected branch move from `old` (empty: it does not exist) to
/// `new`? `Err` carries the refusal.
fn decide_update(ctx: &Ctx, old: &str, new: &str) -> Result<(), String> {
    let branch = &ctx.branch;
    let root = &ctx.root;
    let mut old = old.to_string();
    if is_zero(new) {
        // A deletion is allowed only when packed-refs already holds the very
        // value being removed: pack-refs and gc delete the loose ref this
        // way, and the ref keeps its value. A real deletion (`update-ref -d`,
        // `branch -D`) also reaches this point, because git calls the hook
        // for its inner packed-refs transaction with zeros; the outer call
        // for the same deletion is refused, which aborts the whole
        // transaction, so the exception cannot remove the branch. Guarded by
        // `deleting_a_packed_main_is_refused` in tests/gate.rs.
        if !is_zero(&old) && packed_holds(ctx, &old)? {
            return Ok(());
        }
        return Err(format!("{branch} is not deleted or renamed"));
    }
    if is_zero(&old) {
        // Absent (creation) is told from broken (exists, but is no commit):
        // a broken branch must not be judged as a creation.
        let exists = git(root)
            .args(["show-ref", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}"))
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        old = match exists.status.code() {
            Some(1) => String::new(),
            Some(0) => {
                let o = git(root)
                    .args(["rev-parse", "-q", "--verify"])
                    .arg(format!("refs/heads/{branch}^{{commit}}"))
                    .output()
                    .map_err(|e| format!("cannot run git: {e}"))?;
                if !o.status.success() {
                    return Err(format!(
                        "refs/heads/{branch} exists but does not resolve to a commit"
                    ));
                }
                String::from_utf8_lossy(&o.stdout).trim().to_string()
            }
            _ => return Err(format!("cannot read refs/heads/{branch}")),
        };
    }
    if old == new {
        return Ok(());
    }
    let (commits, protected) = if old.is_empty() {
        (vec![(new.to_string(), 1usize)], None)
    } else {
        let anc = git(root)
            .args(["merge-base", "--is-ancestor", &old, new])
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        match anc.status.code() {
            Some(0) => {}
            Some(1) => {
                return Err(format!(
                    "{} is not on top of {branch} ({}): merge {branch} into the branch, then `git reset --soft {branch}` and commit once",
                    short(new),
                    short(&old)
                ))
            }
            _ if new.starts_with("ref:") => {
                return Err(format!(
                    "refs/heads/{branch} is not made a symbolic ref"
                ))
            }
            _ => {
                let why = crate::excerpt::first_line(&anc.stderr, 200);
                let sep = if why.is_empty() { "" } else { ": " };
                return Err(format!(
                    "cannot compare {} with {}{sep}{why}",
                    short(&old),
                    short(new)
                ));
            }
        }
        let list = git_text(
            root,
            &[
                "rev-list",
                "--parents",
                "--reverse",
                &format!("{old}..{new}"),
            ],
        )?;
        let commits = list
            .lines()
            .map(|l| {
                let mut f = l.split(' ');
                let c = f.next().unwrap_or_default().to_string();
                (c, f.count())
            })
            .collect();
        (commits, run::load_config_at(root, &old, branch)?)
    };
    // The whole range is checked for merges before any check is judged.
    if let Some((c, _)) = commits.iter().find(|(_, parents)| *parents > 1) {
        return Err(format!(
            "{} is a merge commit and {branch} stays linear: `git reset --soft {branch}` and commit once",
            short(c)
        ));
    }
    let loaded = ctx.record.read()?;
    for (c, _) in &commits {
        let j = status::judge_with(root, c, branch, protected.clone(), &loaded)?;
        if !j.passed() {
            return Err(format!(
                "{} has no pass for {}; {branch} stays at {}\n  {}",
                short(c),
                named(&j.missing),
                if old.is_empty() {
                    "nothing"
                } else {
                    short(&old)
                },
                REMEDY.replace("<branch>", branch)
            ));
        }
    }
    Ok(())
}

/// The missing entries a refusal names, with their reasons: at most 5.
fn named(missing: &[status::Missing]) -> String {
    const SHOWN: usize = 5;
    let mut names: Vec<String> = missing.iter().take(SHOWN).map(|m| m.described()).collect();
    if missing.len() > SHOWN {
        names.push(format!("and {} more", missing.len() - SHOWN));
    }
    names.join(", ")
}

/// `reference-transaction <state>`: refs on stdin as `<old> <new> <ref>`.
pub fn reference_transaction(state: &str) -> ExitCode {
    let mut input = String::new();
    let read = std::io::stdin().read_to_string(&mut input);
    if state != "prepared" {
        return ExitCode::SUCCESS;
    }
    let lines: Vec<(&str, &str, &str)> = input
        .lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, ' ');
            Some((f.next()?, f.next()?, f.next()?))
        })
        .collect();
    if lines.is_empty() && read.is_ok() {
        return ExitCode::SUCCESS;
    }
    // Fast path, no git call: the protected lock is not held, so no ref of
    // this transaction is the protected ref (see `protected_lock`).
    if read.is_ok() {
        if let Some(gd) = quick_git_dir() {
            let common = common_dir_of(&gd);
            if let Some(b) = quick_branch(&common) {
                let protected = format!("refs/heads/{b}");
                let touched = lines
                    .iter()
                    .any(|(_, _, r)| r.eq_ignore_ascii_case(&protected));
                if !touched && matches!(protected_lock(&common, &b), Ok(None)) {
                    return ExitCode::SUCCESS;
                }
            }
        }
    }
    let ctx = match read
        .map_err(|e| format!("cannot read the ref updates: {e}"))
        .and_then(|_| context(false))
    {
        Ok(c) => c,
        Err(e) => {
            print_refusal(&e);
            return ExitCode::from(1);
        }
    };
    let protected_ref = format!("refs/heads/{}", ctx.branch);
    let common = common_dir_of(&ctx.git_dir);
    let lock = protected_lock(&common, &ctx.branch);
    let mut code = ExitCode::SUCCESS;
    for (old, new, r) in lines {
        // An ASCII case variant is refused everywhere; any other name that
        // holds the protected lock file is the same ref on this file system.
        let result = if r == protected_ref {
            decide_update(&ctx, old, new)
        } else if r.eq_ignore_ascii_case(&protected_ref) {
            Err(format!("{r} is a case variant of {protected_ref}"))
        } else {
            match &lock {
                Ok(None) => continue,
                Ok(Some(id)) => match holds_protected_lock(&ctx, &common, *id, r) {
                    Ok(false) => continue,
                    Ok(true) => Err(format!("{r} names the same file as {protected_ref}")),
                    Err(e) => Err(e),
                },
                Err(e) => Err(e.clone()),
            }
        };
        if conclude(&ctx, "reference-transaction", r, old, Some(new), &result) {
            code = ExitCode::from(1);
        }
    }
    code
}

/// `pre-commit`: direct paths only, staged content equals the work tree and
/// has every pass. Records nothing.
pub fn pre_commit() -> ExitCode {
    let ctx = match context(true) {
        Ok(c) => c,
        Err(e) => {
            print_refusal(&e);
            return ExitCode::from(1);
        }
    };
    let head = git_text(&ctx.root, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
    let protected_ref = format!("refs/heads/{}", ctx.branch);
    if head.trim_end() != protected_ref {
        return ExitCode::SUCCESS;
    }
    let old = git_text(&ctx.root, &["rev-parse", "-q", "--verify", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let result = pre_commit_decide(&ctx, &old);
    if conclude(&ctx, "pre-commit", &protected_ref, &old, None, &result) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn pre_commit_decide(ctx: &Ctx, _old: &str) -> Result<(), String> {
    let root = &ctx.root;
    let protected = run::load_protected(root, &ctx.branch)?;
    let patterns = protected
        .as_ref()
        .map(|c| c.gate.direct_paths.clone())
        .unwrap_or_default();
    let direct = PathMatcher::new(&patterns)?;
    let o = git(root)
        .args([
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-renames",
            "--name-only",
            "-z",
        ])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !o.status.success() {
        return Err("cannot list the staged paths".to_string());
    }
    let staged: Vec<String> = o
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let outside: Vec<&str> = staged
        .iter()
        .filter(|p| !direct.is_match(p))
        .map(String::as_str)
        .collect();
    if !outside.is_empty() {
        let shown: Vec<&str> = outside.iter().take(5).copied().collect();
        return Err(format!(
            "{} is not in [gate] direct_paths ({}): commit on a branch and let {} fast-forward to it",
            shown.join(", "),
            if patterns.is_empty() { "none set".to_string() } else { patterns.join(", ") },
            ctx.branch
        ));
    }
    let loaded = ctx.record.read()?;
    let ij = status::judge_index(root, &ctx.branch, protected, &loaded)?;
    if !ij.differing.is_empty() {
        return Err(format!(
            "the work tree and the index differ in the inputs of {} (a changed, deleted or untracked input file): commit whole files only, then `vouch run` and commit again",
            ij.differing.join(", ")
        ));
    }
    if !ij.judgement.passed() {
        return Err(format!(
            "the staged content has no pass for {}: run `vouch run` outside the sandbox, then commit again",
            named(&ij.judgement.missing)
        ));
    }
    Ok(())
}

/// `vouch hook <name> [args]`.
pub fn run_hook(name: &str, args: &[String]) -> ExitCode {
    // A signal ends a running `computed` command and its export is removed
    // as the hook returns; the update is refused, never accepted.
    crate::run::install_signal_handlers();
    let code = match name {
        "reference-transaction" => reference_transaction(args.first().map_or("", String::as_str)),
        "pre-commit" => pre_commit(),
        other => {
            eprintln!("vouch: unknown hook {other}");
            return ExitCode::from(2);
        }
    };
    // Where `conclude` decided, its code stands: the event says the same.
    if !DECIDED.load(std::sync::atomic::Ordering::SeqCst)
        && crate::run::SIGNALLED.load(std::sync::atomic::Ordering::SeqCst)
    {
        if !REFUSAL_PRINTED.load(std::sync::atomic::Ordering::SeqCst) {
            print_refusal("interrupted");
        }
        return ExitCode::from(1);
    }
    code
}

#[cfg(test)]
mod tests {
    use super::quick_branch_text;

    /// What git itself reads as `vouch.branch` of a config text, as the slow
    /// path sees it (unset or unreadable: `main`).
    fn git_branch(text: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        std::fs::write(&file, text).unwrap();
        let o = std::process::Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["config", "--file"])
            .arg(&file)
            .args(["--get", "vouch.branch"])
            .output()
            .unwrap();
        let v = String::from_utf8_lossy(&o.stdout).trim_end().to_string();
        let v = if o.status.success() && !v.is_empty() {
            v
        } else {
            "main".to_string()
        };
        v.strip_prefix("refs/heads/").unwrap_or(&v).to_string()
    }

    #[test]
    fn the_quick_branch_is_unsure_or_what_git_reads() {
        let corpus = [
            "[vouch]\n\tbranch = prot\n",
            "[vouch] branch = prot\n",
            "[vouch] # c\nbranch = prot\n",
            "[vouch] ; c\nbranch = prot\n",
            "[vouch]\nbranch = prot\nx = y\\\nbranch = other\n",
            "[core]\nx = y\\\n[vouch]\nbranch = prot\n",
            "[VOUCH]\n\tBranch = Prot\n",
            "[vouch]\nbranch = \"prot\"\n",
            "[vouch]\nbranch = prot # c\n",
            "[vouch]\nbranch = prot ; c\n",
            "[vouch]\r\nbranch = prot\r\n",
            "\u{feff}[vouch]\nbranch = prot\n",
            "[vouch]\nbranch = refs/heads/prot\n",
            "[vouch]\nbranch = a\nbranch = b\n",
            "[include]\npath = other\n[vouch]\nbranch = prot\n",
            "[includeIf \"gitdir:/\"]\npath = other\n[vouch]\nbranch = prot\n",
            "[vouch \"sub\"]\nbranch = prot\n[vouch]\nbranch = other\n",
            "[vouch.sub]\nbranch = prot\n",
            "[vouch]\nbranch\n",
            "[vouch]\nbranch =\n",
            "[vouch]\nbranch = pr ot\n",
            "[vouch]\nbranch = pr\u{e9}\n",
            "[core]\nbare = false\n",
            "",
            "branch = prot\n",
            "# a comment\n; another\n[core]\n\tbare = false\n[vouch]\n\tbranch = prot\n",
            "[core]\n\tbare = false\n[vouch]\n\tbranch = trunk\n[remote \"o\"]\n\turl = x\n",
        ];
        let mut sure = 0;
        let mut wrong = Vec::new();
        for text in corpus {
            if let Some(q) = quick_branch_text(text) {
                sure += 1;
                let g = git_branch(text);
                if q != g {
                    wrong.push(format!("{text:?}: quick {q}, git {g}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // The plain forms are not all rejected.
        assert!(sure >= 4, "{sure}");
    }
}
