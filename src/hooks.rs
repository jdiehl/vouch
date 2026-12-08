//! `vouch hooks install`: the gate hooks, written outside the branch.

use crate::config;
use crate::record::Record;
use crate::repo::{git, Repo};
use crate::run;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The line that marks a hook file as ours.
pub const MARKER: &str = "# vouch-managed";
const HOOKS: [&str; 2] = ["reference-transaction", "pre-commit"];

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
    Ok(String::from_utf8_lossy(&o.stdout).trim_end().to_string())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The text of the hook `name`, pinned to `exe`.
pub fn hook_text(exe: &Path, name: &str) -> String {
    // git runs reference-transaction in three states and only `prepared`
    // decides: the other two skip the second process.
    let skip = if name == "reference-transaction" {
        "[ \"$1\" = prepared ] || exit 0\n"
    } else {
        ""
    };
    format!(
        "#!/bin/sh\n{MARKER}\n{skip}exec {} hook {name} \"$@\"\n",
        shell_quote(&exe.to_string_lossy())
    )
}

/// The directory of the work trees of the repository (the bare one excluded).
fn worktree_tops(root: &Path) -> Result<Vec<PathBuf>, String> {
    let text = git_text(root, &["worktree", "list", "--porcelain"])?;
    let mut tops = Vec::new();
    let mut cur: Option<PathBuf> = None;
    let mut bare = false;
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(p) = cur.take() {
                if !bare {
                    tops.push(p.canonicalize().unwrap_or(p));
                }
            }
            bare = false;
        } else if let Some(p) = line.strip_prefix("worktree ") {
            cur = Some(PathBuf::from(p));
        } else if line == "bare" {
            bare = true;
        }
    }
    Ok(tops)
}

/// Canonical form of a path that may not exist yet: its deepest existing
/// ancestor, canonicalized, plus the rest.
fn canonical_lenient(p: &Path) -> PathBuf {
    for a in p.ancestors() {
        if let Ok(c) = a.canonicalize() {
            return c.join(p.strip_prefix(a).unwrap_or(Path::new("")));
        }
    }
    p.to_path_buf()
}

/// `<common-dir>/hooks`, or `core.hooksPath` when set and outside every work
/// tree.
fn hooks_dir(root: &Path) -> Result<PathBuf, String> {
    let common = PathBuf::from(git_text(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let o = git(root)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let value = String::from_utf8_lossy(&o.stdout).trim_end().to_string();
    if !o.status.success() || value.is_empty() {
        return Ok(common.join("hooks"));
    }
    let path = if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::var_os("HOME").ok_or("core.hooksPath uses ~ but HOME is not set")?;
        PathBuf::from(home).join(rest)
    } else if Path::new(&value).is_absolute() {
        PathBuf::from(&value)
    } else {
        // Git resolves a relative path per work tree, so one install could
        // not cover the linked work trees.
        return Err(format!(
            "core.hooksPath {value} is relative: make it absolute (git config core.hooksPath <absolute path>)"
        ));
    };
    let path = canonical_lenient(&path);
    if worktree_tops(root)?.iter().any(|t| path.starts_with(t)) {
        return Err(format!(
            "core.hooksPath {} is inside a work tree, where a branch could change the hooks",
            path.display()
        ));
    }
    Ok(path)
}

/// Write `text` as an executable file at `path`, through a temporary file.
fn write_hook(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("vouch-tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("cannot set the mode of {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub fn install(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let cfg = config::load_for(repo)?;
    let branch = run::normalize_branch(root, &cfg.gate.branch)?;
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot find the vouch binary: {e}"))?;
    let dir = hooks_dir(root)?;
    // Nothing is written before every hook file is known to be ours or new.
    for name in HOOKS {
        let f = dir.join(name);
        match std::fs::read(&f) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if !text.lines().any(|l| l == MARKER) {
                    return Err(format!(
                        "{} exists and is not managed by vouch; not overwritten",
                        f.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read {}: {e}", f.display())),
        }
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for name in HOOKS {
        write_hook(&dir.join(name), &hook_text(&exe, name))?;
    }
    let common = git_text(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    git_text(
        root,
        &[
            "config",
            "--file",
            &format!("{common}/config"),
            "vouch.branch",
            &branch,
        ],
    )?;
    Record::open(root)?.ensure_dir()?;
    let message = format!(
        "installed {} in {} for branch {branch}; the first merge needs one full `vouch run`",
        HOOKS.join(" and "),
        dir.display()
    );
    if json {
        println!(
            "{}",
            serde_json::json!({"version": 1, "command": "hooks", "ok": true, "message": message})
        );
    } else {
        println!("vouch: {message}");
    }
    Ok(ExitCode::SUCCESS)
}
