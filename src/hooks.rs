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
pub(crate) fn worktree_tops(root: &Path) -> Result<Vec<PathBuf>, String> {
    let text = git_text(root, &["worktree", "list", "--porcelain"])?;
    let mut tops = Vec::new();
    let mut cur: Option<PathBuf> = None;
    let mut bare = false;
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(p) = cur.take() {
                if !bare {
                    // Both spellings: the id of a worktree hashes the path
                    // the run saw.
                    if let Ok(c) = p.canonicalize() {
                        if c != p {
                            tops.push(c);
                        }
                    }
                    tops.push(p);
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
pub(crate) fn hooks_dir(root: &Path) -> Result<PathBuf, String> {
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
    let branch = run::normalize_branch(root, &cfg.gate.branch, "[gate] branch")?;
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

/// Print the result of a command that has no shape of its own: text is the
/// caller's, JSON is the generic object plus the extra field `extra`.
pub fn print_json(
    command: &str,
    ok: bool,
    message: &str,
    extra: Option<(&str, serde_json::Value)>,
) {
    let mut obj =
        serde_json::json!({"version": 1, "command": command, "ok": ok, "message": message});
    if let (Some((k, v)), Some(map)) = (extra, obj.as_object_mut()) {
        map.insert(k.to_string(), v);
    }
    println!("{obj}");
}

/// The pinned path of a hook line `exec '<path>' hook <name> "$@"`.
fn unquote_pin(line: &str) -> Option<String> {
    let mut rest = line.strip_prefix("exec ")?;
    let mut out = String::new();
    loop {
        rest = rest.strip_prefix('\'')?;
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix("\\'") {
            Some(r) => {
                out.push('\'');
                rest = r;
            }
            None => break,
        }
    }
    Some(out)
}

/// One hook file as found: how to show it, and the problem with its remedy
/// when it does not do its job.
pub struct HookInfo {
    pub name: &'static str,
    pub desc: String,
    pub problem: Option<String>,
    /// The hook file carries the marker and may be removed.
    pub ours: bool,
    pub missing: bool,
}

fn inspect(dir: &Path, name: &'static str, exe: &Path) -> HookInfo {
    let f = dir.join(name);
    let info = |desc: &str, problem: Option<String>, ours: bool| HookInfo {
        name,
        desc: desc.to_string(),
        problem,
        ours,
        missing: false,
    };
    let foreign = || {
        info(
            "foreign (not managed by vouch)",
            Some(format!(
                "the {name} hook {} is not managed by vouch, so the gate does not run through it; move it away and run `vouch hooks install`, or call `vouch hook {name}` from it",
                f.display()
            )),
            false,
        )
    };
    let executable;
    match std::fs::symlink_metadata(&f) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return HookInfo {
                missing: true,
                ..info(
                    "missing",
                    Some(format!(
                        "the {name} hook is missing in {}; run `vouch hooks install`",
                        dir.display()
                    )),
                    false,
                )
            }
        }
        Err(e) => {
            return info(
                &format!("unreadable ({e})"),
                Some(format!("cannot inspect {}: {e}", f.display())),
                false,
            )
        }
        Ok(m) if m.file_type().is_symlink() => return foreign(),
        Ok(m) => executable = m.permissions().mode() & 0o100 != 0,
    }
    let text = match std::fs::read(&f) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            return info(
                &format!("unreadable ({e})"),
                Some(format!("cannot read {}: {e}", f.display())),
                false,
            )
        }
    };
    if !text.lines().any(|l| l == MARKER) {
        return foreign();
    }
    let Some(pin) = text.lines().find_map(unquote_pin) else {
        return info(
            "installed by vouch, pinned binary unreadable",
            Some(format!(
                "the {name} hook does not name its binary; run `vouch hooks install`"
            )),
            true,
        );
    };
    let pinned = Path::new(&pin);
    if !pinned.is_file() {
        return info(
            &format!("installed by vouch, pinned to {pin} (missing)"),
            Some(format!(
                "the binary {pin} pinned in the {name} hook does not exist, so the hook refuses every update; run `vouch hooks install` with the current binary"
            )),
            true,
        );
    }
    let same = pinned.canonicalize().ok().as_deref() == Some(exe);
    let which = if same {
        "this binary"
    } else {
        "another binary"
    };
    let problem = if !executable {
        Some(format!(
            "the {name} hook is not executable, so git ignores it and the gate does not run; run `vouch hooks install`"
        ))
    } else {
        (text != hook_text(pinned, name)).then(|| {
            format!(
                "the {name} hook was edited after install; run `vouch hooks install` to restore it"
            )
        })
    };
    info(
        &format!("installed by vouch, pinned to {pin} ({which})"),
        problem,
        true,
    )
}

pub fn inspect_all(dir: &Path) -> Vec<HookInfo> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_default();
    HOOKS.iter().map(|n| inspect(dir, n, &exe)).collect()
}

/// `(description, problem)` of `vouch.branch` against the `[gate] branch` of
/// the config at the tip of `vouch.branch` (the config the gate itself uses);
/// `hooks status` and `doctor` both call this.
pub fn branch_state(root: &Path) -> Result<(String, Option<String>), String> {
    let configured = crate::record::protected_branch(root)?;
    let cfg = match run::load_protected(root, &configured) {
        Ok(Some(c)) => c,
        Ok(None) => {
            let exists = git(root)
                .args([
                    "show-ref",
                    "--verify",
                    "-q",
                    &format!("refs/heads/{configured}"),
                ])
                .status()
                .is_ok_and(|s| s.success());
            return Ok(if exists {
                (
                    format!("vouch.branch {configured} (no vouch.toml at its tip)"),
                    Some(format!(
                        "branch {configured} has no vouch.toml, so the gate has no checks to hold; commit one to {configured}"
                    )),
                )
            } else {
                (
                    format!("vouch.branch {configured} does not exist"),
                    Some(format!(
                        "vouch.branch {configured} does not exist; create the branch, or run `vouch hooks install` after setting [gate] branch to an existing one"
                    )),
                )
            });
        }
        Err(e) => {
            let msg = format!(
                "cannot read the protected config of {configured}: {e}; check `git rev-parse {configured}` and its vouch.toml"
            );
            return Ok((msg.clone(), Some(msg)));
        }
    };
    let gate = match run::normalize_branch(root, &cfg.gate.branch, "[gate] branch") {
        Ok(g) => g,
        Err(e) => {
            let msg = format!(
                "[gate] branch in vouch.toml of {configured} is invalid: {e}; fix it and commit it to {configured}, then run `vouch hooks install`"
            );
            return Ok((msg.clone(), Some(msg)));
        }
    };
    if configured == gate {
        Ok((
            format!("vouch.branch {configured} (matches [gate] branch)"),
            None,
        ))
    } else {
        Ok((
            format!("vouch.branch {configured} differs from [gate] branch {gate}"),
            Some(format!(
                "vouch.branch is {configured} but [gate] branch is {gate}; run `vouch hooks install` to update it (the first merge then needs one full `vouch run`)"
            )),
        ))
    }
}

pub fn status(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let dir = match hooks_dir(root) {
        Ok(d) => {
            lines.push(format!("hooks dir: {}", d.display()));
            for h in inspect_all(&d) {
                lines.push(format!("{}: {}", h.name, h.desc));
                problems.extend(h.problem);
            }
            Some(d)
        }
        Err(e) => {
            lines.push(format!("hooks dir: {e}"));
            problems.push(e);
            None
        }
    };
    let (desc, problem) = branch_state(root)?;
    lines.push(desc);
    problems.extend(problem);
    let ok = problems.is_empty();
    let message = if ok {
        "hooks ok".to_string()
    } else {
        format!("hooks: {} problem(s)", problems.len())
    };
    if json {
        print_json(
            "hooks",
            ok,
            &message,
            Some((
                "hooks",
                serde_json::json!({
                    "dir": dir.map(|d| d.display().to_string()),
                    "lines": lines,
                    "problems": problems,
                }),
            )),
        );
    } else {
        for l in &lines {
            println!("{l}");
        }
        for p in &problems {
            println!("problem: {p}");
        }
        println!("vouch: {message}");
    }
    Ok(ExitCode::from(u8::from(!ok)))
}

pub fn uninstall(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let dir = hooks_dir(&repo.root)?;
    let mut said = Vec::new();
    for h in inspect_all(&dir) {
        let f = dir.join(h.name);
        if h.ours {
            std::fs::remove_file(&f).map_err(|e| format!("cannot remove {}: {e}", f.display()))?;
            said.push(format!("removed {}", h.name));
        } else if h.missing {
            said.push(format!("{} was not installed", h.name));
        } else if h.desc.starts_with("foreign") {
            said.push(format!("{} is not managed by vouch, left in place", h.name));
        } else {
            return Err(format!("{}: {}", h.name, h.desc));
        }
    }
    let message = format!("{}; the record and vouch.branch are kept", said.join("; "));
    if json {
        print_json("hooks", true, &message, None);
    } else {
        println!("vouch: {message}");
    }
    Ok(ExitCode::SUCCESS)
}
