//! Check fingerprints: a SHA-256 over the check definition and the content of
//! its input files, taken from the work tree, the index or a commit.

use crate::config::{Check, Config, PathMatcher};
use crate::process::{run_sh, run_sh_export, Output, Status};
use crate::repo::git;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const TOOL: &str = "vouch-fp-1";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const STDERR_TAIL: usize = 1024;
/// `CE_INTENT_TO_ADD` in the flags `git ls-files --debug` prints.
const INTENT_TO_ADD: u32 = 0x2000_0000;

/// Where the blob ids come from.
#[derive(Debug, Clone)]
pub enum Source {
    /// Content on disk, hashed as git would store it: tracked plus untracked,
    /// not ignored.
    Worktree,
    /// `git ls-files -s`, of `index_file` (an absolute path) when given.
    Index { index_file: Option<PathBuf> },
    /// `git ls-tree -r <rev>`, no checkout. `computed` commands run in
    /// `export_dir`, a plain export of the commit.
    Commit { rev: String, export_dir: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectFormat {
    Sha1,
    Sha256,
}

/// The object id git gives to `content` stored as a blob.
fn blob_id(fmt: ObjectFormat, content: &[u8]) -> String {
    let header = format!("blob {}\0", content.len());
    match fmt {
        ObjectFormat::Sha1 => {
            let mut h = sha1::Sha1::new();
            h.update(header.as_bytes());
            h.update(content);
            hex(&h.finalize())
        }
        ObjectFormat::Sha256 => {
            let mut h = Sha256::new();
            h.update(header.as_bytes());
            h.update(content);
            hex(&h.finalize())
        }
    }
}

/// The blob id of the file at `path`, read in full and hashed in this
/// process; `None` when it cannot be read or changes size while read (git then
/// decides). With `no_cr`, also `None` when the content has a CR byte (line
/// ending conversion could change it).
fn hash_file_in_process(fmt: ObjectFormat, path: &Path, no_cr: bool) -> Option<String> {
    fn feed<D: Digest>(mut h: D, mut f: std::fs::File, len: u64, no_cr: bool) -> Option<D> {
        use std::io::Read;
        h.update(format!("blob {len}\0").as_bytes());
        let mut buf = vec![0u8; 64 * 1024];
        let mut left = len;
        while left > 0 {
            let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = f.read(&mut buf[..want]).ok()?;
            if n == 0 {
                return None;
            }
            if no_cr && buf[..n].contains(&b'\r') {
                return None;
            }
            h.update(&buf[..n]);
            left -= n as u64;
        }
        // Longer than the header said: it changed under us.
        if f.read(&mut buf[..1]).ok()? != 0 {
            return None;
        }
        Some(h)
    }
    let f = std::fs::File::open(path).ok()?;
    let md = f.metadata().ok()?;
    if !md.is_file() {
        return None;
    }
    match fmt {
        ObjectFormat::Sha1 => {
            feed(sha1::Sha1::new(), f, md.len(), no_cr).map(|h| hex(&h.finalize()))
        }
        ObjectFormat::Sha256 => feed(Sha256::new(), f, md.len(), no_cr).map(|h| hex(&h.finalize())),
    }
}

/// Paths whose content git may convert on the way in.
#[derive(Default)]
struct Conversions {
    /// Filter, ident or encoding: only git can tell.
    hard: HashSet<String>,
    /// Line endings only (`text`, `eol`, `crlf`).
    eol: HashSet<String>,
}

/// `local[k]` is the id of `order[k]`; the result has `total` slots, empty
/// for every path without an id. A short `local` leaves slots empty; ids
/// never move to another path.
fn place_ids(total: usize, order: &[usize], local: Vec<Option<String>>) -> Vec<Option<String>> {
    let mut ids: Vec<Option<String>> = vec![None; total];
    for (&i, id) in order.iter().zip(local) {
        ids[i] = id;
    }
    ids
}

/// The ids when every slot has one; an error otherwise.
fn all_ids(ids: Vec<Option<String>>) -> Result<Vec<String>, String> {
    let n = ids.len();
    let found: Vec<String> = ids.into_iter().flatten().collect();
    if found.len() != n {
        return Err("a file has no object id".to_string());
    }
    Ok(found)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[derive(Debug, Clone)]
struct Entry {
    mode: String,
    /// Object id; empty for an untracked file.
    blob: String,
    skip_worktree: bool,
    intent_to_add: bool,
}

/// What repository config may do to content on the way into git.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConfigConversion {
    /// Nothing.
    None,
    /// Line endings only (`core.autocrlf`, `core.eol`): content without a
    /// CR byte is stored as it is.
    Eol,
    /// Unknown: git hashes every file.
    Unknown,
}

/// The files of a source, `core.fileMode`, and what config may convert.
type Listed = (BTreeMap<String, Entry>, bool, ConfigConversion);
type Triple = (String, String);
type Resolved = Result<Option<Triple>, String>;

/// A check's name and its fingerprint (or why there is none).
pub type CheckFingerprint = (String, Result<String, String>);

/// The parts of a fingerprint that depend on the config only, not on the check.
#[derive(Clone)]
pub struct Shared {
    global: Vec<u8>,
    env: Vec<u8>,
    versions: Vec<u8>,
    global_map: BTreeMap<String, String>,
    env_map: BTreeMap<String, String>,
    versions_map: BTreeMap<String, String>,
}

/// The components of one fingerprint, for the plan's reasons. Values are
/// digests or `<mode> <blob>`, never file content or environment values.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parts {
    pub def: String,
    pub files: BTreeMap<String, String>,
    pub global: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub versions: BTreeMap<String, String>,
}

/// What several fingerprinters of one audit can share: the output of a
/// `[versions]` command (it runs in the repository's root with the process
/// environment, so it does not depend on the commit judged) and the object
/// format. The key holds everything that can change the output: the root, the
/// command text and the timeout.
#[derive(Clone, Default)]
pub struct Memo {
    versions: std::sync::Arc<std::sync::Mutex<VersionCache>>,
    format: std::sync::Arc<std::sync::Mutex<HashMap<PathBuf, ObjectFormat>>>,
}

type VersionEntry = Result<(Status, Vec<u8>), String>;
type VersionCache = HashMap<(PathBuf, String, Duration), VersionEntry>;

fn lock_memo<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Computes fingerprints against one source; lists the files once.
pub struct Fingerprinter {
    memo: Option<Memo>,
    root: PathBuf,
    source: Source,
    fmt: ObjectFormat,
    /// `core.fileMode`: false takes the mode of a tracked file from the index.
    file_mode: bool,
    conversion: ConfigConversion,
    entries: BTreeMap<String, Entry>,
    resolved: HashMap<String, Resolved>,
    computed_dir: PathBuf,
    /// `computed_dir` is an export, a repository of its own.
    computed_in_export: bool,
    computed_cache: HashMap<String, Result<Vec<String>, String>>,
    env: HashMap<OsString, OsString>,
    command_timeout: Duration,
    /// Where `[versions]` commands run, when not in `root`.
    versions_dir: Option<PathBuf>,
    /// The root is an export: files are hashed with the original's git dir
    /// (filters, attributes) and the export as work tree.
    export_git_dir: Option<PathBuf>,
}

fn git_for(root: &Path, source: &Source) -> Command {
    let mut cmd = git(root);
    if let Source::Index {
        index_file: Some(f),
    } = source
    {
        cmd.env("GIT_INDEX_FILE", f);
    }
    cmd
}

fn run_git(root: &Path, source: &Source, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = git_for(root, source)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn object_format(root: &Path, source: &Source) -> Result<ObjectFormat, String> {
    let out = run_git(root, source, &["rev-parse", "--show-object-format"])?;
    match String::from_utf8_lossy(&out).trim() {
        "sha1" => Ok(ObjectFormat::Sha1),
        "sha256" => Ok(ObjectFormat::Sha256),
        other => Err(format!("unknown object format {other:?}")),
    }
}

/// Whether a fingerprint error comes from the `computed` command.
pub fn is_computed_error(e: &str) -> bool {
    e.starts_with("computed ")
}

fn utf8_path(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        format!(
            "path is not valid UTF-8: {}",
            String::from_utf8_lossy(bytes)
        )
    })
}

#[derive(Clone, Copy)]
enum Listing {
    /// `ls-files -s -z`; `tagged` adds `-t`; `strict` refuses unmerged entries.
    Files { tagged: bool, strict: bool },
    /// `ls-tree -r -z`.
    Tree,
}

/// Entries in git's order.
fn parse_listing(bytes: &[u8], kind: Listing) -> Result<Vec<(String, Entry)>, String> {
    let mut list = Vec::new();
    for rec in bytes.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("malformed git listing")?;
        let path = utf8_path(&rec[tab + 1..])?;
        let mut meta = String::from_utf8_lossy(&rec[..tab]).into_owned();
        let mut skip_worktree = false;
        if matches!(kind, Listing::Files { tagged: true, .. }) {
            // "<tag> " first; S (skip-worktree) in either case.
            skip_worktree = meta.starts_with('S') || meta.starts_with('s');
            meta = meta.get(2..).unwrap_or("").to_string();
        }
        let f: Vec<&str> = meta.split(' ').collect();
        if f.len() != 3 {
            return Err("malformed git listing".to_string());
        }
        let (mode, blob) = match kind {
            Listing::Tree => (f[0], f[2]),
            Listing::Files { strict, .. } => {
                if strict && f[2] != "0" {
                    return Err(format!("unmerged path in the index: {path}"));
                }
                (f[0], f[1])
            }
        };
        list.push((
            path,
            Entry {
                mode: mode.to_string(),
                blob: blob.to_string(),
                skip_worktree,
                intent_to_add: false,
            },
        ));
    }
    Ok(list)
}

/// Quote a path for `git hash-object --stdin-paths` when it needs it.
fn quote_path(p: &str) -> String {
    if !p.starts_with('"') && !p.chars().any(|c| c.is_control()) {
        return p.to_string();
    }
    let mut q = String::from("\"");
    for c in p.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            '\n' => q.push_str("\\n"),
            '\t' => q.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                q.push_str(&format!("\\{:03o}", c as u32))
            }
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

/// The last 3 non-empty lines of the last 1 KB of `bytes`, each cut to 200
/// characters, joined with ` / `.
fn tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(STDERR_TAIL);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..]
        .iter()
        .map(|l| crate::excerpt::one_line(l, 200))
        .collect::<Vec<_>>()
        .join(" / ")
}

enum Class {
    Absent,
    Done(Triple),
    /// A regular file to hash with git; the mode it has.
    Regular(String),
}

impl Fingerprinter {
    /// `root` is the top directory of the work tree.
    pub fn new(root: &Path, source: Source) -> Result<Fingerprinter, String> {
        Self::with_memo(root, source, None)
    }

    /// [`Fingerprinter::new`] sharing the `memo` of one audit.
    pub fn with_memo(
        root: &Path,
        source: Source,
        memo: Option<&Memo>,
    ) -> Result<Fingerprinter, String> {
        let format_of = |source: &Source| -> Result<ObjectFormat, String> {
            if let Some(m) = memo {
                if let Some(f) = lock_memo(&m.format).get(root) {
                    return Ok(*f);
                }
            }
            let f = object_format(root, source)?;
            if let Some(m) = memo {
                lock_memo(&m.format).insert(root.to_path_buf(), f);
            }
            Ok(f)
        };
        let (fmt, listing) = if matches!(source, Source::Index { .. }) {
            // The intent-to-add lookup needs the format first.
            let fmt = format_of(&source)?;
            (fmt, Self::list_entries(root, &source, Some(fmt))?)
        } else {
            let (fmt, listing) = std::thread::scope(|s| {
                let fmt = s.spawn(|| format_of(&source));
                let listing = Self::list_entries(root, &source, None);
                (
                    fmt.join()
                        .unwrap_or_else(|_| Err("git worker failed".into())),
                    listing,
                )
            });
            (fmt?, listing?)
        };
        let (entries, file_mode, conversion) = listing;
        let computed_dir = match &source {
            Source::Commit { export_dir, .. } => export_dir.clone(),
            _ => root.to_path_buf(),
        };
        let computed_in_export = matches!(source, Source::Commit { .. });
        Ok(Fingerprinter {
            root: root.to_path_buf(),
            source,
            fmt,
            file_mode,
            conversion,
            entries,
            resolved: HashMap::new(),
            computed_dir,
            computed_in_export,
            computed_cache: HashMap::new(),
            env: std::env::vars_os().collect(),
            command_timeout: COMMAND_TIMEOUT,
            memo: memo.cloned(),
            versions_dir: None,
            export_git_dir: None,
        })
    }

    /// Read the work tree again (files added, removed or changed since the
    /// listing) and drop every cached result; the shared part (`shared`) must
    /// be computed again afterwards. Does nothing for the index and a commit:
    /// they cannot change under a run.
    pub fn relist(&mut self) -> Result<(), String> {
        if !self.is_worktree() {
            return Ok(());
        }
        let (entries, file_mode, conversion) =
            Self::list_entries(&self.root, &self.source, Some(self.fmt))?;
        self.entries = entries;
        self.file_mode = file_mode;
        self.conversion = conversion;
        self.resolved.clear();
        self.computed_cache.clear();
        Ok(())
    }

    fn list_entries(
        root: &Path,
        source: &Source,
        fmt: Option<ObjectFormat>,
    ) -> Result<Listed, String> {
        let source = source.clone();
        let mut file_mode = true;
        let mut conversion = ConfigConversion::None;
        let list = match &source {
            Source::Worktree => {
                // Independent git processes: run them side by side.
                let (mode_out, conv_out, tracked, others) = std::thread::scope(|s| {
                    let tracked =
                        s.spawn(|| run_git(root, &source, &["ls-files", "-s", "-t", "-z"]));
                    let others = s.spawn(|| {
                        run_git(
                            root,
                            &source,
                            &["ls-files", "-z", "--others", "--exclude-standard"],
                        )
                    });
                    let conv = s.spawn(|| {
                        git(root)
                            .args([
                                "config",
                                "-z",
                                "--get-regexp",
                                r"^core\.(autocrlf|safecrlf|eol)$",
                            ])
                            .output()
                            .map_err(|e| format!("cannot run git: {e}"))
                    });
                    let mode_out = git(root)
                        .args(["config", "--type=bool", "--get", "core.fileMode"])
                        .output()
                        .map_err(|e| format!("cannot run git: {e}"));
                    let join = |h: std::thread::ScopedJoinHandle<'_, Result<Vec<u8>, String>>| {
                        h.join().unwrap_or_else(|_| Err("git worker failed".into()))
                    };
                    let conv = conv
                        .join()
                        .unwrap_or_else(|_| Err("git worker failed".into()));
                    (mode_out, conv, join(tracked), join(others))
                });
                let out = mode_out?;
                if out.status.success() {
                    file_mode = String::from_utf8_lossy(&out.stdout).trim() != "false";
                }
                // Line-ending settings change what git stores only for
                // content with a CR byte. `core.safecrlf` only warns or
                // refuses. A failed read means: git hashes every file.
                conversion = match conv_out {
                    Ok(o) => match o.status.code() {
                        Some(1) => ConfigConversion::None,
                        Some(0) => {
                            let eol =
                                o.stdout
                                    .split(|b| *b == 0)
                                    .filter(|e| !e.is_empty())
                                    .any(|e| {
                                        !e.eq_ignore_ascii_case(b"core.autocrlf\nfalse")
                                            && !e
                                                .to_ascii_lowercase()
                                                .starts_with(b"core.safecrlf\n")
                                    });
                            if eol {
                                ConfigConversion::Eol
                            } else {
                                ConfigConversion::None
                            }
                        }
                        _ => ConfigConversion::Unknown,
                    },
                    Err(_) => ConfigConversion::Unknown,
                };
                let mut l = parse_listing(
                    &tracked?,
                    Listing::Files {
                        tagged: true,
                        strict: false,
                    },
                )?;
                let others = others?;
                for p in others.split(|b| *b == 0).filter(|p| !p.is_empty()) {
                    // A nested repository is listed as a directory.
                    if p.ends_with(b"/") {
                        continue;
                    }
                    l.push((
                        utf8_path(p)?,
                        Entry {
                            mode: String::new(),
                            blob: String::new(),
                            skip_worktree: false,
                            intent_to_add: false,
                        },
                    ));
                }
                l
            }
            Source::Index { .. } => {
                let mut l = parse_listing(
                    &run_git(root, &source, &["ls-files", "-s", "-z"])?,
                    Listing::Files {
                        tagged: false,
                        strict: true,
                    },
                )?;
                let fmt = fmt.ok_or("object format unknown")?;
                mark_intent_to_add(root, &source, fmt, &mut l)?;
                l.retain(|(_, e)| !e.intent_to_add);
                l
            }
            Source::Commit { rev, .. } => {
                if rev.starts_with('-') {
                    return Err(format!("invalid commit {rev:?}"));
                }
                parse_listing(
                    &run_git(root, &source, &["ls-tree", "-r", "-z", rev])?,
                    Listing::Tree,
                )?
            }
        };
        let mut entries = BTreeMap::new();
        for (p, e) in list {
            // A tracked entry wins over the untracked listing of the same path.
            entries.entry(p).or_insert(e);
        }
        Ok((entries, file_mode, conversion))
    }

    /// Replace the environment `[env]` reads (default: this process's).
    pub fn with_env(mut self, env: HashMap<OsString, OsString>) -> Fingerprinter {
        self.env = env;
        self
    }

    /// Run the `computed` commands in `dir`, an export of this source (a
    /// repository of its own) and not in the work tree.
    pub fn with_export(mut self, dir: &Path) -> Fingerprinter {
        self.computed_dir = dir.to_path_buf();
        self.computed_in_export = true;
        self
    }

    /// The root is an export (a repository of its own) of `git_dir`'s
    /// repository: hash its files with `GIT_DIR` that and the export as
    /// `GIT_WORK_TREE`, so a clean filter finds what it reads there.
    pub fn with_export_git_dir(mut self, git_dir: &Path) -> Fingerprinter {
        self.export_git_dir = Some(git_dir.to_path_buf());
        self
    }

    /// A git call that reads the files of the root.
    fn git_files(&self) -> Command {
        let mut c = git(&self.root);
        if let Some(g) = &self.export_git_dir {
            // The export's own index, so the original's live index is neither
            // read nor refreshed.
            c.env("GIT_DIR", g)
                .env("GIT_WORK_TREE", &self.root)
                .env("GIT_INDEX_FILE", self.root.join(".git/index"))
                .args(["-c", "core.splitIndex=false", "-c", "core.fsmonitor=false"]);
        }
        c
    }

    /// Run the `[versions]` commands in `dir` (the top directory of the
    /// original work tree) and not in the root of this source.
    pub fn with_versions_dir(mut self, dir: &Path) -> Fingerprinter {
        self.versions_dir = Some(dir.to_path_buf());
        self
    }

    /// Replace the timeout of `computed` and `[versions]` commands.
    pub fn with_command_timeout(mut self, t: Duration) -> Fingerprinter {
        self.command_timeout = t;
        self
    }

    fn is_worktree(&self) -> bool {
        matches!(self.source, Source::Worktree)
    }

    fn classify(&self, path: &str, entry: &Entry) -> Result<Class, String> {
        let full = self.root.join(path);
        let md = match std::fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                // A skip-worktree file is meant to be missing: the index has it.
                return Ok(if entry.skip_worktree && !entry.mode.is_empty() {
                    Class::Done((entry.mode.clone(), entry.blob.clone()))
                } else {
                    Class::Absent
                });
            }
            Err(e) => return Err(format!("cannot read {path}: {e}")),
        };
        let ft = md.file_type();
        if ft.is_symlink() {
            let target =
                std::fs::read_link(&full).map_err(|e| format!("cannot read {path}: {e}"))?;
            let id = blob_id(self.fmt, target.as_os_str().as_bytes());
            return Ok(Class::Done(("120000".to_string(), id)));
        }
        if ft.is_dir() {
            if entry.mode != "160000" {
                return Ok(Class::Absent);
            }
            if !full.join(".git").exists() {
                // Not checked out: the recorded commit.
                return Ok(Class::Done(("160000".to_string(), entry.blob.clone())));
            }
            let status = git(&full)
                .args(["status", "--porcelain"])
                .output()
                .map_err(|e| format!("cannot run git: {e}"))?;
            if !status.status.success() || !status.stdout.is_empty() {
                return Err(format!("submodule {path} has uncommitted changes"));
            }
            let head = git(&full)
                .args(["rev-parse", "--verify", "HEAD"])
                .output()
                .map_err(|e| format!("cannot run git: {e}"))?;
            if !head.status.success() {
                return Err(format!("submodule {path} has no checked-out commit"));
            }
            let id = String::from_utf8_lossy(&head.stdout).trim().to_string();
            return Ok(Class::Done(("160000".to_string(), id)));
        }
        if !ft.is_file() {
            return Ok(Class::Absent);
        }
        let tracked_mode = matches!(entry.mode.as_str(), "100644" | "100755");
        let mode = if !self.file_mode && tracked_mode {
            entry.mode.clone()
        } else if md.permissions().mode() & 0o100 != 0 {
            "100755".to_string()
        } else {
            "100644".to_string()
        };
        Ok(Class::Regular(mode))
    }

    /// Object ids git gives to the files at `paths` (attributes and clean
    /// filters applied), in order.
    ///
    /// A file no attribute or config can convert is hashed here, byte for byte
    /// as git stores it; so is a file that only line ending handling could
    /// convert, when it has no CR byte. Every other file (and any file this
    /// cannot read in full) goes to git.
    fn hash_files(&self, paths: &[&str]) -> Result<Vec<String>, String> {
        let mut ids = self.hash_in_process(paths);
        let rest: Vec<usize> = (0..paths.len()).filter(|&i| ids[i].is_none()).collect();
        if !rest.is_empty() {
            let names: Vec<&str> = rest.iter().map(|&i| paths[i]).collect();
            let from_git = self.hash_files_git(&names)?;
            if from_git.len() != rest.len() {
                return Err("git hash-object returned a wrong number of ids".to_string());
            }
            for (&i, id) in rest.iter().zip(from_git) {
                ids[i] = Some(id);
            }
        }
        all_ids(ids)
    }

    /// The ids of the `paths` hashed here, in order; empty for each one left
    /// to git.
    fn hash_in_process(&self, paths: &[&str]) -> Vec<Option<String>> {
        let none = || vec![None; paths.len()];
        if self.conversion == ConfigConversion::Unknown {
            return none();
        }
        let Ok(conv) = self.converted_paths(paths) else {
            return none();
        };
        // (index, content must have no CR)
        let plain: Vec<(usize, bool)> = (0..paths.len())
            .filter(|&i| !conv.hard.contains(paths[i]))
            .map(|i| {
                let eol = self.conversion == ConfigConversion::Eol || conv.eol.contains(paths[i]);
                (i, eol)
            })
            .collect();
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
            .min(plain.len() / 50)
            .max(1);
        let size = plain.len().div_ceil(workers).max(1);
        let fmt = self.fmt;
        let root = &self.root;
        let local: Vec<Option<String>> = std::thread::scope(|s| {
            let handles: Vec<_> = plain
                .chunks(size)
                .map(|c| {
                    let h = s.spawn(move || {
                        c.iter()
                            .map(|&(i, no_cr)| {
                                hash_file_in_process(fmt, &root.join(paths[i]), no_cr)
                            })
                            .collect::<Vec<_>>()
                    });
                    (h, c.len())
                })
                .collect();
            handles
                .into_iter()
                // A failed worker gives no ids for its chunk, never fewer.
                .flat_map(|(h, n)| h.join().unwrap_or_else(|_| vec![None; n]))
                .collect()
        });
        let order: Vec<usize> = plain.iter().map(|&(i, _)| i).collect();
        place_ids(paths.len(), &order, local)
    }

    /// The `paths` that carry an attribute which can change content on the
    /// way into git (anything set to other than unspecified or unset). One
    /// `git check-attr` for all of them; an error means: ask git for all.
    fn converted_paths(&self, paths: &[&str]) -> Result<Conversions, String> {
        const ATTRS: [&str; 6] = [
            "filter",
            "text",
            "eol",
            "ident",
            "working-tree-encoding",
            "crlf",
        ];
        let mut child = self
            .git_files()
            .args(["check-attr", "-z", "--stdin"])
            .args(ATTRS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let input: Vec<u8> = paths
            .iter()
            .flat_map(|p| p.bytes().chain(std::iter::once(0)))
            .collect();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child
            .wait_with_output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let _ = writer.join();
        if !out.status.success() {
            return Err("git check-attr failed".to_string());
        }
        let fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        // path, attribute, value; then an empty tail after the last NUL.
        if fields.len() != paths.len() * ATTRS.len() * 3 + 1 {
            return Err("git check-attr returned an unexpected answer".to_string());
        }
        let mut conv = Conversions::default();
        let (triples, _) = fields.as_chunks::<3>();
        for [path, attr, value] in triples {
            if *value == b"unspecified" || *value == b"unset" {
                continue;
            }
            let path = String::from_utf8_lossy(path).into_owned();
            match *attr {
                b"text" | b"eol" | b"crlf" => conv.eol.insert(path),
                _ => conv.hard.insert(path),
            };
        }
        Ok(conv)
    }

    fn hash_files_git(&self, paths: &[&str]) -> Result<Vec<String>, String> {
        // Looking up attributes dominates; several git processes share the work.
        const CHUNK_MIN: usize = 200;
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8)
            .min(paths.len() / CHUNK_MIN)
            .max(1);
        if workers == 1 {
            return self.hash_chunk(paths);
        }
        let size = paths.len().div_ceil(workers);
        let parts: Vec<Result<Vec<String>, String>> = std::thread::scope(|s| {
            let handles: Vec<_> = paths
                .chunks(size)
                .map(|c| s.spawn(|| self.hash_chunk(c)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("hash worker failed".into()))
                })
                .collect()
        });
        let mut ids = Vec::with_capacity(paths.len());
        for p in parts {
            ids.extend(p?);
        }
        Ok(ids)
    }

    fn hash_chunk(&self, paths: &[&str]) -> Result<Vec<String>, String> {
        let mut child = self
            .git_files()
            .args(["hash-object", "--stdin-paths"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let input: Vec<u8> = paths
            .iter()
            .flat_map(|p| {
                let mut l = quote_path(p).into_bytes();
                l.push(b'\n');
                l
            })
            .collect();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child
            .wait_with_output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let _ = writer.join();
        if !out.status.success() {
            return Err(format!(
                "git hash-object failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        if ids.len() != paths.len() {
            return Err("git hash-object returned a wrong number of ids".to_string());
        }
        Ok(ids)
    }

    /// Read the work tree files `paths` that are not resolved yet.
    fn resolve_batch(&mut self, paths: &[String]) {
        let mut todo: Vec<(String, String)> = Vec::new();
        for p in paths {
            if self.resolved.contains_key(p) {
                continue;
            }
            let Some(entry) = self.entries.get(p).cloned() else {
                continue;
            };
            match self.classify(p, &entry) {
                Ok(Class::Absent) => {
                    self.resolved.insert(p.clone(), Ok(None));
                }
                Ok(Class::Done(t)) => {
                    self.resolved.insert(p.clone(), Ok(Some(t)));
                }
                Ok(Class::Regular(mode)) => todo.push((p.clone(), mode)),
                Err(e) => {
                    self.resolved.insert(p.clone(), Err(e));
                }
            }
        }
        if todo.is_empty() {
            return;
        }
        let names: Vec<&str> = todo.iter().map(|(p, _)| p.as_str()).collect();
        let results: Vec<Result<String, String>> = match self.hash_files(&names) {
            Ok(ids) if ids.len() == names.len() => ids.into_iter().map(Ok).collect(),
            // One unreadable file must not hide the others; a wrong count of
            // ids is never matched up by position.
            _ => names
                .iter()
                .map(|p| {
                    self.hash_files_git(&[p])
                        .and_then(|v| v.into_iter().next().ok_or_else(|| "no object id".into()))
                        .map_err(|e| format!("cannot hash {p}: {e}"))
                })
                .collect(),
        };
        for ((p, mode), r) in todo.into_iter().zip(results) {
            let v = match r {
                Ok(id) => Ok(Some((mode, id))),
                // Gone between listing and hashing.
                Err(_) if std::fs::symlink_metadata(self.root.join(&p)).is_err() => Ok(None),
                Err(e) => Err(e),
            };
            self.resolved.insert(p, v);
        }
    }

    fn lookup(&self, path: &str) -> Resolved {
        if self.is_worktree() {
            return match self.resolved.get(path) {
                Some(r) => r.clone(),
                None => Ok(None),
            };
        }
        Ok(self
            .entries
            .get(path)
            .map(|e| (e.mode.clone(), e.blob.clone())))
    }

    /// The `<mode> <blob>` of each of `paths` that exists, by path.
    fn file_map(&mut self, paths: &[String]) -> Result<BTreeMap<String, String>, String> {
        if self.is_worktree() {
            self.resolve_batch(paths);
        }
        let mut found = BTreeMap::new();
        for p in paths {
            if let Some((mode, blob)) = self.lookup(p)? {
                found.insert(p.clone(), format!("{mode} {blob}"));
            }
        }
        Ok(found)
    }

    /// Encode the sorted triples of `paths` as list entries.
    fn encode_files(&mut self, paths: &[String]) -> Result<Vec<u8>, String> {
        Ok(encode_map(&self.file_map(paths)?))
    }

    fn matching(&self, patterns: &[String]) -> Result<Vec<String>, String> {
        let m = PathMatcher::new(patterns)?;
        Ok(self
            .entries
            .keys()
            .filter(|p| m.is_match(p))
            .cloned()
            .collect())
    }

    /// The config-level inputs: `[global]`, `[env]`, `[versions]`.
    pub fn shared(&mut self, cfg: &Config) -> Result<Shared, String> {
        let paths = self.matching(&cfg.global.inputs)?;
        let global_map = self.file_map(&paths)?;
        let global = encode_map(&global_map);

        let mut env_map = BTreeMap::new();
        let mut env = Vec::new();
        let names: std::collections::BTreeSet<&String> = cfg.env.keys().collect();
        for name in names {
            let mut e = Vec::new();
            match self.env.get(&OsString::from(name)) {
                Some(v) => {
                    e.extend_from_slice(name.as_bytes());
                    e.push(b'=');
                    e.extend_from_slice(v.as_bytes());
                }
                None => e.extend_from_slice(format!("{name} unset").as_bytes()),
            }
            entry(&mut env, &e);
            env_map.insert(name.clone(), digest_hex(&e));
        }

        let mut versions_map = BTreeMap::new();
        let mut versions = Vec::new();
        for (name, cmd) in &cfg.versions {
            // Output and failure have different framing tags, so no output
            // can produce the bytes of a failure.
            let vdir = self.versions_dir.as_ref().unwrap_or(&self.root);
            let key = (vdir.clone(), cmd.clone(), self.command_timeout);
            let cached = self
                .memo
                .as_ref()
                .and_then(|m| lock_memo(&m.versions).get(&key).cloned());
            let result = match cached {
                Some(r) => r,
                None => {
                    let r =
                        run_sh(cmd, vdir, self.command_timeout, true).map(|o| (o.status, o.stdout));
                    if let Some(m) = &self.memo {
                        lock_memo(&m.versions).insert(key, r.clone());
                    }
                    r
                }
            };
            let (status, stdout) = result?;
            let e = match status {
                Status::Exit(0) => {
                    let mut out = stdout;
                    while out.last().is_some_and(|b| b.is_ascii_whitespace()) {
                        out.pop();
                    }
                    let mut e = format!("version {name}=").into_bytes();
                    e.extend_from_slice(&out);
                    e
                }
                Status::Exit(c) => format!("version-fail {name} exit {c}").into_bytes(),
                Status::Signal(n) => format!("version-fail {name} signal {n}").into_bytes(),
                Status::Timeout => format!("version-fail {name} exit timeout").into_bytes(),
            };
            entry(&mut versions, &e);
            versions_map.insert(name.clone(), digest_hex(&e));
        }
        Ok(Shared {
            global,
            env,
            versions,
            global_map,
            env_map,
            versions_map,
        })
    }

    /// Paths printed by a `computed` command that are known to the source.
    fn computed_paths(&mut self, cmd: &str) -> Result<Vec<String>, String> {
        if let Some(r) = self.computed_cache.get(cmd) {
            return r.clone();
        }
        // Every error of a `computed` command starts with `computed `.
        let r = self.run_computed(cmd).map_err(|e| {
            if is_computed_error(&e) {
                e
            } else {
                format!("computed failed: {e}")
            }
        });
        self.computed_cache.insert(cmd.to_string(), r.clone());
        r
    }

    fn run_computed(&self, cmd: &str) -> Result<Vec<String>, String> {
        let o: Output = if self.computed_in_export {
            run_sh_export(cmd, &self.computed_dir, self.command_timeout)?
        } else {
            run_sh(cmd, &self.computed_dir, self.command_timeout, false)?
        };
        match o.status {
            Status::Exit(0) => {}
            Status::Exit(c) => {
                return Err(format!("computed failed (exit {c}): {}", tail(&o.stderr)))
            }
            Status::Signal(n) => {
                return Err(format!("computed failed (signal {n}): {}", tail(&o.stderr)))
            }
            Status::Timeout => {
                return Err(format!(
                    "computed failed (timeout after {}s): {}",
                    self.command_timeout.as_secs(),
                    tail(&o.stderr)
                ))
            }
        }
        let mut paths = Vec::new();
        for raw in o.stdout.split(|b| *b == b'\n') {
            let line = utf8_path(raw)?;
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let rel = line.strip_prefix("./").unwrap_or(line);
            let bad = |why: &str| Err(format!("computed printed {line:?}: {why}"));
            if rel.starts_with('/') {
                return bad("an absolute path");
            }
            if rel.split('/').any(|s| matches!(s, "" | "." | "..")) {
                return bad("not a plain repository-relative path");
            }
            if self.entries.contains_key(rel) {
                paths.push(rel.to_string());
                continue;
            }
            let dir_prefix = format!("{rel}/");
            if self
                .entries
                .range(dir_prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&dir_prefix))
            {
                return bad("a directory");
            }
            let mut anc = String::new();
            for seg in rel.split('/').take(rel.split('/').count() - 1) {
                if !anc.is_empty() {
                    anc.push('/');
                }
                anc.push_str(seg);
                if self.entries.get(&anc).is_some_and(|e| e.mode == "160000") {
                    return bad("below a submodule");
                }
            }
            if std::fs::symlink_metadata(self.computed_dir.join(rel))
                .is_ok_and(|m| m.file_type().is_dir())
            {
                return bad("a directory");
            }
            // A valid path the source does not have (ignored or deleted): omitted.
        }
        Ok(paths)
    }

    /// The fingerprint of `check`: 64 lowercase hex characters.
    pub fn check(&mut self, shared: &Shared, check: &Check) -> Result<String, String> {
        let mut paths = self.matching(&check.inputs)?;
        if let Some(cmd) = &check.computed {
            paths.extend(self.computed_paths(cmd)?);
        }
        let files = self.encode_files(&paths)?;

        let mut stream = Vec::new();
        field(&mut stream, "tool", TOOL.as_bytes());
        field(&mut stream, "def", definition(check).as_bytes());
        field(&mut stream, "global", &shared.global);
        field(&mut stream, "files", &files);
        field(&mut stream, "env", &shared.env);
        field(&mut stream, "versions", &shared.versions);
        Ok(hex(&Sha256::digest(&stream)))
    }

    /// The components `check` hashes, from the same listing as `check`.
    pub fn parts(&mut self, shared: &Shared, check: &Check) -> Result<Parts, String> {
        let mut paths = self.matching(&check.inputs)?;
        if let Some(cmd) = &check.computed {
            paths.extend(self.computed_paths(cmd)?);
        }
        Ok(Parts {
            def: digest_hex(definition(check).as_bytes()),
            files: self.file_map(&paths)?,
            global: shared.global_map.clone(),
            env: shared.env_map.clone(),
            versions: shared.versions_map.clone(),
        })
    }

    /// Fingerprints of all checks of `cfg`, in declaration order. An error of
    /// one check (a failing `computed`) is that check's result only.
    pub fn all(&mut self, cfg: &Config) -> Result<Vec<CheckFingerprint>, String> {
        let shared = self.shared(cfg)?;
        Ok(cfg
            .check
            .iter()
            .map(|(name, c)| (name.clone(), self.check(&shared, c)))
            .collect())
    }
}

/// Mark the entries of `list` that are intent-to-add. Only an entry with the
/// empty blob can be one, so the extra git call is rare.
fn mark_intent_to_add(
    root: &Path,
    source: &Source,
    fmt: ObjectFormat,
    list: &mut [(String, Entry)],
) -> Result<(), String> {
    let empty = blob_id(fmt, b"");
    if !list.iter().any(|(_, e)| e.blob == empty) {
        return Ok(());
    }
    // One entry line (paths with a newline are quoted), then its debug lines.
    let out = run_git(root, source, &["ls-files", "-s", "--debug"])?;
    let text = String::from_utf8_lossy(&out);
    let mut idx: Option<usize> = None;
    let mut next = 0;
    for line in text.lines() {
        if line.starts_with(|c: char| c.is_ascii_digit()) {
            idx = Some(next);
            next += 1;
        } else if let (Some(i), Some(pos)) = (idx, line.find("flags:")) {
            let flags = u32::from_str_radix(line[pos + 6..].trim(), 16).unwrap_or(0);
            if flags & INTENT_TO_ADD != 0 {
                list.get_mut(i)
                    .ok_or("malformed git listing")?
                    .1
                    .intent_to_add = true;
            }
        }
    }
    if next != list.len() {
        return Err("malformed git listing".to_string());
    }
    Ok(())
}

/// The list entries `<mode> <blob> <path>` of a file map, sorted by path.
fn encode_map(map: &BTreeMap<String, String>) -> Vec<u8> {
    let mut out = Vec::new();
    for (p, mb) in map {
        entry(&mut out, format!("{mb} {p}").as_bytes());
    }
    out
}

fn digest_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// `<tag> <length> <bytes>\n`
fn field(out: &mut Vec<u8>, tag: &str, bytes: &[u8]) {
    out.extend_from_slice(format!("{tag} {} ", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.push(b'\n');
}

/// A list element: `<length> <bytes>\n`, so no content can pose as another element.
fn entry(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(format!("{} ", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.push(b'\n');
}

/// The resolved definition as JSON: sorted keys, no whitespace.
pub(crate) fn definition(check: &Check) -> String {
    let mut m: BTreeMap<&str, serde_json::Value> = BTreeMap::new();
    m.insert("run", serde_json::json!(check.run));
    m.insert("inputs", serde_json::json!(check.inputs));
    m.insert("computed", serde_json::json!(check.computed));
    m.insert("findings_exit", serde_json::json!(check.findings_exit));
    serde_json::to_string(&m).expect("a map of JSON values serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TestRepo {
        dir: tempfile::TempDir,
    }

    impl TestRepo {
        fn new() -> TestRepo {
            TestRepo::with_format("sha1")
        }

        fn with_format(fmt: &str) -> TestRepo {
            let dir = tempfile::tempdir().unwrap();
            let r = TestRepo { dir };
            r.git(&[
                "init",
                "-q",
                "--initial-branch=main",
                &format!("--object-format={fmt}"),
            ]);
            r
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn git_env(&self, args: &[&str], envs: &[(&str, &Path)]) -> String {
            let mut c = Command::new("git");
            c.arg("-C")
                .arg(self.root())
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.excludesFile=/dev/null",
                    "-c",
                    "protocol.file.allow=always",
                ])
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1");
            for (k, v) in envs {
                c.env(k, v);
            }
            let out = c.output().unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        fn git(&self, args: &[&str]) -> String {
            self.git_env(args, &[])
        }

        fn write(&self, path: &str, content: &str) {
            let p = self.root().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }

        fn commit_all(&self) -> String {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", "c", "--allow-empty"]);
            self.git(&["rev-parse", "HEAD"])
        }

        /// A plain export of `commit` (temporary index plus checkout-index).
        fn export(&self, commit: &str) -> tempfile::TempDir {
            let idx = tempfile::tempdir().unwrap();
            let idx_file = idx.path().join("index");
            self.git_env(&["read-tree", commit], &[("GIT_INDEX_FILE", &idx_file)]);
            let out = tempfile::tempdir().unwrap();
            let prefix = format!("--prefix={}/", out.path().display());
            self.git_env(
                &["checkout-index", "-a", &prefix],
                &[("GIT_INDEX_FILE", &idx_file)],
            );
            out
        }

        fn fp_full(
            &self,
            source: Source,
            toml: &str,
            check: &str,
            env: &[(&str, &str)],
            timeout: Option<Duration>,
        ) -> Result<String, String> {
            let cfg = Config::parse(toml).unwrap();
            let map = env
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect();
            let mut f = Fingerprinter::new(self.root(), source)?.with_env(map);
            if let Some(t) = timeout {
                f = f.with_command_timeout(t);
            }
            let shared = f.shared(&cfg)?;
            f.check(&shared, &cfg.check[check])
        }

        fn fp_of(&self, source: Source, toml: &str, check: &str) -> Result<String, String> {
            self.fp_full(source, toml, check, &[], None)
        }

        fn wt(&self, toml: &str) -> String {
            self.fp_of(Source::Worktree, toml, "a").unwrap()
        }

        fn idx(&self, toml: &str) -> String {
            self.fp_of(Source::Index { index_file: None }, toml, "a")
                .unwrap()
        }

        fn at(&self, commit: &str, toml: &str) -> String {
            let export = self.export(commit);
            self.fp_of(
                Source::Commit {
                    rev: commit.to_string(),
                    export_dir: export.path().to_path_buf(),
                },
                toml,
                "a",
            )
            .unwrap()
        }
    }

    const CFG: &str = "[check.a]\nrun = \"true\"\ninputs = [\"src/**/*.rs\", \"x.txt\"]\n";

    fn base() -> TestRepo {
        let r = TestRepo::new();
        r.write("src/lib.rs", "lib");
        r.write("src/deep/er/m.rs", "m");
        r.write("x.txt", "x");
        r.write("other.md", "o");
        r.commit_all();
        r
    }

    #[test]
    fn same_content_same_fingerprint_from_every_source() {
        let r = base();
        let c = r.git(&["rev-parse", "HEAD"]);
        let w = r.wt(CFG);
        assert_eq!(w.len(), 64);
        assert_eq!(r.idx(CFG), w);
        assert_eq!(r.at(&c, CFG), w);
    }

    #[test]
    fn fingerprint_of_a_fixed_tree_is_pinned() {
        let r = base();
        assert_eq!(
            r.wt(CFG),
            "1bf9f9ba3633a5c5e82074d925c6b0e61e0841f41044638aecab01e3ca99135c"
        );
    }

    #[test]
    fn older_commit_differs_and_matches_a_checkout_of_it() {
        let r = base();
        let old = r.git(&["rev-parse", "HEAD"]);
        r.write("src/lib.rs", "newer");
        let new = r.commit_all();
        assert_ne!(r.at(&old, CFG), r.at(&new, CFG));
        assert_eq!(r.at(&new, CFG), r.wt(CFG));
        // The same content in a clone checked out at the old commit.
        let clone = tempfile::tempdir().unwrap();
        let dest = clone.path().join("c");
        r.git(&[
            "clone",
            "-q",
            r.root().to_str().unwrap(),
            dest.to_str().unwrap(),
        ]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&dest)
            .args(["checkout", "-q", &old])
            .output()
            .unwrap();
        assert!(out.status.success());
        let mut f = Fingerprinter::new(&dest, Source::Worktree).unwrap();
        let cfg = Config::parse(CFG).unwrap();
        let s = f.shared(&cfg).unwrap();
        assert_eq!(f.check(&s, &cfg.check["a"]).unwrap(), r.at(&old, CFG));
    }

    #[test]
    fn sha256_repository_matches_git_blob_ids() {
        let r = TestRepo::with_format("sha256");
        r.write("src/lib.rs", "hello sha256\n");
        let id = r.git(&["hash-object", "src/lib.rs"]);
        assert_eq!(id.len(), 64);
        assert_eq!(blob_id(ObjectFormat::Sha256, b"hello sha256\n"), id);
        r.write("x.txt", "x");
        let c = r.commit_all();
        let w = r.wt(CFG);
        assert_eq!(r.idx(CFG), w);
        assert_eq!(r.at(&c, CFG), w);
    }

    /// Blob ids vouch reads from the work tree for `paths`, and what `git add`
    /// stores for them; the set of paths vouch leaves to git.
    fn work_tree_ids_vs_git(
        r: &TestRepo,
        paths: &[&str],
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        r.git(&["add", "-A"]);
        let staged = r.git(&["ls-files", "-s"]);
        let expected: Vec<String> = paths
            .iter()
            .map(|p| {
                staged
                    .lines()
                    .find(|l| l.ends_with(&format!("\t{p}")))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap()
                    .to_string()
            })
            .collect();
        let mut f = Fingerprinter::new(r.root(), Source::Worktree).unwrap();
        let owned: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        let map = f.file_map(&owned).unwrap();
        let got: Vec<String> = paths
            .iter()
            .map(|p| map[*p].split(' ').nth(1).unwrap().to_string())
            .collect();
        let names: Vec<&str> = paths.to_vec();
        let mut left: Vec<String> = f
            .hash_in_process(&names)
            .iter()
            .zip(&names)
            .filter(|(id, _)| id.is_none())
            .map(|(_, p)| p.to_string())
            .collect();
        left.sort();
        (got, expected, left)
    }

    fn plain_files(r: &TestRepo) -> Vec<&'static str> {
        r.write("plain.txt", "hello\n");
        fs::write(r.root().join("empty"), b"").unwrap();
        fs::write(r.root().join("bin.dat"), [0u8, 159, 146, 150, 0, 255]).unwrap();
        fs::write(r.root().join("crlf.txt"), b"a\r\nb\r\n").unwrap();
        fs::write(r.root().join("run.sh"), b"#!/bin/sh\n").unwrap();
        let mut perm = fs::metadata(r.root().join("run.sh")).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(r.root().join("run.sh"), perm).unwrap();
        std::os::unix::fs::symlink("plain.txt", r.root().join("link")).unwrap();
        vec![
            "plain.txt",
            "empty",
            "bin.dat",
            "crlf.txt",
            "run.sh",
            "link",
        ]
    }

    #[test]
    fn in_process_blob_ids_equal_git_for_plain_files() {
        for fmt in ["sha1", "sha256"] {
            let r = TestRepo::with_format(fmt);
            let paths = plain_files(&r);
            let (got, expected, left) = work_tree_ids_vs_git(&r, &paths);
            assert_eq!(got, expected, "{fmt}");
            assert!(left.is_empty(), "{fmt}: {left:?}");
        }
    }

    #[test]
    fn files_with_conversion_attributes_are_left_to_git() {
        let r = TestRepo::new();
        r.write(
            ".gitattributes",
            "auto.txt text=auto\nup.f filter=up\nid.i ident\nenc.e working-tree-encoding=UTF-16\nnotext.n -text\nlf.eol eol=lf\nold.crlf crlf\n",
        );
        fs::write(
            r.root().join(".git/info/attributes"),
            "info.txt text eol=crlf\n",
        )
        .unwrap();
        r.git(&["config", "filter.up.clean", "tr a-z A-Z"]);
        fs::write(r.root().join("auto.txt"), b"a\r\nb\r\n").unwrap();
        r.write("up.f", "shout\n");
        r.write("id.i", "$Id$\n");
        r.write("notext.n", "a\r\nb\r\n");
        r.write("plain.txt", "p\n");
        fs::write(r.root().join("lf.eol"), b"a\r\nb\r\n").unwrap();
        fs::write(r.root().join("old.crlf"), b"a\r\nb\r\n").unwrap();
        fs::write(r.root().join("info.txt"), b"a\r\nb\r\n").unwrap();
        // UTF-16 with a byte order mark: "hi\n".
        fs::write(
            r.root().join("enc.e"),
            [0xFFu8, 0xFE, b'h', 0, b'i', 0, b'\n', 0],
        )
        .unwrap();
        let paths = [
            "auto.txt",
            "up.f",
            "id.i",
            "notext.n",
            "plain.txt",
            "lf.eol",
            "old.crlf",
            "info.txt",
            "enc.e",
        ];
        let (got, expected, left) = work_tree_ids_vs_git(&r, &paths);
        assert_eq!(got, expected);
        assert_eq!(
            left,
            ["auto.txt", "enc.e", "id.i", "info.txt", "lf.eol", "old.crlf", "up.f"]
        );
        // The converted ones differ from their raw content.
        assert_ne!(got[0], blob_id(ObjectFormat::Sha1, b"a\r\nb\r\n"));
        assert_ne!(got[1], blob_id(ObjectFormat::Sha1, b"shout\n"));
    }

    #[test]
    fn line_ending_conversion_only_matters_with_a_cr_byte() {
        // (config key, value, attributes): LF-only files are hashed here, files
        // with a CR go to git; both agree with git.
        for (key, val, attrs) in [
            ("core.autocrlf", "true", ""),
            ("core.autocrlf", "input", ""),
            ("core.eol", "crlf", "* text=auto\n"),
            ("core.safecrlf", "warn", "* text=auto\n"),
            ("core.autocrlf", "false", "* text=auto\n"),
            ("user.name", "x", "* text=auto\n"),
            ("user.name", "x", "* text eol=crlf\n"),
        ] {
            let r = TestRepo::new();
            r.git(&["config", key, val]);
            r.write(".gitattributes", attrs);
            r.write("lf.txt", "a\nb\n");
            fs::write(r.root().join("crlf.txt"), b"a\r\nb\r\n").unwrap();
            fs::write(r.root().join("lone.txt"), b"a\rb\n").unwrap();
            let (got, expected, left) =
                work_tree_ids_vs_git(&r, &["lf.txt", "crlf.txt", "lone.txt"]);
            assert_eq!(got, expected, "{key}={val} {attrs:?}");
            let eol =
                attrs.contains("text") || val == "true" || val == "input" || key == "core.eol";
            let want: &[&str] = if eol { &["crlf.txt", "lone.txt"] } else { &[] };
            assert_eq!(left, want, "{key}={val} {attrs:?}");
        }
    }

    #[test]
    fn config_conversion_kinds() {
        for (key, val, want) in [
            ("core.autocrlf", "true", ConfigConversion::Eol),
            ("core.autocrlf", "input", ConfigConversion::Eol),
            ("core.autocrlf", "false", ConfigConversion::None),
            ("core.eol", "crlf", ConfigConversion::Eol),
            ("core.safecrlf", "warn", ConfigConversion::None),
        ] {
            let r = TestRepo::new();
            r.git(&["config", key, val]);
            let f = Fingerprinter::new(r.root(), Source::Worktree).unwrap();
            assert_eq!(f.conversion, want, "{key}={val}");
        }
    }

    #[test]
    fn missing_or_short_ids_are_never_shifted_or_dropped() {
        let id = |s: &str| Some(s.to_string());
        // A short answer leaves the last slots empty; ids stay with their path.
        let placed = place_ids(4, &[0, 2, 3], vec![id("a"), id("b")]);
        assert_eq!(placed, [id("a"), None, id("b"), None]);
        // A failed worker (all empty for its chunk) leaves its paths empty.
        let placed = place_ids(3, &[0, 1, 2], vec![id("a"), None, None]);
        assert_eq!(placed, [id("a"), None, None]);
        // Only a complete answer passes.
        assert!(all_ids(placed).is_err());
        assert_eq!(
            all_ids(vec![id("a"), id("b")]).unwrap(),
            ["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn sha1_blob_ids_match_git() {
        let r = TestRepo::new();
        r.write("f", "abc\n");
        assert_eq!(
            blob_id(ObjectFormat::Sha1, b"abc\n"),
            r.git(&["hash-object", "f"])
        );
    }

    #[test]
    fn edit_add_delete_of_matched_file_changes_it_unmatched_does_not() {
        let r = base();
        let w0 = r.wt(CFG);
        r.write("other.md", "changed");
        assert_eq!(r.wt(CFG), w0, "unmatched edit");
        r.write("src/deep/er/m.rs", "edited");
        let w1 = r.wt(CFG);
        assert_ne!(w1, w0, "edit in a subdirectory");
        r.write("src/new.rs", "n");
        let w2 = r.wt(CFG);
        assert_ne!(w2, w1, "add");
        fs::remove_file(r.root().join("src/new.rs")).unwrap();
        assert_eq!(r.wt(CFG), w1, "removing the added file");
        fs::remove_file(r.root().join("src/lib.rs")).unwrap();
        assert_ne!(r.wt(CFG), w1, "delete");
    }

    #[test]
    fn exclusion_with_bang() {
        let r = base();
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"src/**\", \"!src/**/m.rs\"]\n";
        let w0 = r.wt(toml);
        r.write("src/deep/er/m.rs", "edited");
        assert_eq!(r.wt(toml), w0);
        r.write("src/lib.rs", "edited");
        assert_ne!(r.wt(toml), w0);
    }

    #[test]
    fn exec_bit_changes_it_and_agrees_with_index() {
        let r = base();
        let w0 = r.wt(CFG);
        let mut p = fs::metadata(r.root().join("x.txt")).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(r.root().join("x.txt"), p).unwrap();
        let w1 = r.wt(CFG);
        assert_ne!(w1, w0);
        r.git(&["add", "x.txt"]);
        assert_eq!(r.idx(CFG), w1);
    }

    #[test]
    fn file_mode_false_takes_the_index_mode() {
        let r = base();
        let mut p = fs::metadata(r.root().join("x.txt")).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(r.root().join("x.txt"), p).unwrap();
        r.commit_all();
        r.git(&["config", "core.fileMode", "false"]);
        // The checkout lost the bit; the index still says 100755.
        let mut p = fs::metadata(r.root().join("x.txt")).unwrap().permissions();
        p.set_mode(0o644);
        fs::set_permissions(r.root().join("x.txt"), p).unwrap();
        assert_eq!(r.wt(CFG), r.idx(CFG));
    }

    #[test]
    fn symlink_hashes_its_target() {
        let r = base();
        std::os::unix::fs::symlink("lib.rs", r.root().join("src/link.rs")).unwrap();
        let c = r.commit_all();
        let w0 = r.wt(CFG);
        assert_eq!(r.at(&c, CFG), w0);
        fs::remove_file(r.root().join("src/link.rs")).unwrap();
        std::os::unix::fs::symlink("deep", r.root().join("src/link.rs")).unwrap();
        assert_ne!(r.wt(CFG), w0);
    }

    #[test]
    fn untracked_ignored_excluded_not_ignored_included() {
        let r = base();
        r.write(".gitignore", "src/gen.rs\n");
        r.commit_all();
        let w0 = r.wt(CFG);
        r.write("src/gen.rs", "ignored");
        assert_eq!(r.wt(CFG), w0);
        r.write("src/untracked.rs", "u");
        let w1 = r.wt(CFG);
        assert_ne!(w1, w0);
        // The index has no untracked file.
        assert_eq!(r.idx(CFG), w0);
    }

    #[test]
    fn tracked_file_matches_even_if_ignored() {
        let r = base();
        r.write(".gitignore", "src/lib.rs\n");
        r.commit_all();
        let w0 = r.wt(CFG);
        r.write("src/lib.rs", "edited");
        assert_ne!(r.wt(CFG), w0);
    }

    #[test]
    fn assume_unchanged_and_skip_worktree_read_disk() {
        let r = base();
        let w0 = r.wt(CFG);
        r.git(&["update-index", "--assume-unchanged", "src/lib.rs"]);
        r.git(&["update-index", "--skip-worktree", "x.txt"]);
        r.write("src/lib.rs", "edited");
        let w1 = r.wt(CFG);
        assert_ne!(w1, w0);
        r.write("x.txt", "edited");
        assert_ne!(r.wt(CFG), w1);
    }

    #[test]
    fn skip_worktree_file_missing_on_disk_takes_the_index_entry() {
        let r = base();
        let w0 = r.wt(CFG);
        r.git(&["update-index", "--skip-worktree", "x.txt"]);
        fs::remove_file(r.root().join("x.txt")).unwrap();
        assert_eq!(r.wt(CFG), w0);
        // an ordinary missing file is absent
        r.git(&["update-index", "--no-skip-worktree", "x.txt"]);
        assert_ne!(r.wt(CFG), w0);
    }

    #[test]
    fn intent_to_add_is_absent_from_the_index_source() {
        let r = base();
        let i0 = r.idx(CFG);
        let w0 = r.wt(CFG);
        r.write("src/new.rs", "n");
        r.git(&["add", "-N", "src/new.rs"]);
        assert_eq!(r.idx(CFG), i0, "intent-to-add is not in the index");
        assert_ne!(r.wt(CFG), w0, "the file is on disk");
        // a really staged empty file does count
        r.write("src/empty.rs", "");
        r.git(&["add", "src/empty.rs"]);
        assert_ne!(r.idx(CFG), i0);
    }

    #[test]
    fn temporary_index_file() {
        let r = base();
        let i0 = r.idx(CFG);
        let tmp = tempfile::tempdir().unwrap();
        let idx_file = tmp.path().join("index");
        r.git_env(&["read-tree", "HEAD"], &[("GIT_INDEX_FILE", &idx_file)]);
        r.write("src/staged.rs", "s");
        r.git_env(&["add", "src/staged.rs"], &[("GIT_INDEX_FILE", &idx_file)]);
        let with = r
            .fp_of(
                Source::Index {
                    index_file: Some(idx_file),
                },
                CFG,
                "a",
            )
            .unwrap();
        assert_ne!(with, i0);
        assert_eq!(with, r.wt(CFG));
        assert_eq!(r.idx(CFG), i0, "the real index is untouched");
    }

    #[test]
    fn text_eol_attributes_apply_in_every_source() {
        let r = TestRepo::new();
        r.write(".gitattributes", "*.txt text eol=crlf\n");
        r.write("x.txt", "a\r\nb\r\n");
        let c = r.commit_all();
        let w = r.wt(CFG);
        assert_eq!(r.idx(CFG), w);
        assert_eq!(r.at(&c, CFG), w);
    }

    #[test]
    fn global_input_changes_every_check() {
        let r = base();
        r.write("go.mod", "1");
        let toml = "[global]\ninputs = [\"go.mod\"]\n[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\n[check.b]\nrun = \"true\"\ninputs = [\"other.md\"]\n";
        let cfg = Config::parse(toml).unwrap();
        let before = Fingerprinter::new(r.root(), Source::Worktree)
            .unwrap()
            .all(&cfg)
            .unwrap();
        r.write("go.mod", "2");
        let after = Fingerprinter::new(r.root(), Source::Worktree)
            .unwrap()
            .all(&cfg)
            .unwrap();
        for (b, a) in before.iter().zip(&after) {
            assert_ne!(b.1, a.1, "{}", b.0);
        }
    }

    #[test]
    fn env_set_unset_changed() {
        let r = base();
        let toml =
            "[env]\nVOUCH_FP_TEST_ENV = true\n[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\n";
        let f = |env: &[(&str, &str)]| r.fp_full(Source::Worktree, toml, "a", env, None).unwrap();
        let unset = f(&[]);
        let one = f(&[("VOUCH_FP_TEST_ENV", "1")]);
        let two = f(&[("VOUCH_FP_TEST_ENV", "2")]);
        let other = f(&[("OTHER", "2")]);
        assert_ne!(unset, one);
        assert_ne!(one, two);
        assert_ne!(unset, two);
        assert_eq!(unset, other, "variables not named in [env] do not count");
    }

    #[test]
    fn version_output_failure_signal_and_timeout() {
        let r = base();
        let t = |cmd: &str, timeout: Option<Duration>| {
            r.fp_full(
                Source::Worktree,
                &format!(
                    "[versions]\nv = {cmd:?}\n[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\n"
                ),
                "a",
                &[],
                timeout,
            )
            .unwrap()
        };
        let one = t("echo 1", None);
        assert_eq!(
            one,
            t("echo 1; echo '  '", None),
            "trailing whitespace is trimmed"
        );
        assert_ne!(one, t("echo 2", None));
        let f3 = t("exit 3", None);
        assert_ne!(f3, t("exit 4", None));
        assert_ne!(f3, one);
        assert_ne!(f3, t("echo exit 3", None), "output cannot pose as failure");
        assert_ne!(f3, t("echo 'v exit 3'", None));
        assert_eq!(
            f3,
            t("echo out; exit 3", None),
            "output of a failing command is not used"
        );
        assert_ne!(t("echo err >&2", None), t("true", None), "stderr counts");
        let s9 = t("kill -9 $$", None);
        assert_eq!(s9, t("kill -9 $$; true", None));
        assert_ne!(s9, t("kill -15 $$", None));
        assert_ne!(s9, t("exit 9", None));
        let short = Some(Duration::from_millis(300));
        let timed = t("sleep 30", short);
        assert_eq!(timed, t("sleep 31", short));
        assert_ne!(timed, t("exit 124", None));
        assert_ne!(timed, s9);
    }

    #[test]
    fn replace_refs_do_not_change_a_commit() {
        let r = TestRepo::new();
        r.write("x.txt", "bad");
        let bad = r.commit_all();
        r.write("x.txt", "good");
        let good = r.commit_all();
        let before = r.at(&bad, CFG);
        let good_fp = r.at(&good, CFG);
        assert_ne!(before, good_fp);
        r.git(&["replace", &bad, &good]);
        assert_eq!(r.at(&bad, CFG), before);
        assert_ne!(r.at(&bad, CFG), good_fp);
    }

    #[test]
    fn paths_with_control_characters_are_hashed_by_their_own_name() {
        let r = TestRepo::new();
        r.write("b\r", "one");
        r.write("b", "two");
        r.write("c\tx", "three");
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"b*\", \"c*\"]\n";
        let c = r.commit_all();
        let w = r.wt(toml);
        assert_eq!(r.idx(toml), w);
        assert_eq!(r.at(&c, toml), w);
        r.write("b\r", "changed");
        assert_ne!(r.wt(toml), w);
        r.git(&["add", "-A"]);
        assert_eq!(r.idx(toml), r.wt(toml));
    }

    #[test]
    fn many_files_hashed_in_parallel_agree_with_the_index_and_commit() {
        let r = TestRepo::new();
        for i in 0..600 {
            r.write(&format!("src/f{i}.rs"), &format!("content {i}"));
        }
        // Sorts after every other path, so it is in the last chunk.
        r.write("src/zzz.rs", "last");
        let c = r.commit_all();
        let w = r.wt(CFG);
        assert_eq!(r.idx(CFG), w);
        assert_eq!(r.at(&c, CFG), w);
        r.write("src/zzz.rs", "last, edited");
        let edited = r.wt(CFG);
        assert_ne!(edited, w);
        r.git(&["add", "-A"]);
        assert_eq!(r.idx(CFG), edited);
    }

    #[test]
    fn computed_paths_are_inputs_ignored_ones_are_not() {
        let r = base();
        r.write(".gitignore", "ign.txt\nlist\n");
        r.commit_all();
        r.write("ign.txt", "i");
        r.write("extra/e.txt", "e");
        // The command is the same each time; the ignored `list` file varies.
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\ncomputed = \"cat list\"\n";
        let with_list = |l: &str| {
            r.write("list", l);
            r.wt(toml)
        };
        let none = with_list("missing.txt\n");
        let e0 = with_list("extra/e.txt\n");
        assert_ne!(e0, none);
        assert_eq!(with_list("./extra/e.txt\n"), e0, "leading ./ is dropped");
        r.write("extra/e.txt", "e2");
        let e1 = with_list("extra/e.txt\n");
        assert_ne!(e1, e0);
        // an ignored untracked file never counts
        let i0 = with_list("ign.txt\n");
        r.write("ign.txt", "changed");
        assert_eq!(with_list("ign.txt\n"), i0);
        assert_eq!(i0, none, "ignored and missing paths are both omitted");
    }

    #[test]
    fn invalid_computed_lines_are_errors() {
        let r = base();
        r.write("extra/e.txt", "e");
        r.write(".gitignore", "list\n");
        r.commit_all();
        let sub = r.root().join("sub");
        fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&sub)
                .args(["-c", "user.name=t", "-c", "user.email=t@e.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success());
        };
        g(&["init", "-q"]);
        fs::write(sub.join("f"), "1").unwrap();
        g(&["add", "f"]);
        g(&["commit", "-q", "-m", "1"]);
        r.git(&["add", "sub"]);
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\ncomputed = \"cat list\"\n";
        for (line, why) in [
            ("/etc/passwd", "absolute"),
            ("../x", "not a plain"),
            ("extra/../x.txt", "not a plain"),
            ("extra//e.txt", "not a plain"),
            ("extra/./e.txt", "not a plain"),
            ("extra", "directory"),
            ("extra/", "not a plain"),
            ("src", "directory"),
            ("sub/f", "below a submodule"),
        ] {
            r.write("list", &format!("{line}\n"));
            let e = r.fp_of(Source::Worktree, toml, "a").unwrap_err();
            assert!(e.contains(why) && e.contains(line), "{line}: {e}");
        }
        r.write("list", "sub\n");
        assert!(r.fp_of(Source::Worktree, toml, "a").is_ok());
    }

    #[test]
    fn failing_computed_is_an_error_with_the_stderr_tail() {
        let r = base();
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\ncomputed = \"echo x.txt; echo boom >&2; exit 1\"\n";
        let e = r.fp_of(Source::Worktree, toml, "a").unwrap_err();
        assert_eq!(e, "computed failed (exit 1): boom");
        let long = "[check.a]\nrun = \"true\"\ninputs = [\"x.txt\"]\ncomputed = \"head -c 3000 /dev/zero | tr '\\\\0' y >&2; echo END >&2; exit 2\"\n";
        let e = r.fp_of(Source::Worktree, long, "a").unwrap_err();
        assert!(e.starts_with("computed failed (exit 2): y"), "{e}");
        assert!(e.ends_with('…') && e.len() < 300, "{}", e.len());
    }

    #[test]
    fn the_stderr_tail_is_the_last_three_lines_cut_and_joined() {
        assert_eq!(tail(b"a\nb\n\nc\nd\n"), "b / c / d");
        assert_eq!(tail(b"only\n"), "only");
        assert_eq!(tail(b""), "");
        let long = format!("{}\nend\n", "z".repeat(300));
        let t = tail(long.as_bytes());
        assert_eq!(t.chars().count(), 200 + 3 + 3, "{t}");
        assert!(t.starts_with("zzz") && t.ends_with("… / end"), "{t}");
        // Only the last 1 KB is looked at.
        let big = format!("lost\n{}\nkept\n", "y\n".repeat(600));
        assert_eq!(tail(big.as_bytes()), "y / y / kept");
    }

    #[test]
    fn computed_runs_in_the_export_of_a_commit() {
        let r = base();
        r.write("m.txt", "tracked");
        let c = r.commit_all();
        let export = r.export(&c);
        let toml = "[check.a]\nrun = \"true\"\ncomputed = \"ls m.txt\"\n";
        let src = |dir: &Path| Source::Commit {
            rev: c.clone(),
            export_dir: dir.to_path_buf(),
        };
        assert!(r.fp_of(src(export.path()), toml, "a").is_ok());
        let empty = tempfile::tempdir().unwrap();
        let e = r.fp_of(src(empty.path()), toml, "a").unwrap_err();
        assert!(e.starts_with("computed failed"), "{e}");
    }

    #[test]
    fn definition_matters_name_does_not() {
        let r = base();
        let w = r.wt(CFG);
        let renamed = r
            .fp_of(Source::Worktree, &CFG.replace("check.a", "check.z"), "z")
            .unwrap();
        assert_eq!(w, renamed);
        assert_ne!(w, r.wt(&CFG.replace("true", "false")));
        assert_ne!(w, r.wt(&format!("{CFG}findings_exit = 3\n")));
        let other_key = format!("{CFG}retries = 2\n");
        assert_eq!(w, r.wt(&other_key));
    }

    #[test]
    fn byte_stream_is_the_specified_one() {
        let r = TestRepo::new();
        r.write("a.txt", "A");
        r.commit_all();
        let toml =
            "[env]\nVOUCH_FP_TEST_STREAM = true\n[check.a]\nrun = \"r\"\ninputs = [\"a.txt\"]\n";
        let got = r.wt(toml);
        let blob = r.git(&["hash-object", "a.txt"]);
        let def = "{\"computed\":null,\"findings_exit\":null,\"inputs\":[\"a.txt\"],\"run\":\"r\"}";
        let f = format!("100644 {blob} a.txt");
        let files = format!("{} {f}\n", f.len());
        let env = "26 VOUCH_FP_TEST_STREAM unset\n";
        let mut s = String::new();
        s += "tool 10 vouch-fp-1\n";
        s += &format!("def {} {def}\n", def.len());
        s += "global 0 \n";
        s += &format!("files {} {files}\n", files.len());
        s += &format!("env {} {env}\n", env.len());
        s += "versions 0 \n";
        assert_eq!(got, hex(&Sha256::digest(s.as_bytes())));
    }

    struct Sub {
        r: TestRepo,
        dir: PathBuf,
    }

    impl Sub {
        fn g(&self, args: &[&str]) {
            let o = Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@e.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success());
        }
    }

    fn with_submodule() -> Sub {
        let r = base();
        let dir = r.root().join("sub");
        fs::create_dir_all(&dir).unwrap();
        let s = Sub { r, dir };
        s.g(&["init", "-q"]);
        fs::write(s.dir.join("f"), "1").unwrap();
        s.g(&["add", "f"]);
        s.g(&["commit", "-q", "-m", "1"]);
        s.r.git(&["add", "sub"]);
        s
    }

    const SUB: &str = "[check.a]\nrun = \"true\"\ninputs = [\"sub\"]\n";

    #[test]
    fn gitlink_uses_checked_out_commit() {
        let s = with_submodule();
        let w0 = s.r.wt(SUB);
        assert_eq!(s.r.idx(SUB), w0);
        fs::write(s.dir.join("f"), "2").unwrap();
        s.g(&["commit", "-q", "-a", "-m", "2"]);
        assert_ne!(s.r.wt(SUB), w0, "the checked-out commit counts");
    }

    #[test]
    fn dirty_submodule_is_an_error() {
        let s = with_submodule();
        fs::write(s.dir.join("f"), "dirty").unwrap();
        let e = s.r.fp_of(Source::Worktree, SUB, "a").unwrap_err();
        assert_eq!(e, "submodule sub has uncommitted changes");
        s.g(&["checkout", "f"]);
        assert!(s.r.fp_of(Source::Worktree, SUB, "a").is_ok());
        fs::write(s.dir.join("untracked"), "u").unwrap();
        assert!(s.r.fp_of(Source::Worktree, SUB, "a").is_err());
        // a check that does not match the submodule is unaffected
        assert!(s.r.fp_of(Source::Worktree, CFG, "a").is_ok());
    }

    /// Timing of all fingerprints of ~1,500 files; run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn timing_of_1500_files() {
        let r = TestRepo::new();
        for i in 0..1500 {
            r.write(
                &format!("src/d{}/f{i}.go", i % 30),
                &format!("package p{i}\n"),
            );
        }
        r.commit_all();
        let toml = "[check.a]\nrun = \"true\"\ninputs = [\"**/*.go\"]\n[check.b]\nrun = \"true\"\ninputs = [\"src/d1/**\"]\n";
        let cfg = Config::parse(toml).unwrap();
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let mut f = Fingerprinter::new(r.root(), Source::Worktree).unwrap();
            f.all(&cfg).unwrap();
            eprintln!("worktree: {:?}", t.elapsed());
            let t = std::time::Instant::now();
            let mut f = Fingerprinter::new(r.root(), Source::Index { index_file: None }).unwrap();
            f.all(&cfg).unwrap();
            eprintln!("index: {:?}", t.elapsed());
        }
    }
}
