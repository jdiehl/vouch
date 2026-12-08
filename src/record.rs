//! The record: an append-only JSON-lines file of check results, shared by
//! every worktree of a repository.

use crate::repo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const FORMAT_VERSION: u64 = 1;
/// A line (record or event) is written with one `write` of at most this many bytes.
pub const MAX_LINE: usize = 4096;
const RECORD_FILE: &str = "record.jsonl";
const LOCK_FILE: &str = "lock";

/// Outcomes that count as a pass for a fingerprint.
const PASSING: [&str; 4] = ["pass", "flaky", "findings", "covered"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub v: u64,
    pub ts: String,
    pub check: String,
    pub fp: String,
    pub outcome: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub secs: f64,
    #[serde(default)]
    pub run: String,
    #[serde(default)]
    pub wt: String,
    /// Fingerprint of the covering entry; only on `covered` lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl Entry {
    pub fn new(check: &str, fp: &str, outcome: &str) -> Entry {
        Entry {
            v: FORMAT_VERSION,
            ts: now_ts(),
            check: check.to_string(),
            fp: fp.to_string(),
            outcome: outcome.to_string(),
            attempts: 1,
            secs: 0.0,
            run: String::new(),
            wt: String::new(),
            by: None,
        }
    }

    pub fn is_pass(&self) -> bool {
        PASSING.contains(&self.outcome.as_str())
    }
}

/// Lines a reader skipped; `doctor` reports them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Ignored {
    pub unparsable: usize,
    pub unknown_version: usize,
    /// The last line, when the file does not end with a newline (0 or 1).
    pub unterminated: usize,
}

impl Ignored {
    pub fn total(&self) -> usize {
        self.unparsable + self.unknown_version + self.unterminated
    }
}

/// The parsed content of the record.
#[derive(Debug, Default)]
pub struct Loaded {
    pub entries: Vec<Entry>,
    pub ignored: Ignored,
}

impl Loaded {
    /// A pass for `(check, fp)` that is not a `covered` line.
    pub fn has_direct_pass(&self, check: &str, fp: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.check == check && e.fp == fp && e.is_pass() && e.outcome != "covered")
    }

    /// A pass for `(check, fp)`. A `covered` line counts only if
    /// `covering_ok(by)` is true; the caller knows whether its config has a
    /// check that covers `check`, whether that covering entry's current
    /// fingerprint equals `by`, and whether the covering entry has a pass.
    /// The callback must test that last point with `has_direct_pass`, not
    /// `has_pass`: coverage does not chain, so a cycle cannot produce a pass.
    pub fn has_pass(&self, check: &str, fp: &str, covering_ok: &dyn Fn(&str) -> bool) -> bool {
        self.entries.iter().any(|e| {
            e.check == check
                && e.fp == fp
                && e.is_pass()
                && (e.outcome != "covered" || e.by.as_deref().is_some_and(covering_ok))
        })
    }

    /// The last line (file order) for `check`, whatever its fingerprint or outcome.
    pub fn last_result(&self, check: &str) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.check == check)
    }

    /// The last line of every check.
    pub fn last_results(&self) -> HashMap<&str, &Entry> {
        let mut map = HashMap::new();
        for e in &self.entries {
            map.insert(e.check.as_str(), e);
        }
        map
    }
}

pub struct Record {
    dir: PathBuf,
}

/// `<git-common-dir>/vouch`, or `vouch.recordDir` from the common config file
/// (a relative value is taken from the common dir). The config is read with
/// `git config --file` only; no environment variable changes the result.
pub fn record_dir(work_dir: &Path) -> Result<PathBuf, String> {
    let printed = common_dir_printed(work_dir)?;
    record_dir_in(work_dir, &work_dir.join(printed))
}

/// What `git rev-parse --git-common-dir` prints in `work_dir`. One command
/// asks it of one directory once: the branch and the record both need it.
fn common_dir_printed(work_dir: &Path) -> Result<String, String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(p) = seen.lock().unwrap_or_else(|e| e.into_inner()).get(work_dir) {
        return Ok(p.clone());
    }
    let out = repo::git(work_dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!("{} is not in a git repository", work_dir.display()));
    }
    let printed = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    seen.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(work_dir.to_path_buf(), printed.clone());
    Ok(printed)
}

/// The record directory seen through the `GIT_DIR` git hands a hook, not
/// through the current directory: a worktree's `.git` file can point at a
/// forged gitdir, and git writes refs through the `GIT_DIR` it was given. A
/// relative `git_dir` is taken from the current directory.
pub fn record_dir_for_git_dir(git_dir: &Path) -> Result<PathBuf, String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot get the current directory: {e}"))?;
    let git_dir = cwd.join(git_dir);
    let out = repo::git(&cwd)
        .arg("--git-dir")
        .arg(&git_dir)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!("{} is not a git directory", git_dir.display()));
    }
    let printed = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    record_dir_in(&cwd, &cwd.join(printed))
}

/// The protected branch: `vouch.branch` of the common config file (read as
/// `vouch.recordDir` is), default `main`.
pub fn protected_branch(work_dir: &Path) -> Result<String, String> {
    let printed = common_dir_printed(work_dir)?;
    let common = work_dir.join(printed);
    let cfg = repo::git(work_dir)
        .arg("config")
        .arg("--file")
        .arg(common.join("config"))
        .args(["--get", "vouch.branch"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let value = String::from_utf8_lossy(&cfg.stdout).trim_end().to_string();
    Ok(if cfg.status.success() && !value.is_empty() {
        value
    } else {
        "main".to_string()
    })
}

fn record_dir_in(work_dir: &Path, common: &Path) -> Result<PathBuf, String> {
    let cfg = repo::git(work_dir)
        .arg("config")
        .arg("--file")
        .arg(common.join("config"))
        .args(["--get", "vouch.recordDir"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let value = String::from_utf8_lossy(&cfg.stdout).trim_end().to_string();
    if cfg.status.success() && !value.is_empty() {
        Ok(common.join(value))
    } else {
        Ok(common.join("vouch"))
    }
}

impl Record {
    /// The record of the repository `work_dir` belongs to. Nothing is created.
    pub fn open(work_dir: &Path) -> Result<Record, String> {
        Ok(Record::at(record_dir(work_dir)?))
    }

    /// The record seen through the `GIT_DIR` git passes a hook.
    pub fn open_for_git_dir(git_dir: &Path) -> Result<Record, String> {
        Ok(Record::at(record_dir_for_git_dir(git_dir)?))
    }

    pub fn at(dir: PathBuf) -> Record {
        Record { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file(&self) -> PathBuf {
        self.dir.join(RECORD_FILE)
    }

    /// Create the directory (mode 0700) when it is missing, then verify it.
    pub fn ensure_dir(&self) -> Result<(), String> {
        if std::fs::symlink_metadata(&self.dir).is_err() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        }
        self.verify_trust()
    }

    /// The one place that decides whether the directory and the entries
    /// vouch opens in it can be trusted: each must be owned by the current
    /// user, not group- or world-writable and not a symlink. A missing
    /// directory or entry is not a failure; parent paths are not checked.
    pub fn verify_trust(&self) -> Result<(), String> {
        let euid = unsafe { libc::geteuid() };
        for path in std::iter::once(self.dir.clone()).chain(
            [RECORD_FILE, LOCK_FILE, "events.jsonl", "hints", "logs"]
                .iter()
                .map(|n| self.dir.join(n)),
        ) {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) => check_path(&path, &meta, euid)?,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if path == self.dir {
                        return Ok(());
                    }
                }
                Err(e) => return Err(format!("cannot inspect {}: {e}", path.display())),
            }
        }
        Ok(())
    }

    /// Check the opened lock and record file themselves (fstat), so a swap
    /// after `verify_trust` is caught.
    fn verify_opened(&self, lock: &File, f: &File, file: &str) -> Result<(), String> {
        let euid = unsafe { libc::geteuid() };
        for (name, h) in [(LOCK_FILE, lock), (file, f)] {
            check_handle(&self.dir.join(name), h, euid)?;
        }
        Ok(())
    }

    /// Append one line under the exclusive lock. Any short write or write
    /// error is an `Err` (the command exits 2).
    pub fn append(&self, entry: &Entry) -> Result<(), String> {
        let mut line = serde_json::to_vec(entry).map_err(|e| format!("record line: {e}"))?;
        line.push(b'\n');
        if line.len() > MAX_LINE {
            return Err(format!("record line of {} bytes is too long", line.len()));
        }
        self.append_line(RECORD_FILE, &line)
    }

    /// Append `line` (ending in `\n`) to `file` in the directory: lock, add a
    /// missing trailing `\n`, one write, unlock. The bytes written, repair
    /// `\n` included, are at most [`MAX_LINE`]. Symlinks are not followed.
    pub fn append_line(&self, file: &str, line: &[u8]) -> Result<(), String> {
        if line.last() != Some(&b'\n') {
            return Err("a record line must end in a newline".to_string());
        }
        if line.len() > MAX_LINE {
            return Err(format!("a line of {} bytes is too long", line.len()));
        }
        self.ensure_dir()?;
        let path = self.dir.join(file);
        let err = |what: &str, e: std::io::Error| format!("{what} {}: {e}", path.display());
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.dir.join(LOCK_FILE))
            .map_err(|e| err("cannot open lock for", e))?;
        lock.lock().map_err(|e| err("cannot lock", e))?;
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| err("cannot open", e))?;
        self.verify_opened(&lock, &f, file)?;
        let mut buf = Vec::with_capacity(line.len() + 1);
        if ends_without_newline(&f).map_err(|e| err("cannot read", e))? {
            buf.push(b'\n');
        }
        buf.extend_from_slice(line);
        if buf.len() > MAX_LINE {
            return Err(format!("a line of {} bytes is too long", buf.len()));
        }
        let n = f.write(&buf).map_err(|e| err("cannot write", e))?;
        if n != buf.len() {
            return Err(format!("short write to {}", path.display()));
        }
        f.flush().map_err(|e| err("cannot write", e))?;
        drop(f);
        lock.unlock().map_err(|e| err("cannot unlock", e))
    }

    /// Read every usable line. A missing file is an empty record.
    pub fn read(&self) -> Result<Loaded, String> {
        Ok(self
            .read_file(RECORD_FILE)?
            .map_or_else(Loaded::default, |bytes| parse(&bytes)))
    }

    /// The bytes of `file` in the directory, read through one opened handle
    /// that is checked itself. `None` when the directory or file is missing.
    pub fn read_file(&self, file: &str) -> Result<Option<Vec<u8>>, String> {
        self.verify_trust()?;
        let path = self.dir.join(file);
        let mut f = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        check_handle(&path, &f, unsafe { libc::geteuid() })?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Ok(Some(bytes))
    }

    /// Rewrite `record.jsonl` without the lines whose `ts` is before
    /// `cutoff_ms` (epoch milliseconds), under the exclusive lock the appends
    /// take: temp file in the same directory (mode 0600), fsync, rename. A
    /// line that cannot be read (no parse, unknown `v`, no usable `ts`, an
    /// unterminated last line) is kept as it is.
    pub fn prune_older_than(&self, cutoff_ms: i64) -> Result<Pruned, String> {
        match std::fs::symlink_metadata(&self.dir) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Pruned::default()),
            Err(e) => return Err(format!("cannot inspect {}: {e}", self.dir.display())),
        }
        self.verify_trust()?;
        let path = self.file();
        let err = |what: &str, p: &Path, e: std::io::Error| format!("{what} {}: {e}", p.display());
        let lock_path = self.dir.join(LOCK_FILE);
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .map_err(|e| err("cannot open lock", &lock_path, e))?;
        lock.lock().map_err(|e| err("cannot lock", &lock_path, e))?;
        // Under the lock no prune is mid-write, so a stale temp file is a
        // crashed one's.
        let mut stats = Pruned::default();
        for stale in self.stale_prune_temps() {
            // remove_file unlinks a symlink itself and never follows it.
            if std::fs::remove_file(&stale).is_ok() {
                stats.stale_removed += 1;
            }
        }
        let mut f = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(stats),
            Err(e) => return Err(err("cannot read", &path, e)),
        };
        self.verify_opened(&lock, &f, RECORD_FILE)?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)
            .map_err(|e| err("cannot read", &path, e))?;
        drop(f);
        let mut out = Vec::with_capacity(bytes.len());
        let mut rest: &[u8] = &bytes;
        while !rest.is_empty() {
            let (line, next, terminated) = match rest.iter().position(|b| *b == b'\n') {
                Some(i) => (&rest[..i], &rest[i + 1..], true),
                None => (rest, &rest[rest.len()..], false),
            };
            // The same parse the readers use: a line they would ignore is not
            // judged here either.
            let ts = serde_json::from_slice::<Entry>(line)
                .ok()
                .filter(|e| e.v == FORMAT_VERSION)
                .and_then(|e| crate::events::parse_rfc3339(&e.ts));
            if terminated && ts.is_some_and(|t| t < cutoff_ms) {
                stats.dropped += 1;
            } else {
                stats.kept += 1;
                if ts.is_none() {
                    stats.unreadable_kept += 1;
                }
                out.extend_from_slice(&rest[..line.len() + usize::from(terminated)]);
            }
            rest = next;
        }
        if stats.dropped == 0 {
            return Ok(stats);
        }
        let tmp = self
            .dir
            .join(format!("{RECORD_FILE}.prune-{}", std::process::id()));
        let written = (|| -> std::io::Result<()> {
            let mut t = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)?;
            t.write_all(&out)?;
            t.sync_all()?;
            std::fs::rename(&tmp, &path)?;
            File::open(&self.dir)?.sync_all()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(err("cannot rewrite", &path, e));
        }
        Ok(stats)
    }

    /// Temp files a crashed prune left (`record.jsonl.prune-<pid>`): the pid
    /// is not alive, or the file was last modified over an hour ago. Looks at
    /// the directory entries themselves, never through a symlink.
    pub fn stale_prune_temps(&self) -> Vec<PathBuf> {
        let prefix = format!("{RECORD_FILE}.prune-");
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(pid) = name.strip_prefix(&prefix) else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if meta.is_dir() {
                continue;
            }
            let alive = pid.parse::<i32>().is_ok_and(|p| {
                // SAFETY: signal 0 only checks that the process exists.
                p > 0
                    && (unsafe { libc::kill(p, 0) } == 0
                        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
            });
            let old = meta
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|d| d > std::time::Duration::from_secs(3600));
            if !alive || old {
                found.push(e.path());
            }
        }
        found.sort();
        found
    }
}

/// What `prune_older_than` did with the lines.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pruned {
    /// Stale temp files of crashed prunes that were removed.
    pub stale_removed: usize,
    pub kept: usize,
    pub dropped: usize,
    /// Of the kept lines, those that could not be read and so were not judged.
    pub unreadable_kept: usize,
}

/// Why an entry of the record directory cannot be trusted, if it cannot.
/// Pure, so the owner rule can be tested without a second user.
fn trust_problem(is_symlink: bool, owner: u32, mode: u32, euid: u32) -> Option<&'static str> {
    if is_symlink {
        Some("it is a symlink")
    } else if owner != euid {
        Some("it is not owned by the current user")
    } else if mode & 0o022 != 0 {
        Some("it is group- or world-writable")
    } else {
        None
    }
}

/// On Linux a POSIX ACL shows through the group bits of the mode (the mask),
/// so the mode check covers it. macOS extended ACLs do not show in the mode,
/// so any of them is refused.
#[cfg(target_os = "macos")]
mod acl {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const ACL_TYPE_EXTENDED: c_int = 0x100;

    extern "C" {
        fn acl_get_link_np(path: *const c_char, ty: c_int) -> *mut c_void;
        fn acl_get_fd_np(fd: c_int, ty: c_int) -> *mut c_void;
        fn acl_free(obj: *mut c_void) -> c_int;
    }

    fn present(acl: *mut c_void) -> bool {
        if acl.is_null() {
            // NULL with ENOENT, ENOTSUP or EOPNOTSUPP (different values on
            // macOS) is "no ACL"; any other error means the answer is
            // unknown, which is not trusted.
            let errno = std::io::Error::last_os_error().raw_os_error();
            return !matches!(errno, Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP));
        }
        unsafe { acl_free(acl) };
        true
    }

    pub fn on_path(path: &Path) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        present(unsafe { acl_get_link_np(c.as_ptr(), ACL_TYPE_EXTENDED) })
    }

    pub fn on_fd(f: &std::fs::File) -> bool {
        present(unsafe { acl_get_fd_np(f.as_raw_fd(), ACL_TYPE_EXTENDED) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn with_errno(e: c_int) -> bool {
            // SAFETY: __error is the thread's errno on macOS.
            unsafe { *libc::__error() = e };
            present(std::ptr::null_mut())
        }

        #[test]
        fn a_null_acl_with_an_unsupported_errno_is_no_acl() {
            assert!(!with_errno(libc::ENOENT));
            assert!(!with_errno(libc::ENOTSUP));
            assert!(!with_errno(libc::EOPNOTSUPP));
            assert!(with_errno(libc::EACCES));
        }
    }
}

fn refuse(path: &Path, why: &str) -> String {
    format!(
        "the record cannot be trusted: {}: {why}; fix it (for example `chmod go-w`, `chown` to yourself) or remove it, and run vouch again",
        path.display()
    )
}

#[cfg(target_os = "macos")]
fn acl_reason(path: &Path) -> String {
    format!(
        "it has an access control list (remove it with chmod -N {})",
        path.display()
    )
}

/// Check an entry by path (`symlink_metadata`, no following).
fn check_path(path: &Path, meta: &std::fs::Metadata, euid: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if let Some(why) = trust_problem(meta.file_type().is_symlink(), meta.uid(), meta.mode(), euid) {
        return Err(refuse(path, why));
    }
    #[cfg(target_os = "macos")]
    if acl::on_path(path) {
        return Err(refuse(path, &acl_reason(path)));
    }
    Ok(())
}

/// Check an opened file through its descriptor (fstat), not its path.
fn check_handle(path: &Path, f: &File, euid: u32) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = f
        .metadata()
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
    if let Some(why) = trust_problem(false, meta.uid(), meta.mode(), euid) {
        return Err(refuse(path, why));
    }
    #[cfg(target_os = "macos")]
    if acl::on_fd(f) {
        return Err(refuse(path, &acl_reason(path)));
    }
    Ok(())
}

fn ends_without_newline(f: &File) -> std::io::Result<bool> {
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut last = [0u8; 1];
    f.read_exact_at(&mut last, len - 1)?;
    Ok(last[0] != b'\n')
}

fn parse(bytes: &[u8]) -> Loaded {
    let mut out = Loaded::default();
    let terminated = bytes.last().is_none_or(|b| *b == b'\n');
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // The split leaves an empty tail after the final newline, or the
    // unterminated last line.
    let tail = lines.pop().unwrap_or(&[]);
    if !terminated && !tail.is_empty() {
        out.ignored.unterminated = 1;
    }
    for raw in lines {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(raw) else {
            out.ignored.unparsable += 1;
            continue;
        };
        if value.get("v").and_then(|v| v.as_u64()) != Some(FORMAT_VERSION) {
            if value.is_object() && value.get("v").is_some() {
                out.ignored.unknown_version += 1;
            } else {
                out.ignored.unparsable += 1;
            }
            continue;
        }
        match serde_json::from_value::<Entry>(value) {
            Ok(e) => out.entries.push(e),
            Err(_) => out.ignored.unparsable += 1,
        }
    }
    out
}

/// The current UTC time as `2026-12-08T10:15:00.123Z`.
pub fn now_ts() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Civil date from days since 1970-01-01.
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
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

impl Record {
    /// Like [`Record::append_line`], but polls for the lock for at most
    /// `wait`. `Ok(false)`: the lock stayed held and nothing was written.
    pub fn try_append_line(
        &self,
        file: &str,
        line: &[u8],
        wait: std::time::Duration,
    ) -> Result<bool, String> {
        if line.last() != Some(&b'\n') {
            return Err("a record line must end in a newline".to_string());
        }
        self.ensure_dir()?;
        let path = self.dir.join(file);
        let err = |what: &str, e: std::io::Error| format!("{what} {}: {e}", path.display());
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.dir.join(LOCK_FILE))
            .map_err(|e| err("cannot open lock for", e))?;
        let start = std::time::Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if start.elapsed() >= wait {
                        return Ok(false);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(err("cannot lock", e)),
            }
        }
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| err("cannot open", e))?;
        self.verify_opened(&lock, &f, file)?;
        let mut buf = Vec::with_capacity(line.len() + 1);
        if ends_without_newline(&f).map_err(|e| err("cannot read", e))? {
            buf.push(b'\n');
        }
        buf.extend_from_slice(line);
        if buf.len() > MAX_LINE {
            return Err(format!("a line of {} bytes is too long", buf.len()));
        }
        let n = f.write(&buf).map_err(|e| err("cannot write", e))?;
        if n != buf.len() {
            return Err(format!("short write to {}", path.display()));
        }
        drop(f);
        lock.unlock().map_err(|e| err("cannot unlock", e))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn git(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        git(t.path(), &["init", "-q"]);
        git(t.path(), &["commit", "-q", "--allow-empty", "-m", "i"]);
        t
    }

    /// Canonicalize, tolerating a missing last component.
    fn canon(p: &Path) -> PathBuf {
        match p.canonicalize() {
            Ok(c) => c,
            Err(_) => canon(p.parent().unwrap()).join(p.file_name().unwrap()),
        }
    }

    // Requirement: RF-REC-1
    #[test]
    fn worktrees_share_one_record() {
        let main = repo();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("wt");
        git(
            main.path(),
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "other"],
        );
        let a = Record::open(main.path()).unwrap();
        let b = Record::open(&wt).unwrap();
        assert_eq!(
            canon(a.dir().parent().unwrap()),
            canon(b.dir().parent().unwrap())
        );
        assert!(a.dir().ends_with(".git/vouch"));
        a.append(&Entry::new("go-test", FP_A, "pass")).unwrap();
        let loaded = b.read().unwrap();
        assert!(loaded.has_direct_pass("go-test", FP_A));
        let mode = std::fs::metadata(a.dir()).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.permissions().mode() & 0o777, 0o700);
        let fmode = std::fs::metadata(a.file()).unwrap();
        assert_eq!(fmode.permissions().mode() & 0o777, 0o600);
    }

    // Requirement: RF-REC-1
    #[test]
    fn record_dir_comes_from_common_config_only() {
        let t = repo();
        let moved = tempfile::tempdir().unwrap();
        git(
            t.path(),
            &["config", "vouch.recordDir", moved.path().to_str().unwrap()],
        );
        assert_eq!(record_dir(t.path()).unwrap(), moved.path());
    }

    // Requirement: RF-REC-1
    #[test]
    fn hook_view_ignores_a_repointed_worktree_git_file() {
        let main = repo();
        let parent = tempfile::tempdir().unwrap();
        let wt = parent.path().join("wt");
        git(
            main.path(),
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "other"],
        );
        let real_gitdir = std::fs::read_to_string(wt.join(".git")).unwrap();
        let real_gitdir = PathBuf::from(real_gitdir.trim().strip_prefix("gitdir: ").unwrap());
        let real = record_dir(main.path()).unwrap();

        let fake = repo();
        git(fake.path(), &["config", "vouch.recordDir", "forged"]);
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", fake.path().join(".git").display()),
        )
        .unwrap();

        // Discovery from the working directory is fooled ...
        assert_ne!(canon(&record_dir(&wt).unwrap()), canon(&real));
        // ... the view through the GIT_DIR git passes is not.
        assert_eq!(
            canon(&record_dir_for_git_dir(&real_gitdir).unwrap()),
            canon(&real)
        );
        assert_eq!(
            canon(Record::open_for_git_dir(&real_gitdir).unwrap().dir()),
            canon(&real)
        );
    }

    // Requirement: RF-REC-1
    #[test]
    fn append_waits_for_the_lock() {
        let t = repo();
        let rec = std::sync::Arc::new(Record::open(t.path()).unwrap());
        rec.ensure_dir().unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(rec.dir().join("lock"))
            .unwrap();
        lock.lock().unwrap();
        let r2 = rec.clone();
        let h = std::thread::spawn(move || r2.append(&Entry::new("a", FP_A, "pass")).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(rec.read().unwrap().entries.is_empty());
        assert!(!h.is_finished());
        lock.unlock().unwrap();
        h.join().unwrap();
        assert_eq!(rec.read().unwrap().entries.len(), 1);
    }

    #[test]
    fn append_line_enforces_its_limits() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        assert!(rec.append_line("record.jsonl", b"no newline").is_err());
        assert!(rec.append_line("record.jsonl", &vec![b'x'; 4097]).is_err());
        // A line of exactly the limit fits alone but not after a repair `\n`.
        let mut full = vec![b'x'; MAX_LINE - 1];
        full.push(b'\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open({
                rec.ensure_dir().unwrap();
                rec.file()
            })
            .unwrap();
        f.write_all(b"torn").unwrap();
        drop(f);
        assert!(rec.append_line("record.jsonl", &full).is_err());
        assert_eq!(std::fs::read(rec.file()).unwrap(), b"torn");
    }

    // Requirement: RF-REC-1
    #[test]
    fn coverage_cycle_gives_no_pass() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        let mut a = Entry::new("a", FP_A, "covered");
        a.by = Some(FP_B.to_string());
        let mut b = Entry::new("b", FP_B, "covered");
        b.by = Some(FP_A.to_string());
        rec.append(&a).unwrap();
        rec.append(&b).unwrap();
        let l = rec.read().unwrap();
        // a is covered by b (current fp FP_B), b by a (current fp FP_A);
        // the covering entry needs a direct pass.
        assert!(!l.has_pass("a", FP_A, &|by| by == FP_B && l.has_direct_pass("b", FP_B)));
        assert!(!l.has_pass("b", FP_B, &|by| by == FP_A && l.has_direct_pass("a", FP_A)));
    }

    // Requirement: RF-REC-2
    #[test]
    fn symlinked_record_file_is_refused() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.ensure_dir().unwrap();
        let target = t.path().join("elsewhere.jsonl");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, rec.file()).unwrap();
        assert!(rec.append(&Entry::new("a", FP_A, "pass")).is_err());
        assert!(rec.read().is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"");
    }

    // Requirement: RF-REC-1
    #[test]
    fn git_config_environment_does_not_move_the_record() {
        let t = repo();
        // The parent environment is shared by parallel tests, so the check is
        // made in a child process with its own environment.
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "record::tests::child_print_dir", "--nocapture"])
            .env("RECORD_TEST_PRINT", t.path())
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "vouch.recordDir")
            .env("GIT_CONFIG_VALUE_0", "/elsewhere")
            .env("GIT_CONFIG_PARAMETERS", "'vouch.recordDir=/elsewhere'")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("DIR=") && text.contains(".git/vouch"),
            "{text}"
        );
    }

    #[test]
    fn child_print_dir() {
        if let Some(p) = std::env::var_os("RECORD_TEST_PRINT") {
            println!("DIR={}", record_dir(Path::new(&p)).unwrap().display());
        }
    }

    // Requirement: RF-REC-1
    #[test]
    fn threads_append_whole_lines() {
        let t = repo();
        let rec = std::sync::Arc::new(Record::open(t.path()).unwrap());
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let rec = rec.clone();
                std::thread::spawn(move || {
                    for j in 0..50 {
                        let mut e = Entry::new(&format!("c{i}"), FP_A, "pass");
                        e.run = format!("r{j}");
                        rec.append(&e).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let l = rec.read().unwrap();
        assert_eq!(l.entries.len(), 800);
        assert_eq!(l.ignored.total(), 0);
    }

    // Requirement: RF-REC-1
    #[test]
    fn processes_append_whole_lines() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.ensure_dir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let children: Vec<_> = (0..6)
            .map(|i| {
                Command::new(&exe)
                    .args(["--exact", "record::tests::child_append", "--nocapture"])
                    .env("RECORD_TEST_APPEND", rec.dir())
                    .env("RECORD_TEST_ID", i.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut c in children {
            assert!(c.wait().unwrap().success());
        }
        let l = rec.read().unwrap();
        assert_eq!(l.entries.len(), 6 * 100);
        assert_eq!(l.ignored.total(), 0);
        for i in 0..6 {
            assert_eq!(
                l.entries
                    .iter()
                    .filter(|e| e.check == format!("p{i}"))
                    .count(),
                100
            );
        }
    }

    #[test]
    fn child_append() {
        let Some(dir) = std::env::var_os("RECORD_TEST_APPEND") else {
            return;
        };
        let id = std::env::var("RECORD_TEST_ID").unwrap();
        let rec = Record::at(PathBuf::from(dir));
        for _ in 0..100 {
            rec.append(&Entry::new(&format!("p{id}"), FP_A, "pass"))
                .unwrap();
        }
    }

    // Requirement: RF-REC-1
    #[test]
    fn torn_last_line_is_ignored_and_next_append_starts_fresh() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.append(&Entry::new("a", FP_A, "pass")).unwrap();
        let mut f = OpenOptions::new().append(true).open(rec.file()).unwrap();
        f.write_all(br#"{"v":1,"ts":"x","check":"torn","fp":""#)
            .unwrap();
        drop(f);
        let l = rec.read().unwrap();
        assert_eq!(l.entries.len(), 1);
        assert_eq!(l.ignored.unterminated, 1);
        rec.append(&Entry::new("b", FP_B, "fail")).unwrap();
        let l = rec.read().unwrap();
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.entries[1].check, "b");
        // The torn text became a full, unparsable line.
        assert_eq!(l.ignored.unparsable, 1);
        assert_eq!(l.ignored.unterminated, 0);
    }

    // Requirement: RF-REC-1
    #[test]
    fn unknown_version_and_garbage_are_ignored_and_counted() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.append(&Entry::new("a", FP_A, "pass")).unwrap();
        let mut f = OpenOptions::new().append(true).open(rec.file()).unwrap();
        f.write_all(b"{\"v\":2,\"ts\":\"x\",\"check\":\"a\",\"fp\":\"f\",\"outcome\":\"pass\"}\nnot json\n\n")
            .unwrap();
        drop(f);
        let l = rec.read().unwrap();
        assert_eq!(l.entries.len(), 1);
        assert_eq!(l.ignored.unknown_version, 1);
        assert_eq!(l.ignored.unparsable, 2);
        assert!(!l.has_direct_pass("a", "f"));
    }

    // Requirement: RF-REC-1
    #[test]
    fn a_later_fail_keeps_the_pass() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.append(&Entry::new("a", FP_A, "pass")).unwrap();
        rec.append(&Entry::new("a", FP_A, "fail")).unwrap();
        rec.append(&Entry::new("a", FP_B, "timeout")).unwrap();
        let l = rec.read().unwrap();
        assert!(l.has_direct_pass("a", FP_A));
        assert!(!l.has_direct_pass("a", FP_B));
        assert_eq!(l.last_result("a").unwrap().outcome, "timeout");
        assert_eq!(l.last_results()["a"].fp, FP_B);
        assert!(l.last_result("nope").is_none());
    }

    // Requirement: RF-REC-1
    #[test]
    fn passing_outcomes() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        for (name, o) in [
            ("p", "pass"),
            ("f", "flaky"),
            ("n", "findings"),
            ("x", "fail"),
        ] {
            rec.append(&Entry::new(name, FP_A, o)).unwrap();
        }
        let l = rec.read().unwrap();
        assert!(l.has_direct_pass("p", FP_A));
        assert!(l.has_direct_pass("f", FP_A));
        assert!(l.has_direct_pass("n", FP_A));
        assert!(!l.has_direct_pass("x", FP_A));
    }

    // Requirement: RF-REC-1
    #[test]
    fn covered_is_accepted_only_when_by_matches() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        let mut e = Entry::new("unit", FP_A, "covered");
        e.by = Some(FP_B.to_string());
        rec.append(&e).unwrap();
        let l = rec.read().unwrap();
        assert!(!l.has_direct_pass("unit", FP_A));
        // The covering entry's current fingerprint is FP_B.
        assert!(l.has_pass("unit", FP_A, &|by| by == FP_B));
        // The covering entry changed since.
        assert!(!l.has_pass("unit", FP_A, &|by| by == FP_A));
        // A covered line without `by` is never accepted.
        let mut bare = Entry::new("other", FP_A, "covered");
        bare.by = None;
        rec.append(&bare).unwrap();
        let l = rec.read().unwrap();
        assert!(!l.has_pass("other", FP_A, &|_| true));
    }

    #[test]
    fn oversized_line_is_refused() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        let mut e = Entry::new("a", FP_A, "pass");
        e.run = "x".repeat(5000);
        assert!(rec.append(&e).is_err());
        assert!(rec.read().unwrap().entries.is_empty());
    }

    // Requirement: RF-REC-2
    #[test]
    fn trust_rule_by_owner_mode_and_symlink() {
        // Another owner cannot be created without root: the rule is pure.
        assert_eq!(trust_problem(false, 1000, 0o100600, 1000), None);
        assert!(trust_problem(false, 0, 0o100600, 1000)
            .unwrap()
            .contains("not owned"));
        assert!(trust_problem(false, 1000, 0o100620, 1000)
            .unwrap()
            .contains("writable"));
        assert!(trust_problem(false, 1000, 0o040702, 1000)
            .unwrap()
            .contains("writable"));
        assert!(trust_problem(true, 1000, 0o120777, 1000)
            .unwrap()
            .contains("symlink"));
    }

    // Requirement: RF-REC-2
    #[test]
    fn a_missing_record_dir_is_trusted() {
        let t = repo();
        let rec = Record::open(t.path()).unwrap();
        rec.verify_trust().unwrap();
    }

    #[test]
    fn timestamp_format() {
        let ts = now_ts();
        assert_eq!(ts.len(), 24, "{ts}");
        assert!(ts.starts_with("20") && ts.ends_with('Z'));
    }
}
