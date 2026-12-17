//! `computed` commands of a commit or an index run in an export: a small
//! git repository of its own that the original never sees written.
mod common;

use common::{code, err, git_cmd, git_try, out, write};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_vouch");

/// A home directory without any git configuration, for every vouch process
/// of these tests: the user's own global configuration (signing, hooks,
/// templates) plays no part.
fn quiet_home() -> PathBuf {
    let h = Path::new(env!("CARGO_TARGET_TMPDIR")).join("quiet-home");
    std::fs::create_dir_all(&h).unwrap();
    h
}

/// The directory of the git program that `git` finds, resolved once through
/// its exec path. A launcher stub in `PATH` (macOS: `/usr/bin/git`) looks the
/// real program up on every call, which takes about 0.6 s with an empty home;
/// every vouch process of these tests starts several git processes.
fn real_git_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let o = Command::new("git").arg("--exec-path").output().ok()?;
        let exec = PathBuf::from(String::from_utf8(o.stdout).ok()?.trim());
        let real = exec.join("../../bin/git").canonicalize().ok()?;
        real.is_file().then(|| real.parent().unwrap().to_path_buf())
    })
    .clone()
}

/// The environment of a vouch process: `home` as HOME and the XDG
/// configuration directory, no system file.
fn isolate(c: &mut Command, home: &Path) {
    if let Some(dir) = real_git_dir() {
        let mut paths = vec![dir.clone()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        c.env("PATH", std::env::join_paths(paths).unwrap());
    }
    c.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_GLOBAL");
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    vouch_with(dir, args, &[])
}

/// A test home with a global git configuration of its own.
fn home_with(config: &str) -> TempDir {
    let h = tempfile::tempdir().unwrap();
    std::fs::write(h.path().join(".gitconfig"), config).unwrap();
    h
}

/// Run git and assert success; a commit made to set a test up skips the
/// hooks (the gate itself is exercised by `git_try`).
fn git(dir: &Path, args: &[&str]) -> String {
    if args.first() == Some(&"commit") {
        let mut a = vec!["-c", "core.hooksPath=/dev/null"];
        a.extend_from_slice(args);
        common::git(dir, &a)
    } else {
        common::git(dir, args)
    }
}

/// A repository with a `computed` check, and a scratch directory for the
/// probe files the command writes. The command acts only once `arm` exists,
/// so the passing `run` leaves the repository alone.
struct Fx {
    repo: TempDir,
    aux: TempDir,
    work: PathBuf,
}

fn config(aux: &Path, body: &str) -> String {
    let body = body.replace('@', &aux.display().to_string());
    format!(
        "[gate]\ndirect_paths = [\"a.txt\", \"vouch.toml\", \"*.dat\"]\n\n[check.c]\nrun = \"true\"\n\
         inputs = [\"a.txt\", \"*.dat\"]\n\
         computed = '''if [ -f {aux}/arm ]; then case \"$PWD\" in *vouch-export-*) {body};; esac; fi; echo a.txt'''\n",
        aux = aux.display()
    )
}

fn init_repo(d: &Path, args: &[&str]) {
    let mut a = vec!["init", "-q", "--initial-branch=main"];
    a.extend_from_slice(args);
    git(d, &a);
    git(d, &["config", "commit.gpgsign", "false"]);
    // as bare_start in tests/common: no background maintenance that prunes objects
    git(d, &["config", "maintenance.auto", "false"]);
    git(d, &["config", "gc.auto", "0"]);
}

fn fx(body: &str) -> Fx {
    fx_in(tempfile::tempdir().unwrap(), body)
}

fn fx_in(repo: TempDir, body: &str) -> Fx {
    let aux = tempfile::tempdir().unwrap();
    let d = repo.path();
    init_repo(d, &[]);
    write(d, "vouch.toml", &config(aux.path(), body));
    write(d, "a.txt", "one\n");
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    let o = vouch(d, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let work = d.to_path_buf();
    Fx { repo, aux, work }
}

impl Fx {
    fn d(&self) -> &Path {
        &self.work
    }
    fn arm(&self) {
        std::fs::write(self.aux.path().join("arm"), "").unwrap();
    }
    fn probe(&self, name: &str) -> String {
        std::fs::read_to_string(self.aux.path().join(name)).unwrap_or_default()
    }
    /// Move the work to a linked worktree on `main`.
    fn linked(mut self) -> Fx {
        let d = self.repo.path().to_path_buf();
        git(&d, &["checkout", "-q", "-b", "side"]);
        let wt = self.aux.path().join("wt");
        git(&d, &["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
        self.work = wt;
        self
    }
    fn run_ok(&self) {
        let o = vouch(self.d(), &["run"]);
        assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    }
}

/// `vouch hook pre-commit` as git runs it: the index and git directory of the
/// commit in the variables.
fn pre_commit(d: &Path, extra: &[(&str, &str)]) -> Output {
    pre_commit_cmd(d, extra).output().unwrap()
}

fn pre_commit_cmd(d: &Path, extra: &[(&str, &str)]) -> Command {
    let gd = git(d, &["rev-parse", "--absolute-git-dir"]);
    let mut c = Command::new(BIN);
    isolate(&mut c, &quiet_home());
    c.args(["hook", "pre-commit"])
        .current_dir(d)
        .env("GIT_DIR", &gd)
        .env("GIT_INDEX_FILE", format!("{gd}/index"));
    for (k, v) in extra {
        c.env(k, v);
    }
    c
}

/// Stage a new content of `a.txt` with its pass recorded.
fn stage_passed(f: &Fx, text: &str) {
    write(f.d(), "a.txt", text);
    f.run_ok();
    git(f.d(), &["add", "a.txt"]);
}

fn walk(dir: &Path, base: &Path, into: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
        if rel == "vouch" || rel.ends_with("/vouch") {
            continue;
        }
        let t = e.file_type().unwrap();
        if t.is_dir() {
            walk(&p, base, into);
        } else if t.is_file() {
            into.insert(rel, std::fs::read(&p).unwrap());
        }
    }
}

/// Everything the original holds: refs, HEAD, config, index, objects, and
/// what `git status` says.
fn snapshot(d: &Path) -> (String, BTreeMap<String, Vec<u8>>) {
    let status = git(d, &["status", "--porcelain=v1", "--ignored"]);
    let mut files = BTreeMap::new();
    let common = git(
        d,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let own = git(d, &["rev-parse", "--absolute-git-dir"]);
    walk(Path::new(&common), Path::new(&common), &mut files);
    if own != common {
        let mut mine = BTreeMap::new();
        walk(Path::new(&own), Path::new(&own), &mut mine);
        for (k, v) in mine {
            files.insert(format!("own/{k}"), v);
        }
    }
    (status, files)
}

fn assert_same(
    before: &(String, BTreeMap<String, Vec<u8>>),
    after: &(String, BTreeMap<String, Vec<u8>>),
) {
    assert_eq!(before.0, after.0, "git status changed");
    let b: Vec<&String> = before.1.keys().collect();
    let a: Vec<&String> = after.1.keys().collect();
    assert_eq!(b, a, "files appeared or went");
    for (k, v) in &before.1 {
        assert!(v == &after.1[k], "{k} changed");
    }
}

/// Writes into the export in every way a command can.
const VANDAL: &str = "git update-ref refs/heads/evil HEAD; git tag evil-tag; git branch -f main HEAD; \
git config user.name evil; git config core.hooksPath /tmp; \
touch new.txt; git add new.txt; git commit -q --allow-empty -m evil; git checkout -q -b more; \
echo blob | git hash-object -w --stdin; git gc -q; git reflog expire --all; git pack-refs --all; \
git remote add evil /nonexistent; git update-index --add --cacheinfo 160000,0000000000000000000000000000000000000001,gl; \
git symbolic-ref HEAD refs/heads/evil; echo ran > @/ran";

// Requirement: RF-EXP-1
#[test]
fn a_git_command_in_computed_passes_in_run_status_and_the_gate() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    let cfg = config(f.aux.path(), "true").replace("echo a.txt", "git ls-files a.txt");
    write(&d, "vouch.toml", &cfg);
    git(&d, &["add", "vouch.toml"]);
    git(&d, &["commit", "-q", "-m", "ls-files"]);
    // The commit itself changes the check, so main needs its own pass.
    f.run_ok();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // The gate: a staged change commits with its pass.
    stage_passed(&f, "two\n");
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = git_try(&d, &["commit", "-q", "-m", "two"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}", out(&o));
}

// Requirement: RF-EXP-1
// Requirement: RF-EXP-2
#[test]
fn the_export_is_a_repository_at_the_judged_commit_detached() {
    let f = fx(
        "{ git rev-parse HEAD; git symbolic-ref -q HEAD || echo detached; \
         git for-each-ref --format='%(refname)' refs/heads refs/tags; git log --format=%H; \
         git status --porcelain; \
         git check-ignore ign.tmp | sed 's/^/ignored:/'; git check-attr myattr -- ak.txt | sed 's/^/attr:/'; \
         ls -A gl | wc -l | tr -d ' '; } > @/probe",
    );
    let d = f.d().to_path_buf();
    git(&d, &["tag", "v1"]);
    std::fs::write(d.join(".git/info/exclude"), "ign.tmp\n").unwrap();
    std::fs::write(d.join(".git/info/attributes"), "ak.txt myattr=yes\n").unwrap();
    git(&d, &["config", "core.autocrlf", "true"]);
    git(&d, &["config", "filter.up.clean", "cat"]);
    git(&d, &["config", "filter.up.smudge", "cat"]);
    write(&d, ".gitattributes", "*.up filter=up\n");
    write(&d, "x.up", "filtered\n");
    git(
        &d,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,0000000000000000000000000000000000000001,gl",
        ],
    );
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "second"]);
    git(&d, &["branch", "other"]);
    let judged = git(&d, &["rev-parse", "HEAD"]);
    // A later commit: the export of the older one must not follow HEAD.
    write(&d, "later.txt", "x\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "third"]);
    f.run_ok();
    f.arm();
    let o = vouch(&d, &["status", &judged]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let p = f.probe("probe");
    let lines: Vec<&str> = p.lines().collect();
    assert_eq!(lines[0], judged, "{p}");
    assert_eq!(lines[1], "detached", "{p}");
    assert!(lines.contains(&"refs/heads/main"), "{p}");
    assert!(lines.contains(&"refs/heads/other"), "{p}");
    assert!(lines.contains(&"refs/tags/v1"), "{p}");
    assert!(lines.contains(&"ignored:ign.tmp"), "info/exclude: {p}");
    assert!(
        lines.contains(&"attr:ak.txt: myattr: yes"),
        "info/attributes: {p}"
    );
    let log_count = lines.iter().filter(|l| l.len() == 40).count();
    assert_eq!(log_count, 1 + 2, "HEAD and two commits of history: {p}");
    assert_eq!(
        lines[lines.len() - 1],
        "0",
        "a gitlink is an empty directory: {p}"
    );
    assert!(
        !p.contains("?? ") && !p.contains(" M ") && !p.contains(" D "),
        "git status is clean: {p}"
    );
}

fn isolation(f: &Fx) {
    f.run_ok();
    // The commit judged by `status <ref>`.
    let before = snapshot(f.d());
    f.arm();
    let o = vouch(f.d(), &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_same(&before, &snapshot(f.d()));
    assert!(f.aux.path().join("ran").exists(), "the command did not run");
    std::fs::remove_file(f.aux.path().join("ran")).unwrap();
    // The index judged by the hook, with the variables a hook gets.
    std::fs::remove_file(f.aux.path().join("arm")).unwrap();
    stage_passed(f, "two\n");
    f.arm();
    let before = snapshot(f.d());
    let o = pre_commit(f.d(), &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_same(&before, &snapshot(f.d()));
    assert!(f.aux.path().join("ran").exists(), "the command did not run");
}

// Requirement: RF-EXP-2
#[test]
fn a_computed_command_that_writes_the_export_leaves_the_original_alone() {
    let f = fx(VANDAL);
    isolation(&f);
}

// Requirement: RF-EXP-2
#[test]
fn the_same_holds_in_a_linked_worktree() {
    let f = fx(VANDAL).linked();
    isolation(&f);
}

// Requirement: RF-EXP-2
#[test]
fn a_computed_command_gets_no_git_variable() {
    let f = fx("env | grep '^GIT_' > @/env; echo ran > @/ran");
    f.run_ok();
    f.arm();
    let o = vouch_with(f.d(), &["status", "HEAD"], &[("GIT_DIR", "/nonexistent")]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(f.probe("env"), "");
    assert_eq!(f.probe("ran"), "ran\n");
    std::fs::remove_file(f.aux.path().join("ran")).unwrap();
    std::fs::remove_file(f.aux.path().join("arm")).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let o = pre_commit(
        f.d(),
        &[
            (
                "GIT_OBJECT_DIRECTORY",
                &format!("{}/.git/objects", f.d().display()),
            ),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "/nonexistent"),
        ],
    );
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("env"), "");
    assert_eq!(f.probe("ran"), "ran\n");
}

fn vouch_with(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    isolate(&mut c, &quiet_home());
    c.args(args).arg("--dir").arg(dir);
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

// Requirement: RF-EXP-1
#[test]
fn one_tree_has_one_fingerprint_in_the_worktree_the_commit_and_the_index() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    write(
        &d,
        "vouch.toml",
        "[gate]\ndirect_paths = [\"a.txt\", \"vouch.toml\", \"*.dat\"]\n[check.c]\nrun = \"true\"\n\
         inputs = [\"a.txt\"]\ncomputed = \"git ls-files '*.dat'\"\n",
    );
    write(&d, "é-ü.dat", "x\n");
    git(&d, &["config", "core.quotePath", "false"]);
    git(&d, &["add", "."]);
    f.run_ok();
    // The index source, judged by the hook, accepts the pass of the worktree.
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    git(&d, &["commit", "-q", "-m", "more"]);
    // The commit source accepts it too.
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

/// `vouch` run with the umask 0.
fn vouch_open_umask(dir: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(BIN);
    isolate(&mut c, &quiet_home());
    c.args(args).arg("--dir").arg(dir);
    // SAFETY: umask is async-signal-safe and touches no memory.
    unsafe {
        c.pre_exec(|| {
            libc::umask(0);
            Ok(())
        });
    }
    c.output().unwrap()
}

// Requirement: RF-EXP-1
// Requirement: RF-EXP-2
#[test]
fn the_export_config_has_the_allowed_keys_only_with_mode_0600() {
    let f = fx(
        "cp .git/config @/cfg; stat -f %Lp .git/config > @/mode 2>/dev/null || stat -c %a .git/config > @/mode; \
         stat -f %Lp . > @/dirmode 2>/dev/null || stat -c %a . > @/dirmode; \
         git ls-files > @/ls; git config --get core.fsmonitor > @/fsm; git config --get core.quotePath > @/qp; \
         git config --get core.hooksPath > @/hp; true",
    );
    let d = f.d().to_path_buf();
    git(&d, &["config", "core.quotePath", "false"]);
    // A hook command that does nothing: `true` would start a daemon. The
    // export must still say `false`.
    git(&d, &["config", "core.fsmonitor", "/usr/bin/true"]);
    git(&d, &["config", "core.hooksPath", "/nonexistent-hooks"]);
    git(&d, &["config", "sendemail.smtpPass", "TOKEN-SMTP"]);
    git(
        &d,
        &[
            "config",
            "submodule.s.url",
            "https://user:TOKEN-URL@example.com/x",
        ],
    );
    git(&d, &["config", "mytool.secret", "TOKEN-UNKNOWN"]);
    git(&d, &["config", "credential.helper", "TOKEN-CRED"]);
    git(
        &d,
        &[
            "config",
            "remote.origin.url",
            "https://user:TOKEN-REMOTE@example.com/x",
        ],
    );
    write(&d, "é-ü.txt", "x\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "umlaut"]);
    f.run_ok();
    f.arm();
    // With no umask, a directory is only private if vouch made it so.
    let o = vouch_open_umask(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let cfg = f.probe("cfg");
    assert!(!cfg.contains("TOKEN"), "{cfg}");
    assert_eq!(f.probe("mode").trim(), "600");
    assert_eq!(f.probe("dirmode").trim(), "700");
    assert_eq!(f.probe("hp").trim(), "/dev/null");
    assert_eq!(f.probe("fsm").trim(), "false");
    assert_eq!(f.probe("qp").trim(), "false");
    let want = git(&d, &["ls-files"]);
    assert_eq!(f.probe("ls").trim_end(), want);
    assert!(want.contains("é-ü.txt"), "{want}");
}

// Requirement: RF-EXP-1
#[test]
fn filters_that_read_the_original_git_directory_work_in_the_export() {
    let f =
        fx("cat s.dat > @/s; cat extra.txt > @/extra; cat eol.txt > @/eol; git config core.splitIndex > @/split; true");
    let d = f.d().to_path_buf();
    let a = f.aux.path();
    std::fs::write(
        a.join("smudge.sh"),
        "#!/bin/sh\nk=$(cat \"$(git rev-parse --git-dir)/key\") || exit 1\nsed \"s/@@/$k/g\"\n",
    )
    .unwrap();
    std::fs::write(
        a.join("clean.sh"),
        "#!/bin/sh\nk=$(cat \"$(git rev-parse --git-dir)/key\") || exit 1\nsed \"s/$k/@@/g\"\n",
    )
    .unwrap();
    for s in ["smudge.sh", "clean.sh"] {
        let _ = Command::new("chmod").arg("+x").arg(a.join(s)).status();
    }
    std::fs::write(d.join(".git/key"), "KEYVALUE").unwrap();
    git(
        &d,
        &[
            "config",
            "filter.k.smudge",
            a.join("smudge.sh").to_str().unwrap(),
        ],
    );
    git(
        &d,
        &[
            "config",
            "filter.k.clean",
            a.join("clean.sh").to_str().unwrap(),
        ],
    );
    git(&d, &["config", "filter.k.required", "true"]);
    git(&d, &["config", "core.splitIndex", "true"]);
    write(&d, ".gitattributes", "*.dat filter=k\n");
    write(&d, "s.dat", "KEYVALUE secret\n");
    write(&d, "extra.txt", "staged\n");
    write(&d, "eol.txt", "line\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "filtered"]);
    f.run_ok();
    f.arm();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(f.probe("s"), "KEYVALUE secret\n");
    // The index source: an unstaged change of the attributes and a
    // skip-worktree file do not reach the export.
    std::fs::remove_file(a.join("arm")).unwrap();
    stage_passed(&f, "two\n");
    git(&d, &["update-index", "--skip-worktree", "extra.txt"]);
    write(&d, "extra.txt", "worktree\n");
    write(
        &d,
        ".gitattributes",
        "*.dat filter=k\neol.txt text eol=crlf\n",
    );
    f.arm();
    let before = snapshot(&d);
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("s"), "KEYVALUE secret\n");
    assert_eq!(f.probe("extra"), "staged\n");
    assert_eq!(f.probe("eol"), "line\n");
    assert_same(&before, &snapshot(&d));
}

// Requirement: RF-EXP-1
#[test]
fn the_export_itself_makes_no_lazy_fetch_into_a_partial_clone() {
    let f = fx("git ls-files > @/ls; true");
    let d = f.d().to_path_buf();
    let aux = f.aux.path().to_path_buf();
    let srv = aux.join("srv.git");
    git(&d, &["checkout", "-q", "-b", "far"]);
    write(&d, "a.txt", "far\n");
    git(&d, &["commit", "-q", "-am", "far"]);
    git(&d, &["checkout", "-q", "main"]);
    git(&d, &["clone", "-q", "--bare", ".", srv.to_str().unwrap()]);
    git(&srv, &["config", "uploadpack.allowFilter", "true"]);
    git(&srv, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let cl = aux.join("cl");
    git(
        &aux,
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &format!("file://{}", srv.display()),
            cl.to_str().unwrap(),
        ],
    );
    git(&cl, &["checkout", "-q", "main"]);
    git(&cl, &["config", "commit.gpgsign", "false"]);
    let o = vouch(&cl, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = vouch(&cl, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    f.arm();
    // A commit whose blobs this clone lacks: judging it must not fetch.
    let before = snapshot(&cl);
    let o = vouch(&cl, &["status", "origin/far"]);
    assert_ne!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_same(&before, &snapshot(&cl));
}

/// What the export of `w` must show, from the commit and from the index: the
/// files, HEAD, the object format, whether it is shallow, how many commits
/// it has and a blob that HEAD names.
fn shape_ok(w: &Path, f: &Fx) {
    let o = vouch(w, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = vouch(w, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let head = git(w, &["rev-parse", "HEAD"]);
    let shallow = git(w, &["rev-parse", "--is-shallow-repository"]);
    let count = git(w, &["rev-list", "--count", "HEAD"]);
    let blob = git(w, &["cat-file", "-p", "HEAD:a.txt"]);
    let format = git(w, &["rev-parse", "--show-object-format"]);
    let same = |what: &str| {
        assert_eq!(f.probe("head").trim(), head, "HEAD, {what}");
        assert_eq!(f.probe("shallow").trim(), shallow, "shallow, {what}");
        assert_eq!(f.probe("count").trim(), count, "commits, {what}");
        assert_eq!(f.probe("blob").trim(), blob, "blob of HEAD, {what}");
        assert_eq!(f.probe("format").trim(), format, "object format, {what}");
    };
    f.arm();
    let o = vouch(w, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(f.probe("ls").trim(), "a.txt\nvouch.toml");
    same("commit source");
    for p in ["head", "shallow", "count", "blob", "format"] {
        std::fs::remove_file(f.aux.path().join(p)).unwrap();
    }
    write(w, "a.txt", "shape\n");
    let o = vouch(w, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(w, &["add", "a.txt"]);
    let o = pre_commit(w, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("ls").trim(), "a.txt\nvouch.toml");
    same("index source");
}

const LS: &str = "git ls-files > @/ls; git log -1 --format=%H > @/head; \
git rev-parse --is-shallow-repository > @/shallow; git rev-list --count HEAD > @/count; \
git cat-file -p HEAD:a.txt > @/blob; git rev-parse --show-object-format > @/format; true";

// Requirement: RF-EXP-1
#[test]
fn a_linked_worktree_exports() {
    let f = fx(LS).linked();
    let w = f.d().to_path_buf();
    shape_ok(&w, &f);
}

// Requirement: RF-EXP-1
#[test]
fn shallow_clones_export() {
    for depth in ["2", "1"] {
        let f = fx(LS);
        let d = f.d().to_path_buf();
        write(&d, "a.txt", "two\n");
        git(&d, &["commit", "-q", "-am", "two"]);
        let cl = f.aux.path().join(format!("shallow{depth}"));
        git(
            f.aux.path(),
            &[
                "clone",
                "-q",
                &format!("--depth={depth}"),
                &format!("file://{}", d.display()),
                cl.to_str().unwrap(),
            ],
        );
        git(&cl, &["config", "commit.gpgsign", "false"]);
        assert_eq!(git(&cl, &["rev-parse", "--is-shallow-repository"]), "true");
        assert_eq!(
            git(&cl, &["rev-list", "--count", "HEAD"]),
            depth,
            "the clone has {depth} commit(s)"
        );
        shape_ok(&cl, &f);
    }
}

// Requirement: RF-EXP-1
#[test]
fn a_sha256_repository_exports() {
    let repo = tempfile::tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let d = repo.path().to_path_buf();
    init_repo(&d, &["--object-format=sha256"]);
    write(&d, "vouch.toml", &config(aux.path(), LS));
    write(&d, "a.txt", "one\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "init"]);
    let f = Fx {
        repo,
        aux,
        work: d.clone(),
    };
    shape_ok(&d, &f);
}

// Requirement: RF-EXP-2
#[test]
fn the_push_case_sets_the_quarantine_itself() {
    let f = fx(LS);
    let d = f.d().to_path_buf();
    let aux = f.aux.path().to_path_buf();
    let srv = aux.join("srv.git");
    git(&d, &["clone", "-q", "--bare", ".", srv.to_str().unwrap()]);
    // A commit that only the quarantine holds.
    git(&d, &["checkout", "-q", "-b", "feat"]);
    write(&d, "a.txt", "pushed\n");
    f.run_ok();
    git(&d, &["commit", "-q", "-am", "pushed"]);
    let c = git(&d, &["rev-parse", "HEAD"]);
    git(&d, &["checkout", "-q", "main"]);
    let q = srv.join("objects/incoming-test");
    std::fs::create_dir_all(q.join("pack")).unwrap();
    let mut pack = git_cmd(&d)
        .args(["pack-objects", "-q", q.join("pack/pack").to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let list = git(&d, &["rev-list", "--objects", &c, "^main"]);
        pack.stdin
            .take()
            .unwrap()
            .write_all(list.as_bytes())
            .unwrap();
    }
    assert!(pack.wait().unwrap().success());
    std::fs::create_dir_all(srv.join("vouch")).unwrap();
    std::fs::copy(
        d.join(".git/vouch/record.jsonl"),
        srv.join("vouch/record.jsonl"),
    )
    .unwrap();
    let old = git(&srv, &["rev-parse", "main"]);
    let run = |quarantine: bool| {
        let mut cmd = Command::new(BIN);
        isolate(&mut cmd, &quiet_home());
        cmd.args(["hook", "reference-transaction", "prepared"])
            .current_dir(&srv)
            .env("GIT_DIR", &srv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if quarantine {
            cmd.env("GIT_OBJECT_DIRECTORY", &q)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", srv.join("objects"));
        }
        let mut ch = cmd.spawn().unwrap();
        {
            use std::io::Write;
            ch.stdin
                .take()
                .unwrap()
                .write_all(format!("{old} {c} refs/heads/main\n").as_bytes())
                .unwrap();
        }
        ch.wait_with_output().unwrap()
    };
    f.arm();
    let o = run(true);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("ls").trim(), "a.txt\nvouch.toml");
    // The export reads the commit and its blob that only the quarantine has.
    assert_eq!(f.probe("head").trim(), c);
    assert_eq!(f.probe("blob"), "pushed\n");
    let o = run(false);
    assert_ne!(
        code(&o),
        0,
        "the objects are not visible without the quarantine"
    );
}

fn leftovers(tmp: &Path) -> usize {
    std::fs::read_dir(tmp).unwrap().count()
}

// Requirement: RF-EXP-1
#[test]
fn the_export_is_removed_on_success_failure_and_error() {
    let f = fx("true");
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let env = [("TMPDIR", tmp.to_str().unwrap())];
    f.run_ok();
    let o = vouch_with(f.d(), &["status", "HEAD"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(leftovers(&tmp), 0);
    // A failing command stays missing, and the export goes.
    let d = f.d().to_path_buf();
    let cfg = config(f.aux.path(), "true").replace("echo a.txt", "exit 3");
    write(&d, "vouch.toml", &cfg);
    git(&d, &["commit", "-q", "-am", "failing"]);
    let o = vouch_with(&d, &["status", "HEAD"], &env);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("missing   c commit config"), "{}", out(&o));
    assert_eq!(leftovers(&tmp), 0);
    // An error before the command: the index has unmerged paths.
    let f = fx("true");
    let d = f.d().to_path_buf();
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    git(&d, &["checkout", "-q", "-b", "other"]);
    write(&d, "a.txt", "other\n");
    git(&d, &["commit", "-q", "-am", "other"]);
    git(&d, &["checkout", "-q", "main"]);
    write(&d, "a.txt", "main\n");
    git(&d, &["commit", "-q", "-am", "main"]);
    let m = git_try(&d, &["merge", "other"]);
    assert!(!m.status.success());
    let o = vouch_with_pre(&d, tmp.to_str().unwrap());
    assert_ne!(code(&o), 0);
    assert!(err(&o).contains("unmerged"), "{}", err(&o));
    assert_eq!(leftovers(&tmp), 0);
}

fn vouch_with_pre(d: &Path, tmp: &str) -> Output {
    pre_commit(d, &[("TMPDIR", tmp)])
}

// Requirement: RF-EXP-1
#[test]
fn no_export_is_built_without_a_computed_command() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("r");
    std::fs::create_dir(&d).unwrap();
    init_repo(&d, &[]);
    write(
        &d,
        "vouch.toml",
        "[gate]\ndirect_paths = [\"a.txt\"]\n[check.c]\nrun = \"true\"\ninputs = [\"a.txt\"]\n",
    );
    write(&d, "a.txt", "one\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "init"]);
    let real = Command::new("which").arg("git").output().unwrap();
    let real = String::from_utf8_lossy(&real.stdout).trim().to_string();
    let shim = t.path().join("bin");
    std::fs::create_dir(&shim).unwrap();
    let log = t.path().join("log");
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = init ]; then echo init >> {}; fi; done\nexec {real} \"$@\"\n",
        log.display()
    );
    std::fs::write(shim.join("git"), script).unwrap();
    let _ = Command::new("chmod")
        .arg("+x")
        .arg(shim.join("git"))
        .status();
    let path = format!("{}:{}", shim.display(), std::env::var("PATH").unwrap());
    let env = [("PATH", path.as_str())];
    let o = vouch_with(&d, &["run"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch_with(&d, &["status", "HEAD"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    write(&d, "a.txt", "two\n");
    let o = vouch_with(&d, &["run"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(&d, &["add", "a.txt"]);
    let o = pre_commit(&d, &[("PATH", path.as_str())]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert!(
        !log.exists(),
        "git init ran: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

// Requirement: RF-EXP-1
#[test]
fn a_failing_smudge_filter_is_an_error_not_a_pass() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    // A driver with a clean command only is not made required: git would
    // refuse to check out a file that it has no smudge command for.
    git(&d, &["config", "filter.co.clean", "cat"]);
    write(&d, ".gitattributes", "*.co filter=co\n");
    write(&d, "x.co", "clean only\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "clean only"]);
    f.run_ok();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // A driver with a smudge command that fails: git would write the raw
    // blob and say nothing, and the export would pass as a different tree.
    git(&d, &["config", "filter.up.clean", "cat"]);
    git(&d, &["config", "filter.up.smudge", "cat"]);
    write(&d, ".gitattributes", "*.co filter=co\n*.dat filter=up\n");
    write(&d, "y.dat", "data\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "smudged"]);
    f.run_ok();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    git(&d, &["config", "filter.up.smudge", "exit 3"]);
    let before = snapshot(&d);
    let o = vouch(&d, &["status", "HEAD"]);
    assert_ne!(
        code(&o),
        0,
        "a failed smudge passed: {}{}",
        out(&o),
        err(&o)
    );
    assert!(
        err(&o).contains("smudge filter up failed"),
        "{}{}",
        out(&o),
        err(&o)
    );
    assert!(
        err(&o).contains("vouch requires every smudge filter of the repository to succeed"),
        "{}",
        err(&o)
    );
    assert_same(&before, &snapshot(&d));
}

/// A hook of `name` in `dir` that records that it ran.
fn hook(dir: &Path, name: &str, marker: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(
        &p,
        format!("#!/bin/sh\necho {name} >> {}\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// What the export is like under a global configuration that asks for
/// another ref format, object format, template and hooks.
const WHAT: &str = "git rev-parse --show-object-format > @/format; \
if [ -d .git/reftable ]; then echo reftable; else echo files; fi > @/refs; \
{ cat .git/info/exclude 2>/dev/null; true; } | grep -c TPL_MARK > @/n_tpl; ls -A .git/hooks | wc -l | tr -d ' ' > @/n_hooks; \
git rev-parse HEAD > @/head; git for-each-ref --format='%(refname)' > @/heads; \
git -c user.name=t -c user.email=t@e commit -q --allow-empty -m probe; true";

// Requirement: RF-EXP-1
#[test]
fn the_export_ignores_the_global_ref_format_template_and_hooks() {
    let f = fx(WHAT);
    let d = f.d().to_path_buf();
    let aux = f.aux.path().to_path_buf();
    let ran = aux.join("hookrun");
    let tpl = aux.join("tpl");
    std::fs::create_dir_all(tpl.join("info")).unwrap();
    std::fs::write(tpl.join("info/exclude"), "TPL_MARK\n").unwrap();
    hook(&tpl.join("hooks"), "post-commit", &ran);
    let hooks = aux.join("hooks");
    for h in [
        "pre-commit",
        "post-commit",
        "post-index-change",
        "reference-transaction",
    ] {
        hook(&hooks, h, &ran);
    }
    let home = home_with(&format!(
        "[init]\n\tdefaultRefFormat = reftable\n\tdefaultObjectFormat = sha256\n\ttemplateDir = {}\n\
         [core]\n\thooksPath = {}\n",
        tpl.display(),
        hooks.display()
    ));
    let env = [("HOME", home.path().to_str().unwrap())];
    let head = git(&d, &["rev-parse", "HEAD"]);
    f.run_ok();
    let check = |source: &str| {
        assert_eq!(f.probe("format").trim(), "sha1", "{source}");
        assert_eq!(f.probe("refs").trim(), "files", "{source}");
        assert_eq!(f.probe("n_tpl").trim(), "0", "{source}");
        assert_eq!(f.probe("n_hooks").trim(), "0", "{source}");
        assert_eq!(f.probe("head").trim(), head, "{source}");
        assert!(f.probe("heads").contains("refs/heads/main"), "{source}");
        assert_eq!(f.probe("hookrun"), "", "a hook ran: {source}");
    };
    f.arm();
    let o = vouch_with(&d, &["status", "HEAD"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    check("commit source");
    for p in ["format", "refs", "n_tpl", "n_hooks", "head", "heads"] {
        std::fs::remove_file(aux.join(p)).unwrap();
    }
    std::fs::remove_file(aux.join("arm")).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let o = pre_commit_cmd(&d, &env).output().unwrap();
    assert_eq!(code(&o), 0, "{}", err(&o));
    check("index source");
}

// Requirement: RF-EXP-1
#[test]
fn a_hook_of_the_original_does_not_run_during_the_build() {
    let f = fx(WHAT);
    let d = f.d().to_path_buf();
    let ran = f.aux.path().join("hookrun");
    for h in [
        "post-index-change",
        "reference-transaction",
        "post-checkout",
    ] {
        hook(&d.join(".git/hooks"), h, &ran);
    }
    f.run_ok();
    f.arm();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(f.probe("hookrun"), "", "a hook of the original ran");
    // The export of the original's index runs none either.
    std::fs::remove_file(f.aux.path().join("arm")).unwrap();
    stage_passed(&f, "two\n");
    // The test's own `git add` ran the hook of the index change.
    let _ = std::fs::remove_file(&ran);
    f.arm();
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("hookrun"), "", "a hook of the original ran");
}

// Requirement: RF-EXP-1
#[test]
fn a_sparse_checkout_of_the_original_still_exports_every_file() {
    let f = fx("cat sub/b.txt > @/b; git ls-files > @/ls; true");
    let d = f.d().to_path_buf();
    write(&d, "sub/b.txt", "b\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "sub"]);
    git(
        &d,
        &["sparse-checkout", "set", "--no-cone", "a.txt", "vouch.toml"],
    );
    assert!(!d.join("sub/b.txt").exists(), "the original is sparse");
    f.run_ok();
    f.arm();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert_eq!(f.probe("b"), "b\n", "commit source");
    std::fs::remove_file(f.aux.path().join("b")).unwrap();
    std::fs::remove_file(f.aux.path().join("arm")).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("b"), "b\n", "index source");
}

// Requirement: RF-EXP-1
#[test]
fn the_export_of_the_index_has_the_head_of_the_original() {
    let f = fx(
        "git rev-parse HEAD > @/h; git symbolic-ref -q HEAD > @/sym || echo detached > @/sym; \
         git status --porcelain > @/st; true",
    );
    let d = f.d().to_path_buf();
    let head = git(&d, &["rev-parse", "HEAD"]);
    stage_passed(&f, "two\n");
    f.arm();
    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    assert_eq!(f.probe("h").trim(), head);
    assert_eq!(f.probe("sym").trim(), "detached");
    // The staged change and nothing else.
    assert_eq!(f.probe("st").trim_end(), "M  a.txt");
}

/// Poll for `path` to exist.
fn wait_for(path: &Path) {
    for _ in 0..1500 {
        if path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("{} never appeared", path.display());
}

/// The body of a computed command that says it started and then waits on a
/// background process it leaves its pid for.
const WAITS: &str = "touch @/started; sleep 60 & echo $! > @/pid; wait";

/// After a SIGINT: the process ended without success, the export is gone and
/// the command it had started is dead.
fn assert_interrupted(f: &Fx, tmp: &Path, o: &Output) {
    assert_ne!(o.status.code(), Some(0), "{}", err(o));
    assert_eq!(leftovers(tmp), 0, "an export is left");
    let pid: i32 = f.probe("pid").trim().parse().unwrap();
    let mut dead = false;
    for _ in 0..300 {
        // SAFETY: signal 0 only asks whether the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            dead = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(dead, "the computed command is still running");
}

// Requirement: RF-EXP-1
#[test]
fn an_interrupt_in_the_commit_gate_removes_the_export_and_refuses() {
    let f = fx(WAITS);
    let d = f.d().to_path_buf();
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let mut cmd = pre_commit_cmd(&d, &[("TMPDIR", tmp.to_str().unwrap())]);
    let ch = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&f.aux.path().join("pid"));
    // SAFETY: a signal to a child this test started.
    unsafe { libc::kill(ch.id() as i32, libc::SIGINT) };
    let o = ch.wait_with_output().unwrap();
    assert_interrupted(&f, &tmp, &o);
}

// Requirement: RF-EXP-1
#[test]
fn an_interrupt_in_the_ref_gate_removes_the_export_and_refuses() {
    let f = fx(WAITS);
    let d = f.d().to_path_buf();
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let old = git(&d, &["rev-parse", "main"]);
    git(&d, &["checkout", "-q", "-b", "side"]);
    stage_passed(&f, "two\n");
    git(&d, &["commit", "-q", "-m", "two"]);
    let new = git(&d, &["rev-parse", "HEAD"]);
    git(&d, &["checkout", "-q", "main"]);
    f.arm();
    let mut cmd = Command::new(BIN);
    isolate(&mut cmd, &quiet_home());
    cmd.args(["hook", "reference-transaction", "prepared"])
        .current_dir(&d)
        .env("GIT_DIR", d.join(".git"))
        .env("TMPDIR", &tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ch = cmd.spawn().unwrap();
    {
        use std::io::Write;
        ch.stdin
            .take()
            .unwrap()
            .write_all(format!("{old} {new} refs/heads/main\n").as_bytes())
            .unwrap();
    }
    wait_for(&f.aux.path().join("pid"));
    // SAFETY: a signal to a child this test started.
    unsafe { libc::kill(ch.id() as i32, libc::SIGINT) };
    let o = ch.wait_with_output().unwrap();
    assert_interrupted(&f, &tmp, &o);
    assert_eq!(git(&d, &["rev-parse", "main"]), old);
}

// Requirement: RF-EXP-1
#[test]
fn a_colon_in_the_path_of_the_repository_exports() {
    let t = tempfile::Builder::new().prefix("a:b").tempdir().unwrap();
    let f = fx_in(t, LS);
    let d = f.d().to_path_buf();
    assert!(d.to_string_lossy().contains("a:b"));
    shape_ok(&d, &f);
}

// Requirement: RF-EXP-1
#[test]
fn a_newline_in_the_path_of_the_repository_is_a_clear_error() {
    let t = tempfile::Builder::new().prefix("a\nb").tempdir().unwrap();
    let aux = tempfile::tempdir().unwrap();
    let d = t.path().to_path_buf();
    init_repo(&d, &[]);
    write(&d, "vouch.toml", &config(aux.path(), "true"));
    write(&d, "a.txt", "one\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "init"]);
    let o = vouch(&d, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let o = vouch(&d, &["status", "HEAD"]);
    assert_ne!(code(&o), 0, "{}", out(&o));
    assert!(err(&o).contains("newline"), "{}", err(&o));
    assert!(!err(&o).contains("unknown hash algorithm"), "{}", err(&o));
}

/// A repository whose `*.dat` files go through the driver `name` (bytes),
/// with `clean` and `smudge` set to `cat` and a pass for the commit.
fn driver_fx(name: &[u8]) -> Fx {
    let f = fx("true");
    let d = f.d().to_path_buf();
    set_filter(&d, name, "clean", "cat");
    set_filter(&d, name, "smudge", "cat");
    let mut attrs = b"*.dat filter=".to_vec();
    attrs.extend_from_slice(name);
    attrs.push(b'\n');
    std::fs::write(d.join(".gitattributes"), attrs).unwrap();
    write(&d, "y.dat", "data\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "smudged"]);
    f.run_ok();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    f
}

/// `git config filter.<name>.<part> <value>` with a name of any bytes.
fn set_filter(d: &Path, name: &[u8], part: &str, value: &str) {
    use std::os::unix::ffi::OsStringExt;
    let mut key = b"filter.".to_vec();
    key.extend_from_slice(name);
    key.extend_from_slice(format!(".{part}").as_bytes());
    let o = git_cmd(d)
        .arg("config")
        .arg(std::ffi::OsString::from_vec(key))
        .arg(value)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
}

// Requirement: RF-EXP-1
#[test]
fn a_failing_smudge_of_a_driver_with_a_name_that_is_not_utf8_is_an_error() {
    let name = b"na\xe9";
    let f = driver_fx(name);
    let d = f.d().to_path_buf();
    // A commit on a side branch that has a pass, for the gate.
    let old = git(&d, &["rev-parse", "main"]);
    git(&d, &["checkout", "-q", "-b", "side"]);
    stage_passed(&f, "two\n");
    git(&d, &["commit", "-q", "-m", "two"]);
    let new = git(&d, &["rev-parse", "HEAD"]);
    git(&d, &["checkout", "-q", "main"]);
    set_filter(&d, name, "smudge", "exit 3");
    let o = vouch(&d, &["status", "HEAD"]);
    assert_ne!(
        code(&o),
        0,
        "a failed smudge passed: {}{}",
        out(&o),
        err(&o)
    );
    assert!(
        err(&o).contains("smudge filter na"),
        "{}{}",
        out(&o),
        err(&o)
    );
    let o = git_try(&d, &["update-ref", "refs/heads/main", &new, &old]);
    assert!(!o.status.success(), "the gate let it through");
    assert_eq!(git(&d, &["rev-parse", "main"]), old);
}

// Requirement: RF-EXP-1
#[test]
fn a_driver_whose_process_is_set_and_empty_runs_no_filter_and_is_not_required() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    git(&d, &["config", "filter.q.smudge", "exit 3"]);
    git(&d, &["config", "filter.q.process", ""]);
    write(&d, ".gitattributes", "*.dat filter=q\n");
    write(&d, "y.dat", "data\n");
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "q"]);
    f.run_ok();
    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
}

/// A configuration of three checks whose `computed` commands each say they
/// started and wait, once `arm` exists, in the export.
fn multi_config(aux: &Path) -> String {
    let a = aux.display();
    let mut s = String::from("[gate]\ndirect_paths = [\"a.txt\", \"vouch.toml\"]\n");
    for n in 1..=3 {
        s.push_str(&format!(
            "\n[check.c{n}]\nrun = \"true\"\ninputs = [\"a.txt\"]\n\
             computed = '''if [ -f {a}/arm ]; then case \"$PWD\" in *vouch-export-*) touch {a}/s{n}; sleep 60 & echo $! > {a}/p{n}; wait;; esac; fi; echo a.txt'''\n"
        ));
    }
    s
}

// Requirement: RF-EXP-1
#[test]
fn an_interrupt_stops_the_commit_gate_from_starting_the_commands_that_are_left() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    write(&d, "vouch.toml", &multi_config(f.aux.path()));
    git(&d, &["add", "."]);
    git(&d, &["commit", "-q", "-m", "three"]);
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let mut cmd = pre_commit_cmd(&d, &[("TMPDIR", tmp.to_str().unwrap())]);
    let ch = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&f.aux.path().join("s1"));
    let t = std::time::Instant::now();
    // SAFETY: a signal to a child this test started.
    unsafe { libc::kill(ch.id() as i32, libc::SIGINT) };
    let o = ch.wait_with_output().unwrap();
    assert!(
        t.elapsed() < std::time::Duration::from_secs(10),
        "the hook went on for {:?}",
        t.elapsed()
    );
    assert_ne!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(leftovers(&tmp), 0, "an export is left");
    assert!(
        !f.aux.path().join("s2").exists(),
        "a command started after the signal"
    );
    for n in 1..=3 {
        if let Ok(p) = std::fs::read_to_string(f.aux.path().join(format!("p{n}"))) {
            let pid: i32 = p.trim().parse().unwrap();
            let mut dead = false;
            for _ in 0..300 {
                // SAFETY: signal 0 only asks whether the process exists.
                if unsafe { libc::kill(pid, 0) } != 0 {
                    dead = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(dead, "the command of check {n} is still running");
        }
    }
}

// Requirement: RF-GATE-1
#[test]
fn a_signal_after_the_event_was_written_leaves_the_exit_code_of_the_event() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    let old = git(&d, &["rev-parse", "main"]);
    git(&d, &["checkout", "-q", "-b", "side"]);
    stage_passed(&f, "two\n");
    git(&d, &["commit", "-q", "-m", "two"]);
    let new = git(&d, &["rev-parse", "HEAD"]);
    git(&d, &["checkout", "-q", "main"]);
    let events = d.join(".git/vouch/events.jsonl");
    let mut agreed = 0;
    for _ in 0..10 {
        let before = std::fs::metadata(&events).map_or(0, |m| m.len());
        let mut cmd = Command::new(BIN);
        isolate(&mut cmd, &quiet_home());
        cmd.args(["hook", "reference-transaction", "prepared"])
            .current_dir(&d)
            .env("GIT_DIR", d.join(".git"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut ch = cmd.spawn().unwrap();
        {
            use std::io::Write;
            ch.stdin
                .take()
                .unwrap()
                .write_all(format!("{old} {new} refs/heads/main\n").as_bytes())
                .unwrap();
        }
        // The signal comes as soon as the decision is in the log.
        while std::fs::metadata(&events).map_or(0, |m| m.len()) == before {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        // SAFETY: a signal to a child this test started.
        unsafe { libc::kill(ch.id() as i32, libc::SIGINT) };
        let o = ch.wait_with_output().unwrap();
        let text = std::fs::read_to_string(&events).unwrap();
        let last = text.lines().last().unwrap();
        let allowed = last.contains("\"allowed\"");
        assert!(allowed || last.contains("\"refused\""), "{last}");
        assert_eq!(
            o.status.code() == Some(0),
            allowed,
            "exit {:?} against the event {last}: {}",
            o.status.code(),
            err(&o)
        );
        assert_eq!(err(&o).contains("refused"), !allowed, "{}", err(&o));
        agreed += 1;
    }
    assert_eq!(agreed, 10);
}

// Requirement: RF-EXP-1
#[test]
fn a_command_that_survives_the_signal_and_succeeds_does_not_let_the_ref_gate_allow() {
    // The command ignores SIGTERM, signals vouch itself and prints the right
    // path: the decision is a pass, and the signal still refuses. It is the
    // protected branch's check, the last one the gate starts.
    let f = fx("trap '' TERM; kill -INT $PPID; sleep 1");
    let d = f.d().to_path_buf();
    let old = git(&d, &["rev-parse", "main"]);
    git(&d, &["checkout", "-q", "-b", "side"]);
    write(&d, "vouch.toml", &config(f.aux.path(), "true"));
    git(&d, &["add", "vouch.toml"]);
    stage_passed(&f, "two\n");
    git(&d, &["commit", "-q", "-m", "two"]);
    let new = git(&d, &["rev-parse", "HEAD"]);
    git(&d, &["checkout", "-q", "main"]);
    f.arm();
    let mut cmd = Command::new(BIN);
    isolate(&mut cmd, &quiet_home());
    cmd.args(["hook", "reference-transaction", "prepared"])
        .current_dir(&d)
        .env("GIT_DIR", d.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ch = cmd.spawn().unwrap();
    {
        use std::io::Write;
        ch.stdin
            .take()
            .unwrap()
            .write_all(format!("{old} {new} refs/heads/main\n").as_bytes())
            .unwrap();
    }
    let o = ch.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert_eq!(
        err(&o).matches("refused: interrupted").count(),
        1,
        "{}",
        err(&o)
    );
    let ev = out(&vouch(&d, &["events"]));
    assert!(ev.contains("decision=refused"), "{ev}");
    assert!(!ev.contains("decision=allowed"), "{ev}");
}

const COMPUTED_FAILS: &str = "echo noise >&2; echo one >&2; echo two >&2; echo boom >&2; exit 3";

// Requirement: RF-EXP-3
#[test]
fn a_failing_computed_command_is_missing_with_its_reason_in_status_json_and_the_gate() {
    let f = fx(COMPUTED_FAILS);
    let d = f.d().to_path_buf();
    // The commit and the staged change have their passes; only the export
    // fails once the command is armed.
    stage_passed(&f, "two\n");
    f.arm();
    let reason = "computed failed (exit 3): one / two / boom";

    let o = vouch(&d, &["status", "HEAD"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    assert!(
        out(&o).contains(&format!("missing   c commit config: {reason}")),
        "{}",
        out(&o)
    );

    let o = vouch(&d, &["status", "HEAD", "--json"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["checks"][0]["outcome"], "missing", "{v}");
    assert_eq!(v["checks"][0]["reason"], reason, "{v}");
    assert!(v["checks"][0]["fp"].is_null(), "{v}");

    let o = pre_commit(&d, &[]);
    assert_eq!(code(&o), 1, "{}", err(&o));
    assert!(err(&o).contains(reason), "{}", err(&o));
}

// Requirement: RF-EXP-3
#[test]
fn a_failing_computed_command_fails_the_check_in_run_and_records_nothing() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    f.run_ok();
    let cfg = config(f.aux.path(), "true").replace("echo a.txt", "echo boom >&2; exit 3");
    write(&d, "vouch.toml", &cfg);
    let o = vouch(&d, &["run"]);
    assert_eq!(code(&o), 1, "{}{}", out(&o), err(&o));
    let all = format!("{}{}", out(&o), err(&o));
    let line = all
        .lines()
        .find(|l| l.split_whitespace().take(2).eq(["fail", "c"]))
        .unwrap_or_else(|| panic!("no fail line of c: {all}"));
    assert!(line.ends_with("computed failed (exit 3): boom"), "{line}");
    // Not recorded: the record holds only the line of the earlier pass.
    let record = std::fs::read_to_string(d.join(".git/vouch/record.jsonl")).unwrap();
    assert_eq!(record.lines().count(), 1, "{record}");
}

/// A partial clone of the repository of `f`: blobs are fetched on demand from
/// `srv`, `main` is checked out. `origin/far` changes `a.txt` and, with
/// `far_toml`, `vouch.toml`, so those blobs are missing.
fn partial_clone(f: &Fx, far_toml: bool) -> PathBuf {
    let d = f.d().to_path_buf();
    let aux = f.aux.path().to_path_buf();
    let srv = aux.join("srv.git");
    git(&d, &["checkout", "-q", "-b", "far"]);
    write(&d, "a.txt", "far\n");
    if far_toml {
        let t = std::fs::read_to_string(d.join("vouch.toml")).unwrap();
        write(&d, "vouch.toml", &format!("{t}\n# far\n"));
    }
    git(&d, &["commit", "-q", "-am", "far"]);
    // `far` has its pass, so only a failing export can make the gate refuse it.
    f.run_ok();
    git(&d, &["checkout", "-q", "main"]);
    git(&d, &["clone", "-q", "--bare", ".", srv.to_str().unwrap()]);
    git(&srv, &["config", "uploadpack.allowFilter", "true"]);
    git(&srv, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let cl = aux.join("cl");
    git(
        &aux,
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &format!("file://{}", srv.display()),
            cl.to_str().unwrap(),
        ],
    );
    git(&cl, &["checkout", "-q", "main"]);
    git(&cl, &["config", "commit.gpgsign", "false"]);
    git(&cl, &["config", "maintenance.auto", "false"]);
    git(&cl, &["config", "gc.auto", "0"]);
    let o = vouch(&cl, &["hooks", "install"]);
    assert_eq!(code(&o), 0, "{}", err(&o));
    let o = vouch(&cl, &["run"]);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    // The clone gets the pass of `far` too.
    let full = std::fs::read_to_string(d.join(".git/vouch/record.jsonl")).unwrap();
    let rec = cl.join(".git/vouch/record.jsonl");
    let mut text = std::fs::read_to_string(&rec).unwrap();
    text.push_str(&full);
    std::fs::write(&rec, text).unwrap();
    cl
}

/// `vouch hook reference-transaction prepared` for `main` moving from `old`
/// to `new`, as git calls it.
fn ref_gate(d: &Path, old: &str, new: &str) -> Output {
    let mut cmd = Command::new(BIN);
    isolate(&mut cmd, &quiet_home());
    cmd.args(["hook", "reference-transaction", "prepared"])
        .current_dir(d)
        .env("GIT_DIR", d.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut ch = cmd.spawn().unwrap();
    {
        use std::io::Write;
        ch.stdin
            .take()
            .unwrap()
            .write_all(format!("{old} {new} refs/heads/main\n").as_bytes())
            .unwrap();
    }
    ch.wait_with_output().unwrap()
}

/// The object ids of the clone that are on disk: a lazy fetch adds a pack.
fn pack_count(cl: &Path) -> usize {
    std::fs::read_dir(cl.join(".git/objects/pack"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".pack"))
        .count()
}

// Requirement: RF-EXP-1
#[test]
fn a_missing_blob_in_the_export_is_exit_2_naming_it_and_the_gate_refuses() {
    let f = fx("git ls-files > @/ls; true");
    let cl = partial_clone(&f, false);
    f.arm();
    let blob = git(&cl, &["rev-parse", "origin/far:a.txt"]);
    let before = snapshot(&cl);
    let packs = pack_count(&cl);
    let o = vouch(&cl, &["status", "origin/far"]);
    assert_eq!(code(&o), 2, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains(&blob), "{}", err(&o));
    assert!(!err(&o).contains("smudge"), "wrong cause: {}", err(&o));
    assert_eq!(pack_count(&cl), packs, "a pack was fetched");
    assert_same(&before, &snapshot(&cl));

    // The reference gate judges the same commit, which has its pass, through
    // an export. It allows the move in the full repository (control) and
    // refuses it in the clone, naming the missing blob.
    let old = git(&cl, &["rev-parse", "main"]);
    let new = git(&cl, &["rev-parse", "origin/far"]);
    let full = ref_gate(f.d(), &old, &new);
    assert_eq!(code(&full), 0, "{}{}", out(&full), err(&full));
    let o = ref_gate(&cl, &old, &new);
    assert_ne!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(err(&o).contains(&blob), "{}", err(&o));
    assert_eq!(pack_count(&cl), packs, "a pack was fetched");
}

// Requirement: RF-EXP-1
#[test]
fn reading_the_config_of_a_ref_does_not_fetch_into_a_partial_clone() {
    let f = fx("true");
    let cl = partial_clone(&f, true);
    let blob = git(&cl, &["rev-parse", "origin/far:vouch.toml"]);
    let packs = pack_count(&cl);
    let before = snapshot(&cl);
    for args in [
        vec!["status", "origin/far"],
        vec!["status", "HEAD", "--against", "origin/far"],
    ] {
        let o = vouch(&cl, &args);
        assert_eq!(code(&o), 2, "{args:?}: {}{}", out(&o), err(&o));
        assert!(err(&o).contains(&blob), "{args:?}: {}", err(&o));
        assert_eq!(pack_count(&cl), packs, "{args:?}: a pack was fetched");
        assert_same(&before, &snapshot(&cl));
    }
}

/// Set the modification time of `p` far in the past.
fn age(p: &Path) {
    let s = Command::new("touch")
        .args(["-t", "202001010000"])
        .arg(p)
        .status()
        .unwrap();
    assert!(s.success());
}

// Requirement: RF-EXP-1
#[test]
fn prune_removes_leftover_exports_but_not_a_live_one_or_other_directories() {
    let f = fx(WAITS);
    let d = f.d().to_path_buf();
    let tmp = f.aux.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    stage_passed(&f, "two\n");
    f.arm();
    let env = [("TMPDIR", tmp.to_str().unwrap())];

    // A killed run leaves its export with a free lock.
    let mut killed = Command::new(BIN);
    isolate(&mut killed, &quiet_home());
    let mut killed = killed
        .args(["status", "HEAD"])
        .current_dir(&d)
        .env("TMPDIR", &tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&f.aux.path().join("pid"));
    killed.kill().unwrap();
    killed.wait().unwrap();
    let dead: i32 = f.probe("pid").trim().parse().unwrap();
    // SAFETY: stops the background process the killed command left.
    unsafe { libc::kill(dead, libc::SIGKILL) };
    let mut exports: Vec<PathBuf> = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(exports.len(), 1, "{exports:?}");
    let killed_export = exports.pop().unwrap();

    // A running command holds its export.
    std::fs::remove_file(f.aux.path().join("pid")).unwrap();
    let mut live = Command::new(BIN);
    isolate(&mut live, &quiet_home());
    let mut live = live
        .args(["status", "HEAD"])
        .current_dir(&d)
        .env("TMPDIR", &tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&f.aux.path().join("pid"));
    let live_export = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| *p != killed_export)
        .unwrap();

    // Others: no lock file (a background process recreated the directory),
    // a young one, a name that does not match, a symlink to a directory.
    let no_lock = tmp.join("vouch-export-nolock");
    std::fs::create_dir_all(no_lock.join(".git")).unwrap();
    std::fs::write(no_lock.join("x"), "x").unwrap();
    let young = tmp.join("vouch-export-young");
    std::fs::create_dir_all(young.join(".git")).unwrap();
    let other = tmp.join("other-dir");
    std::fs::create_dir(&other).unwrap();
    let target = f.aux.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "x").unwrap();
    let link = tmp.join("vouch-export-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    // The link and its target are both old, and the target has no lock file:
    // only not following the link keeps the target.
    for p in [&killed_export, &live_export, &no_lock, &other, &target] {
        age(p);
    }
    let s = Command::new("touch")
        .args(["-h", "-t", "202001010000"])
        .arg(&link)
        .status()
        .unwrap();
    assert!(s.success());

    let o = vouch_with(&d, &["prune"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("2 leftover export(s)"), "{}", out(&o));
    assert!(!killed_export.exists(), "the killed export is left");
    assert!(!no_lock.exists(), "the export without a lock file is left");
    assert!(live_export.exists(), "a running export was removed");
    assert!(young.exists(), "a young directory was removed");
    assert!(other.exists(), "another directory was removed");
    assert!(
        link.symlink_metadata().is_ok() && target.join("keep").exists(),
        "a symlink was followed"
    );

    // Once the command ended, its export goes.
    // SAFETY: stops the background process of the live command.
    let pid: i32 = f.probe("pid").trim().parse().unwrap();
    live.kill().unwrap();
    live.wait().unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    age(&live_export);
    let o = vouch_with(&d, &["prune", "--json"], &env);
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    let v: serde_json::Value = serde_json::from_str(out(&o).trim()).unwrap();
    assert_eq!(v["pruned"]["exports_removed"], 1, "{v}");
    assert!(!live_export.exists());
}

/// A `git` that reports `version` and otherwise runs the real one, in a
/// directory that goes first in `PATH`.
fn fake_git_path(aux: &Path, version: &str) -> std::ffi::OsString {
    let real = real_git_dir().expect("the real git program");
    let bin = aux.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("git");
    write(
        &bin,
        "git",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'git version {version}'; exit 0; fi\nexec '{}' \"$@\"\n",
            real.join("git").display()
        ),
    );
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![bin, real];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap()
}

// Requirement: RF-EXP-1
#[test]
fn doctor_reports_a_git_older_than_the_minimum_with_its_remedy() {
    let f = fx("true");
    let d = f.d().to_path_buf();
    let doctor = |version: &str| {
        let path = fake_git_path(f.aux.path(), version);
        vouch_with(&d, &["doctor"], &[("PATH", path.to_str().unwrap())])
    };

    let o = doctor("2.44.0");
    assert_eq!(code(&o), 0, "{}{}", out(&o), err(&o));
    assert!(!out(&o).contains("older than"), "{}", out(&o));

    for old in ["2.39.5", "2.34.1"] {
        let o = doctor(old);
        assert_eq!(code(&o), 1, "{old}: {}{}", out(&o), err(&o));
        let line = out(&o)
            .lines()
            .find(|l| l.starts_with("problem: git "))
            .unwrap_or_else(|| panic!("{old}: no git problem: {}", out(&o)))
            .to_string();
        assert!(line.contains(&old[..4]), "{line}");
        assert!(line.contains("older than 2.44"), "{line}");
        assert!(line.ends_with("upgrade git"), "{line}");
    }
}
