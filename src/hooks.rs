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

/// The version of this vouch, written into the marker line of a hook.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The marker line of a hook file: the bare marker (written before the
/// version existed) or the marker and a version. Anything after the marker
/// and a space is the version text as written.
fn marker_version(text: &str) -> Option<(&str, Option<&str>)> {
    text.lines().find_map(|l| {
        if l == MARKER {
            Some((l, None))
        } else {
            l.strip_prefix(MARKER)
                .and_then(|r| r.strip_prefix(' '))
                .map(|v| (l, Some(v)))
        }
    })
}

/// One dot-separated part of a pre-release; numbers order before words.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    Num(u64),
    Word(String),
}

/// `major.minor.patch` with an optional `-<pre-release>`, ordered as semver
/// orders them (a pre-release is older than its release).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    core: (u64, u64, u64),
    pre: Option<Vec<Ident>>,
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::{Equal, Greater, Less};
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Equal,
                (None, Some(_)) => Greater,
                (Some(_), None) => Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn plain_number(p: &str) -> Option<u64> {
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    p.parse().ok()
}

/// A version of three plain numbers and an optional pre-release; anything
/// else (build metadata included) is no version.
fn parse_version(v: &str) -> Option<Version> {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let mut parts = core.split('.');
    let mut num = || plain_number(parts.next()?);
    let core_nums = (num()?, num()?, num()?);
    if parts.next().is_some() {
        return None;
    }
    let pre = match pre {
        None => None,
        Some(p) => Some(
            p.split('.')
                .map(|i| {
                    if i.is_empty() || !i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                        return None;
                    }
                    Some(plain_number(i).map_or_else(|| Ident::Word(i.to_string()), Ident::Num))
                })
                .collect::<Option<Vec<_>>>()?,
        ),
    };
    Some(Version {
        core: core_nums,
        pre,
    })
}

/// The text of the hook `name`, pinned to `exe`.
pub fn hook_text(exe: &Path, name: &str) -> String {
    template(exe, name, &format!("{MARKER} {VERSION}"))
}

/// The hook text of this vouch with `marker` as its marker line. The
/// template has not changed since the first version, so every older hook is
/// compared with it.
fn template(exe: &Path, name: &str, marker: &str) -> String {
    // git runs reference-transaction in three states and only `prepared`
    // decides: the other two skip the second process.
    let skip = if name == "reference-transaction" {
        "[ \"$1\" = prepared ] || exit 0\n"
    } else {
        ""
    };
    format!(
        "#!/bin/sh\n{marker}\n{skip}exec {} hook {name} \"$@\"\n",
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
                if marker_version(&text).is_none() {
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
    /// The gate-off reason of the problem (section "closed set"); `None`
    /// for no problem and for a problem that only concerns the version.
    pub reason: Option<String>,
    /// A line for stderr: the hook is from an older vouch.
    pub note: Option<String>,
}

fn inspect(dir: &Path, name: &'static str, exe: &Path) -> HookInfo {
    let f = dir.join(name);
    let info = |desc: &str, problem: Option<String>, ours: bool| HookInfo {
        name,
        desc: desc.to_string(),
        reason: None,
        problem,
        ours,
        missing: false,
        note: None,
    };
    // The same with the reason of the gate.
    let off = |reason: &str, h: HookInfo| HookInfo {
        reason: Some(if reason.starts_with("pinned") {
            reason.to_string()
        } else {
            format!("{name} hook {reason}")
        }),
        ..h
    };
    let foreign = || {
        off(
            "foreign",
            info(
                "foreign (not managed by vouch)",
                Some(format!(
                    "the {name} hook {} is not managed by vouch, so the gate does not run through it; move it away and run `vouch hooks install`, or call `vouch hook {name}` from it",
                    f.display()
                )),
                false,
            ),
        )
    };
    let executable;
    match std::fs::symlink_metadata(&f) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return HookInfo {
                missing: true,
                ..off(
                    "missing",
                    info(
                        "missing",
                        Some(format!(
                            "the {name} hook is missing in {}; run `vouch hooks install`",
                            dir.display()
                        )),
                        false,
                    ),
                )
            }
        }
        Err(e) => {
            return off(
                "unreadable",
                info(
                    &format!("unreadable ({e})"),
                    Some(format!("cannot inspect {}: {e}", f.display())),
                    false,
                ),
            )
        }
        Ok(m) if m.file_type().is_symlink() => return foreign(),
        Ok(m) => executable = m.permissions().mode() & 0o100 != 0,
    }
    let text = match std::fs::read(&f) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            return off(
                "unreadable",
                info(
                    &format!("unreadable ({e})"),
                    Some(format!("cannot read {}: {e}", f.display())),
                    false,
                ),
            )
        }
    };
    let Some((marker, written)) = marker_version(&text) else {
        return foreign();
    };
    let shown = written.unwrap_or("(unversioned)");
    let Some(pin) = text.lines().find_map(unquote_pin) else {
        return off(
            "names no binary",
            info(
                &format!("installed by vouch {shown}, pinned binary unreadable"),
                Some(format!(
                    "the {name} hook does not name its binary; run `vouch hooks install`"
                )),
                true,
            ),
        );
    };
    let pinned = Path::new(&pin);
    if !pinned.is_file() {
        return off(
            "pinned vouch missing",
            info(
                &format!("installed by vouch {shown}, pinned to {pin} (missing)"),
                Some(format!(
                    "the binary {pin} pinned in the {name} hook does not exist, so the hook refuses every update; run `vouch hooks install` with the current binary"
                )),
                true,
            ),
        );
    }
    let same = pinned.canonicalize().ok().as_deref() == Some(exe);
    let which = if same {
        "this binary"
    } else {
        "another binary"
    };
    let desc = format!("installed by vouch {shown}, pinned to {pin} ({which})");
    // The version of the marker against this vouch's; a text that does not
    // parse is an edit.
    let mine = parse_version(VERSION);
    let theirs = match written {
        None => Some(None),
        Some(v) => parse_version(v).map(Some),
    };
    let newer = matches!(&theirs, Some(Some(t)) if Some(t) > mine.as_ref());
    if !executable {
        return off(
            "not executable",
            info(
                &desc,
                Some(format!(
                    "the {name} hook is not executable, so git ignores it and the gate does not run; run `vouch hooks install`"
                )),
                true,
            ),
        );
    }
    if theirs.is_none() || text != template(pinned, name, marker) {
        let hint = if newer {
            " (if a newer vouch wrote it, upgrade vouch)"
        } else {
            ""
        };
        return off(
            "edited",
            info(
                &desc,
                Some(format!(
                    "the {name} hook was edited after install; run `vouch hooks install` to restore it{hint}"
                )),
                true,
            ),
        );
    }
    // Unedited. Another version is a problem for `hooks status` and
    // `doctor`, not for the gate.
    if theirs == Some(mine.clone()) {
        return info(&desc, None, true);
    }
    if newer {
        return info(
            &desc,
            Some(format!(
                "the {name} hook is from vouch {shown}, newer than this vouch {VERSION}; upgrade vouch"
            )),
            true,
        );
    }
    let from = written.unwrap_or("(unversioned)");
    HookInfo {
        note: Some(format!(
            "vouch: note: {name} hook is from vouch {from}; run vouch hooks install"
        )),
        ..info(
            &desc,
            Some(format!(
                "the {name} hook is from vouch {from}, older than this vouch {VERSION}; run `vouch hooks install`"
            )),
            true,
        )
    }
}

pub fn inspect_all(dir: &Path) -> Vec<HookInfo> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_default();
    HOOKS.iter().map(|n| inspect(dir, n, &exe)).collect()
}

/// What `branch_state` found: how to show it, the problem with its remedy
/// and the reason the gate is off because of it.
pub struct BranchState {
    pub desc: String,
    pub problem: Option<String>,
    pub reason: Option<&'static str>,
}

/// The state of `vouch.branch` against the `[gate] branch` of
/// the config at the tip of `vouch.branch` (the config the gate itself uses);
/// `hooks status` and `doctor` both call this.
pub fn branch_state(root: &Path) -> Result<BranchState, String> {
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
                BranchState {
                    desc: format!("vouch.branch {configured} (no vouch.toml at its tip)"),
                    problem: Some(format!(
                        "branch {configured} has no vouch.toml, so the gate has no checks to hold; commit one to {configured}"
                    )),
                    reason: Some("no vouch.toml at the protected tip"),
                }
            } else {
                BranchState {
                    desc: format!("vouch.branch {configured} does not exist"),
                    problem: Some(format!(
                        "vouch.branch {configured} does not exist; create the branch, or run `vouch hooks install` after setting [gate] branch to an existing one"
                    )),
                    reason: Some("vouch.branch does not exist"),
                }
            });
        }
        Err(e) => {
            let msg = format!(
                "cannot read the protected config of {configured}: {e}; check `git rev-parse {configured}` and its vouch.toml"
            );
            return Ok(unreadable(msg));
        }
    };
    let gate = match run::normalize_branch(root, &cfg.gate.branch, "[gate] branch") {
        Ok(g) => g,
        Err(e) => {
            let msg = format!(
                "[gate] branch in vouch.toml of {configured} is invalid: {e}; fix it and commit it to {configured}, then run `vouch hooks install`"
            );
            return Ok(unreadable(msg));
        }
    };
    if configured == gate {
        Ok(BranchState {
            desc: format!("vouch.branch {configured} (matches [gate] branch)"),
            problem: None,
            reason: None,
        })
    } else {
        Ok(BranchState {
            desc: format!("vouch.branch {configured} differs from [gate] branch {gate}"),
            problem: Some(format!(
                "vouch.branch is {configured} but [gate] branch is {gate}; run `vouch hooks install` to update it (the first merge then needs one full `vouch run`)"
            )),
            reason: Some("vouch.branch differs from [gate] branch"),
        })
    }
}

fn unreadable(msg: String) -> BranchState {
    BranchState {
        desc: msg.clone(),
        problem: Some(msg),
        reason: Some("vouch config unreadable"),
    }
}

/// Whether the gate holds, and why not. `reason` is one of the closed set of
/// strings; `notes` are the lines for stderr about hooks of an older vouch,
/// which do not turn the gate off.
pub struct GateState {
    pub reason: Option<String>,
    pub notes: Vec<String>,
}

impl GateState {
    /// The values of the `gate` and `gate_reason` fields.
    pub fn json(&self) -> (&'static str, Option<&str>) {
        (
            if self.reason.is_none() { "on" } else { "off" },
            self.reason.as_deref(),
        )
    }

    /// The warning and the notes, on stderr.
    pub fn warn(&self) {
        if let Some(r) = &self.reason {
            eprintln!("vouch: warning: gate off: {r}");
        }
        for n in &self.notes {
            eprintln!("{n}");
        }
    }
}

/// The gate as `hooks status` sees it: the first problem in its order, other
/// than the version of a hook.
pub fn gate_state(root: &Path) -> GateState {
    let mut reason = None;
    let mut notes = Vec::new();
    match hooks_dir(root) {
        Ok(dir) => {
            for h in inspect_all(&dir) {
                if reason.is_none() {
                    reason = h.reason;
                }
                notes.extend(h.note);
            }
        }
        Err(_) => reason = Some("hooks directory invalid".to_string()),
    }
    if reason.is_none() {
        reason = Some(match branch_state(root) {
            Ok(b) => match b.reason {
                Some(r) => r.to_string(),
                None => {
                    return GateState {
                        reason: None,
                        notes,
                    }
                }
            },
            Err(_) => "vouch config unreadable".to_string(),
        });
    }
    GateState { reason, notes }
}

/// Whether `vouch.branch` is set in the common git config: hooks were
/// installed once.
pub fn vouch_branch_set(root: &Path) -> bool {
    let Ok(common) = git_text(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) else {
        return false;
    };
    git(root)
        .args([
            "config",
            "--file",
            &format!("{common}/config"),
            "--get",
            "vouch.branch",
        ])
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty())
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
    let b = branch_state(root)?;
    lines.push(b.desc);
    problems.extend(b.problem);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crate_version_parses() {
        assert!(parse_version(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn a_pre_release_parses_and_orders_as_semver_does() {
        let rc1 = parse_version("0.3.0-rc.1").unwrap();
        let rc2 = parse_version("0.3.0-rc.2").unwrap();
        let rc10 = parse_version("0.3.0-rc.10").unwrap();
        let release = parse_version("0.3.0").unwrap();
        let before = parse_version("0.2.9").unwrap();
        assert!(before < rc1 && rc1 < rc2 && rc2 < rc10 && rc10 < release);
        assert_eq!(rc1, parse_version("0.3.0-rc.1").unwrap());
    }

    #[test]
    fn text_that_is_no_version_does_not_parse() {
        for v in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3+b",
            "v1.2.3",
        ] {
            assert!(parse_version(v).is_none(), "{v}");
        }
    }
}
