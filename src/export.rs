//! An export: a commit or the index as a small temporary git repository, in
//! which `computed` commands run. The original repository is only read.

use crate::repo::{clear_all_git_env, git, hook_var};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Every export directory in the temp root starts with this.
pub const NAME_PREFIX: &str = "vouch-export-";
/// The lock file in the export's `.git`: held while the export is in use.
pub const LOCK_FILE: &str = "vouch-export.lock";
/// Where the copy of the index is written while the tree is built.
const INDEX_COPY: &str = "vouch-index-source";

/// An export on disk; the directory is removed when this is dropped.
pub struct Export {
    dir: tempfile::TempDir,
    _lock: File,
    tree_id: String,
    orig_git_dir: PathBuf,
}

impl Export {
    /// The tree the export was built from; its objects are readable in the
    /// export's own repository.
    pub fn tree_id(&self) -> &str {
        &self.tree_id
    }

    /// The git dir of the repository the export was made from.
    pub fn orig_git_dir(&self) -> &Path {
        &self.orig_git_dir
    }

    /// The top directory of the export's work tree.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

enum Tree {
    Commit(String),
    Index,
}

/// An export of the tree of `commit` (a full commit id).
pub fn commit(root: &Path, commit: &str) -> Result<Export, String> {
    build(root, Tree::Commit(commit.to_string()))
}

/// An export of the index: the hook's `GIT_INDEX_FILE`, else the index of the
/// current work tree.
pub fn index(root: &Path) -> Result<Export, String> {
    build(root, Tree::Index)
}

/// The original repository, as every call on it sees it.
struct Orig {
    git_dir: PathBuf,
    common_dir: PathBuf,
    format: String,
}

fn failed(what: &str, o: &Output) -> String {
    format!(
        "cannot build the export: git {what} failed: {}",
        String::from_utf8_lossy(&o.stderr).trim()
    )
}

fn run(mut cmd: Command, what: &str) -> Result<Output, String> {
    let o = cmd.output().map_err(|e| format!("cannot run git: {e}"))?;
    if o.status.success() {
        Ok(o)
    } else {
        Err(failed(what, &o))
    }
}

fn io<T>(what: &str, r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("cannot build the export: {what}: {e}"))
}

impl Orig {
    fn open(root: &Path) -> Result<Orig, String> {
        let mut cmd = git(root);
        cmd.args([
            "rev-parse",
            "--absolute-git-dir",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-object-format",
        ]);
        let o = run(cmd, "rev-parse")?;
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        // A newline in a path of the repository splits a line.
        let [g, c, f] = lines[..] else {
            return Err(
                "cannot build the export: a path of the repository has a newline".to_string(),
            );
        };
        Ok(Orig {
            git_dir: PathBuf::from(g),
            common_dir: PathBuf::from(c),
            format: f.to_string(),
        })
    }

    /// A git call on the original, run in `dir`: only `GIT_DIR` (and what the
    /// caller names), no fetch of a missing object, no shared index written.
    fn git(&self, dir: &Path) -> Command {
        let mut c = git(dir);
        c.env("GIT_DIR", &self.git_dir)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]);
        c
    }

    /// The object directories the export reads from: the quarantine of a push,
    /// the original's own and its alternates.
    fn alternates(&self) -> Result<Vec<PathBuf>, String> {
        let mut v: Vec<PathBuf> = Vec::new();
        let mut add = |p: PathBuf| {
            if !v.contains(&p) {
                v.push(p);
            }
        };
        if let Some(q) = hook_var("GIT_OBJECT_DIRECTORY") {
            add(PathBuf::from(q));
        }
        if let Some(a) = hook_var("GIT_ALTERNATE_OBJECT_DIRECTORIES") {
            for d in a.to_string_lossy().split(':').filter(|d| !d.is_empty()) {
                add(PathBuf::from(d));
            }
        }
        let objects = self.common_dir.join("objects");
        add(objects.clone());
        if let Ok(text) = fs::read_to_string(objects.join("info/alternates")) {
            for line in text
                .lines()
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                add(objects.join(line));
            }
        }
        for p in &v {
            if p.to_string_lossy().contains('\n') {
                return Err(format!(
                    "cannot build the export: object directory {} has a newline",
                    p.display()
                ));
            }
        }
        Ok(v)
    }
}

/// The config keys an export copies: `core.*` but the ones below, and the
/// sections `filter`, `diff`, `grep`, `status` and `i18n`. `key` is as
/// `git config --list` prints it (section and variable lower case).
fn allowed_key(key: &str) -> bool {
    const NOT_CORE: [&str; 10] = [
        "hookspath",
        "worktree",
        "bare",
        "fsmonitor",
        "repositoryformatversion",
        "splitindex",
        "sshcommand",
        "askpass",
        "gitproxy",
        "commitgraph",
    ];
    let Some((section, rest)) = key.split_once('.') else {
        return false;
    };
    match section {
        "core" => !NOT_CORE.contains(&rest) && !rest.starts_with("sparse"),
        "filter" | "diff" | "grep" | "status" | "i18n" => true,
        _ => false,
    }
}

/// `s` as a quoted config value; bytes that are no UTF-8 stay as they are.
fn quote(s: &[u8]) -> Vec<u8> {
    let mut out = vec![b'"'];
    for &c in s {
        match c {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            8 => out.extend_from_slice(b"\\b"),
            c => out.push(c),
        }
    }
    out.push(b'"');
    out
}

/// The entries of `git config --list -z` as (key, value): the key is as
/// git prints it, the value is absent for a key without `=`.
fn config_entries(list: &[u8]) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    list.split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .map(|rec| match rec.iter().position(|b| *b == b'\n') {
            Some(p) => (rec[..p].to_vec(), Some(rec[p + 1..].to_vec())),
            None => (rec.to_vec(), None),
        })
        .collect()
}

/// The text of the allowed entries of `git config --list -z`, in the order
/// git gave them (so the last value wins as it did in the original).
fn config_text(list: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in config_entries(list) {
        // Section and variable are ASCII; only a subsection can be anything.
        if !allowed_key(&String::from_utf8_lossy(&key)) {
            continue;
        }
        let Some(dot) = key.iter().position(|b| *b == b'.') else {
            continue;
        };
        let (section, rest) = (&key[..dot], &key[dot + 1..]);
        let (sub, name) = match rest.iter().rposition(|b| *b == b'.') {
            Some(p) => (Some(&rest[..p]), &rest[p + 1..]),
            None => (None, rest),
        };
        out.push(b'[');
        out.extend_from_slice(section);
        if let Some(s) = sub {
            out.push(b' ');
            out.extend_from_slice(&quote(s));
        }
        out.extend_from_slice(b"]\n\t");
        out.extend_from_slice(name);
        if let Some(v) = value {
            out.extend_from_slice(b" = ");
            out.extend_from_slice(&quote(&v));
        }
        out.push(b'\n');
    }
    out
}

/// The `filter.<name>.required` settings for the checkout: every driver
/// with a smudge or process command, as `GIT_CONFIG_*` variables. Without
/// `required` git writes the raw blob when a smudge filter fails.
fn required_filters(list: &[u8]) -> Vec<(OsString, OsString)> {
    // Per driver: its last `smudge` and its last `process` value: None when
    // never set, else whether it is not empty.
    let mut drivers: Vec<(Vec<u8>, [Option<bool>; 2])> = Vec::new();
    for (key, value) in config_entries(list) {
        let Some(rest) = key.strip_prefix(b"filter.") else {
            continue;
        };
        let Some(p) = rest.iter().rposition(|b| *b == b'.') else {
            continue;
        };
        let which = match &rest[p + 1..] {
            v if v.eq_ignore_ascii_case(b"smudge") => 0,
            v if v.eq_ignore_ascii_case(b"process") => 1,
            _ => continue,
        };
        // The name is bytes: a subsection can be anything.
        let name = rest[..p].to_vec();
        let set = Some(value.is_some_and(|v| !v.is_empty()));
        match drivers.iter_mut().find(|d| d.0 == name) {
            Some(d) => d.1[which] = set,
            None => {
                let mut flags = [None; 2];
                flags[which] = set;
                drivers.push((name, flags));
            }
        }
    }
    // A `process` value that is set and empty makes git run no filter at
    // all; a filter that is never run cannot fail.
    let names: Vec<Vec<u8>> = drivers
        .into_iter()
        .filter(|d| match d.1[1] {
            Some(process) => process,
            None => d.1[0] == Some(true),
        })
        .map(|d| d.0)
        .collect();
    let os = |b: Vec<u8>| OsString::from_vec(b);
    let mut vars = vec![(
        OsString::from("GIT_CONFIG_COUNT"),
        OsString::from(names.len().to_string()),
    )];
    for (i, n) in names.into_iter().enumerate() {
        let mut key = b"filter.".to_vec();
        key.extend_from_slice(&n);
        key.extend_from_slice(b".required");
        vars.push((OsString::from(format!("GIT_CONFIG_KEY_{i}")), os(key)));
        vars.push((
            OsString::from(format!("GIT_CONFIG_VALUE_{i}")),
            "true".into(),
        ));
    }
    vars
}

fn build(root: &Path, tree: Tree) -> Result<Export, String> {
    let orig = Orig::open(root)?;
    let dir = io(
        "temp dir",
        tempfile::Builder::new()
            .prefix(NAME_PREFIX)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir(),
    )?;
    let work = io("temp dir", fs::canonicalize(dir.path()))?;
    let gd = work.join(".git");

    // 1. The repository: no template, so no hooks and no `info/exclude`; the
    // `files` ref format, because vouch writes `packed-refs` and `HEAD` itself
    // (a global `init.defaultRefFormat` must not decide).
    let mut init = Command::new("git");
    clear_all_git_env(&mut init);
    init.env("GIT_DEFAULT_REF_FORMAT", "files")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["init", "-q", "--template="])
        .arg(format!("--object-format={}", orig.format))
        .arg(&work);
    run(init, "init")?;
    io("objects dir", fs::create_dir_all(gd.join("objects/info")))?;
    let lock = lock(&gd)?;
    let alternates = orig.alternates()?;
    let export_objects = gd.join("objects");

    // The object variables of a call that writes into the export. A commit
    // source reads only what a push already gives every call.
    let with_objects = |cmd: &mut Command| {
        if matches!(tree, Tree::Index) {
            // A path with a colon is quoted, as git reads the variable.
            let list: Vec<String> = alternates
                .iter()
                .map(|p| {
                    let s = p.to_string_lossy().into_owned();
                    if s.contains([':', '"', '\\']) {
                        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
                    } else {
                        s
                    }
                })
                .collect();
            cmd.env("GIT_OBJECT_DIRECTORY", &export_objects)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", list.join(":"));
        }
    };

    // 2. The tree.
    let tree_id = match &tree {
        Tree::Commit(c) => format!("{c}^{{tree}}"),
        Tree::Index => {
            let source = hook_var("GIT_INDEX_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| orig.git_dir.join("index"));
            let copy = gd.join(INDEX_COPY);
            match fs::copy(&source, &copy) {
                Ok(_) => {}
                // No index file is an empty index.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot build the export: read the index: {e}")),
            }
            let mut unmerged = orig.git(&work);
            unmerged
                .args(["ls-files", "-u", "-z"])
                .env("GIT_INDEX_FILE", &copy);
            if !run(unmerged, "ls-files")?.stdout.is_empty() {
                return Err("index has unmerged paths".to_string());
            }
            let mut w = orig.git(&work);
            w.arg("write-tree").env("GIT_INDEX_FILE", &copy);
            with_objects(&mut w);
            let o = run(w, "write-tree")?;
            let _ = fs::remove_file(&copy);
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        }
    };

    // 3. The files: a new index (no skip-worktree bit), then the checkout with
    // the original's git dir, so filters and attributes work.
    let new_index = gd.join("index");
    let mut rt = orig.git(&work);
    rt.args(["read-tree", "--no-sparse-checkout", &tree_id])
        .env("GIT_WORK_TREE", &work)
        .env("GIT_INDEX_FILE", &new_index);
    with_objects(&mut rt);
    run(rt, "read-tree")?;
    let mut cfg = orig.git(root);
    cfg.args(["config", "--list", "-z"]);
    let list = run(cfg, "config")?.stdout;
    let mut co = orig.git(&work);
    co.args(["checkout-index", "-a", "-u"])
        .env("GIT_WORK_TREE", &work)
        .env("GIT_INDEX_FILE", &new_index)
        .envs(required_filters(&list));
    with_objects(&mut co);
    run(co, "checkout-index").map_err(|e| checkout_hint(&e))?;

    // 4. The rest of the repository.
    let mut alt = String::new();
    for p in &alternates {
        alt.push_str(&p.to_string_lossy());
        alt.push('\n');
    }
    io(
        "alternates",
        fs::write(export_objects.join("info/alternates"), alt),
    )?;
    let shallow = orig.common_dir.join("shallow");
    if shallow.is_file() {
        io("shallow", fs::copy(&shallow, gd.join("shallow")))?;
    }
    io("info dir", fs::create_dir_all(gd.join("info")))?;
    for f in ["attributes", "exclude"] {
        let src = orig.common_dir.join("info").join(f);
        if src.is_file() {
            io(f, fs::copy(&src, gd.join("info").join(f)))?;
        }
    }
    write_config(&gd.join("config"), &config_text(&list))?;

    // 5. Refs: branches and tags only.
    let mut fe = orig.git(root);
    fe.args([
        "for-each-ref",
        "--format=%(objectname) %(refname)",
        "refs/heads",
        "refs/tags",
    ]);
    let refs = run(fe, "for-each-ref")?.stdout;
    let mut lines: Vec<&[u8]> = refs
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    lines.sort_by(|a, b| {
        a[a.iter().position(|c| *c == b' ').map_or(0, |p| p + 1)..]
            .cmp(&b[b.iter().position(|c| *c == b' ').map_or(0, |p| p + 1)..])
    });
    let mut packed = b"# pack-refs with: sorted \n".to_vec();
    for l in lines {
        packed.extend_from_slice(l);
        packed.push(b'\n');
    }
    io("packed-refs", fs::write(gd.join("packed-refs"), packed))?;

    // 6. HEAD: the judged commit, detached; for the index the current HEAD
    // commit, detached, or the unborn branch.
    let head = match &tree {
        Tree::Commit(c) => format!("{c}\n"),
        Tree::Index => {
            let mut rp = orig.git(root);
            rp.args(["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
            let o = rp.output().map_err(|e| format!("cannot run git: {e}"))?;
            let id = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if o.status.success() && !id.is_empty() {
                format!("{id}\n")
            } else {
                let mut sr = orig.git(root);
                sr.args(["symbolic-ref", "-q", "HEAD"]);
                let o = run(sr, "symbolic-ref")?;
                format!("ref: {}\n", String::from_utf8_lossy(&o.stdout).trim())
            }
        }
    };
    io("HEAD", fs::write(gd.join("HEAD"), head))?;

    Ok(Export {
        dir,
        _lock: lock,
        tree_id,
        orig_git_dir: orig.git_dir.clone(),
    })
}

/// Append the copied entries and the settings of every export to the config
/// `git init` wrote; the file is for the owner only.
fn write_config(path: &Path, copied: &[u8]) -> Result<(), String> {
    let mut f = io("config", OpenOptions::new().append(true).open(path))?;
    io(
        "config",
        f.set_permissions(fs::Permissions::from_mode(0o600)),
    )?;
    let mut text = copied.to_vec();
    text.extend_from_slice(
        b"[core]\n\thooksPath = \"/dev/null\"\n\tfsmonitor = false\n\tcommitGraph = false\n",
    );
    io("config", f.write_all(&text))
}

/// The lock file of an export, locked until it is dropped.
fn lock(gd: &Path) -> Result<File, String> {
    let f = io(
        "lock file",
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(gd.join(LOCK_FILE)),
    )?;
    // SAFETY: flock on a descriptor this process owns.
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if r != 0 {
        return Err("cannot build the export: cannot lock it".to_string());
    }
    Ok(f)
}

/// An export is a leftover when it is this old.
const LEFTOVER_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Remove the export directories of killed commands from the temp root:
/// names that match, owned by this user, older than an hour, and whose lock
/// is free or missing (a background process of a `computed` command can
/// recreate the directory after the export was removed, without a lock
/// file). A symlink is never followed and nothing else is removed. Returns
/// how many were removed.
pub fn remove_leftovers() -> usize {
    let Ok(rd) = fs::read_dir(std::env::temp_dir()) else {
        return 0;
    };
    let mut removed = 0;
    for e in rd.filter_map(|e| e.ok()) {
        if !e.file_name().to_string_lossy().starts_with(NAME_PREFIX) {
            continue;
        }
        let path = e.path();
        // `symlink_metadata` does not follow: a symlink is no directory.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        // SAFETY: geteuid has no arguments and cannot fail.
        let mine = meta.uid() == unsafe { libc::geteuid() };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > LEFTOVER_AGE);
        if !meta.file_type().is_dir() || !mine || !old {
            continue;
        }
        // The lock is held while the export is in use; keep it while removing.
        let lock = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join(".git").join(LOCK_FILE))
        {
            Ok(f) => {
                // SAFETY: flock on a descriptor this process owns.
                let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if r != 0 {
                    continue;
                }
                Some(f)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => continue,
        };
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
        drop(lock);
    }
    removed
}

/// The checkout error, with the smudge-filter hint unless git reports a missing object.
fn checkout_hint(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    let missing = [
        "unable to read",
        "bad object",
        "missing blob",
        "not a valid object",
    ];
    if missing.iter().any(|m| lower.contains(m)) {
        err.to_string()
    } else {
        format!("{err}\nvouch requires every smudge filter of the repository to succeed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smudge_hint_is_left_out_when_an_object_is_missing() {
        let gone = "cannot build the export: git checkout-index failed: error: unable to read sha1 file of a.txt (abc)";
        assert!(!checkout_hint(gone).contains("smudge"));
        let filter =
            "cannot build the export: git checkout-index failed: error: external filter 'x' failed";
        assert!(checkout_hint(filter).contains("every smudge filter"));
    }

    #[test]
    fn only_the_allowed_keys_are_copied() {
        for k in [
            "core.autocrlf",
            "core.quotepath",
            "core.attributesfile",
            "filter.lfs.clean",
            "diff.astextplain.textconv",
            "grep.linenumber",
            "status.showuntrackedfiles",
            "i18n.commitencoding",
        ] {
            assert!(allowed_key(k), "{k}");
        }
        for k in [
            "core.hookspath",
            "core.worktree",
            "core.bare",
            "core.fsmonitor",
            "core.repositoryformatversion",
            "core.splitindex",
            "core.sshcommand",
            "core.askpass",
            "core.gitproxy",
            "core.commitgraph",
            "core.sparsecheckout",
            "core.sparsecheckoutcone",
            "sendemail.smtppass",
            "submodule.x.url",
            "url.https://t@h/.insteadof",
            "credential.helper",
            "http.extraheader",
            "user.name",
            "alias.x",
            "unknown.key",
            "nodot",
        ] {
            assert!(!allowed_key(k), "{k}");
        }
    }

    #[test]
    fn values_are_quoted_and_subsections_kept() {
        let list = b"core.autocrlf\ntrue\0filter.a.b.clean\nsed 's/\"x\"/\\\\y/'\ttab\nline\0core.hookspath\n/x\0core.flag\0";
        let text = config_text(list);
        assert_eq!(
            String::from_utf8(text).unwrap(),
            "[core]\n\tautocrlf = \"true\"\n\
             [filter \"a.b\"]\n\tclean = \"sed 's/\\\"x\\\"/\\\\\\\\y/'\\ttab\\nline\"\n\
             [core]\n\tflag\n"
        );
    }

    #[test]
    fn values_that_are_not_utf8_are_copied_byte_for_byte() {
        let list = b"core.editor\ncaf\xe9 \xff\0filter.na\xe9.clean\nc\xe9\0";
        assert_eq!(
            config_text(list),
            b"[core]\n\teditor = \"caf\xe9 \xff\"\n[filter \"na\xe9\"]\n\tclean = \"c\xe9\"\n"
        );
    }

    #[test]
    fn a_filter_with_a_smudge_or_process_command_is_made_required() {
        let list = b"filter.a.clean\nc\0filter.b.smudge\ns\0filter.c.process\np\0\
                     filter.d.smudge\ns\0filter.d.smudge\n\0filter.e.x.smudge\ns\0core.smudge\nx\0";
        let vars = required_filters(list);
        let text: Vec<String> = vars
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        assert_eq!(
            text,
            [
                "GIT_CONFIG_COUNT=3",
                "GIT_CONFIG_KEY_0=filter.b.required",
                "GIT_CONFIG_VALUE_0=true",
                "GIT_CONFIG_KEY_1=filter.c.required",
                "GIT_CONFIG_VALUE_1=true",
                "GIT_CONFIG_KEY_2=filter.e.x.required",
                "GIT_CONFIG_VALUE_2=true",
            ]
        );
    }

    #[test]
    fn a_driver_name_that_is_not_utf8_is_kept_and_an_empty_process_leaves_it_out() {
        let list = b"filter.na\xe9.smudge\ns\0filter.p.smudge\ns\0filter.p.process\n\0";
        let vars = required_filters(list);
        assert_eq!(vars.len(), 3);
        assert_eq!(vars[1].1.clone().into_vec(), b"filter.na\xe9.required");
    }
}
