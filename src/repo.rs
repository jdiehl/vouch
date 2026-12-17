use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Git variables that would redirect git or change its configuration.
const GIT_ENV_FIXED: [&str; 15] = [
    "GIT_REPLACE_REF_BASE",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CEILING_DIRECTORIES",
];

/// The names among `present` that must not reach a child: the fixed ones and
/// every `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>`.
fn git_env_to_clear(present: impl Iterator<Item = OsString>) -> Vec<OsString> {
    let mut out: Vec<OsString> = GIT_ENV_FIXED.iter().map(OsString::from).collect();
    for name in present {
        let s = name.to_string_lossy();
        let numbered = |prefix: &str| {
            s.strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        if numbered("GIT_CONFIG_KEY_") || numbered("GIT_CONFIG_VALUE_") {
            out.push(name.clone());
        }
    }
    out
}

/// Remove the variables that redirect git from `cmd`'s environment.
pub fn clear_git_env(cmd: &mut Command) {
    for var in git_env_to_clear(std::env::vars_os().map(|(k, _)| k)) {
        cmd.env_remove(var);
    }
}

/// The few git variables a hook keeps for every git call it makes: the git
/// directory git gave it, the quarantine of a push in progress and the index
/// of the commit in progress.
static HOOK_ENV: std::sync::OnceLock<Vec<(&'static str, OsString)>> = std::sync::OnceLock::new();

/// Set once by `vouch hook`; every [`git`] command carries these variables.
pub fn set_hook_env(vars: Vec<(&'static str, OsString)>) {
    let _ = HOOK_ENV.set(vars);
}

/// Every variable among `present` that begins with `GIT_`.
fn all_git_env(present: impl Iterator<Item = OsString>) -> Vec<OsString> {
    present
        .filter(|n| n.as_encoded_bytes().starts_with(b"GIT_"))
        .collect()
}

/// Remove every variable that begins with `GIT_` from `cmd`'s environment.
pub fn clear_all_git_env(cmd: &mut Command) {
    clear_git_env(cmd);
    for var in all_git_env(std::env::vars_os().map(|(k, _)| k)) {
        cmd.env_remove(var);
    }
}

/// The value of one of the variables a hook keeps (see [`set_hook_env`]);
/// `None` outside a hook or when git did not set it.
pub fn hook_var(name: &str) -> Option<OsString> {
    HOOK_ENV
        .get()?
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.clone())
}

/// A git command in `dir`, immune to the caller's git environment and to
/// forged files that hide a commit's parents (grafts, a commit-graph).
/// Every git call of vouch starts here.
pub fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    clear_all_git_env(&mut cmd);
    // Replace refs and a graft file must not change what a commit contains.
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd.env("GIT_GRAFT_FILE", "/dev/null");
    // A partial clone must not fetch a missing object into the original.
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    if let Some(vars) = HOOK_ENV.get() {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }
    cmd.args([
        "-c",
        "core.commitGraph=false",
        "-c",
        "advice.graftFileDeprecated=false",
    ]);
    cmd.arg("-C").arg(dir);
    cmd
}

/// `--dir <path>` (or `--dir=<path>`) must be the last argument.
/// Arguments after a bare `--` are positionals and not scanned.
pub fn check_dir_last(args: &[OsString]) -> Result<(), String> {
    let args = args.get(1..).unwrap_or(&[]);
    for (i, a) in args.iter().enumerate() {
        if a == "--" {
            break;
        }
        let last = if a == "--dir" {
            i + 2 == args.len()
        } else if a.as_encoded_bytes().starts_with(b"--dir=") {
            i + 1 == args.len()
        } else {
            continue;
        };
        if last {
            return Ok(());
        }
        return Err("--dir <path> must be the last argument".to_string());
    }
    Ok(())
}

pub struct Repo {
    pub root: PathBuf,
    /// The config file; `None` when the command does not need one.
    #[allow(dead_code)]
    pub config: Option<PathBuf>,
}

/// Resolve the git work tree root of `dir`; when `need_config`, also the config file.
/// A relative `config` is taken from `dir` (the directory vouch works in).
pub fn resolve(
    dir: Option<&Path>,
    config: Option<&Path>,
    need_config: bool,
) -> Result<Repo, String> {
    let work_dir = dir.unwrap_or_else(|| Path::new("."));
    let out = git(work_dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!("{} is not in a git work tree", work_dir.display()));
    }
    let root = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end());
    if !need_config {
        return Ok(Repo { root, config: None });
    }
    let config_file = match config {
        None => {
            let f = root.join("vouch.toml");
            if !f.is_file() {
                return Err(format!("no vouch.toml in {}", root.display()));
            }
            f
        }
        Some(c) => {
            let given = work_dir.join(c);
            let found = given
                .canonicalize()
                .ok()
                .filter(|p| p.is_file())
                .ok_or_else(|| format!("config {} not found", c.display()))?;
            let canon_root = root.canonicalize().unwrap_or_else(|_| root.clone());
            if !found.starts_with(&canon_root) {
                return Err(format!("config {} is outside the repository", c.display()));
            }
            found
        }
    };
    Ok(Repo {
        root,
        config: Some(config_file),
    })
}

/// Repository-relative, `/`-separated forms of `paths`, which are relative to
/// `dir` (else the working directory). The paths need not exist.
pub fn relative_paths(
    root: &Path,
    dir: Option<&Path>,
    paths: &[PathBuf],
) -> Result<Vec<String>, String> {
    use std::path::Component;
    let base = match dir {
        Some(d) => d
            .canonicalize()
            .map_err(|e| format!("{}: {e}", d.display()))?,
        None => std::env::current_dir()
            .and_then(|d| d.canonicalize())
            .map_err(|e| format!("cannot read the working directory: {e}"))?,
    };
    let top = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut out = Vec::new();
    for p in paths {
        let joined = if p.is_absolute() {
            p.clone()
        } else {
            base.join(p)
        };
        // Lexical normalisation: `.` and `..` need no file.
        let mut norm = PathBuf::new();
        for c in joined.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    norm.pop();
                }
                other => norm.push(other.as_os_str()),
            }
        }
        let rel: PathBuf = if let Ok(r) = norm.strip_prefix(&top) {
            r.to_path_buf()
        } else {
            // An absolute path through a symlinked prefix (a temp dir): the
            // deepest ancestor that is the root; the rest is not resolved.
            norm.ancestors()
                .find(|a| a.canonicalize().is_ok_and(|c| c == top))
                .and_then(|a| norm.strip_prefix(a).ok())
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("{}: outside the repository", p.display()))?
        };
        let parts: Option<Vec<&str>> = rel.iter().map(|s| s.to_str()).collect();
        let parts = parts.ok_or_else(|| format!("{}: not valid UTF-8", p.display()))?;
        out.push(if parts.is_empty() {
            ".".to_string()
        } else {
            parts.join("/")
        });
    }
    Ok(out)
}

/// `rel` with every real directory replaced by the tracked and untracked
/// files under it.
pub fn expand_dirs(root: &Path, rel: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for p in rel {
        let md = std::fs::symlink_metadata(root.join(&p));
        // A path on disk that is not a directory is itself. A directory
        // lists tracked and untracked files; a path that is gone lists the
        // tracked files that were under it.
        if md.as_ref().is_ok_and(|m| !m.is_dir()) {
            out.push(p);
            continue;
        }
        let flags = if md.is_ok() { "-co" } else { "-c" };
        // The path is literal: a name like `:(glob)docs` is not a pathspec.
        let o = git(root)
            .arg("--literal-pathspecs")
            .args(["ls-files", flags, "--exclude-standard", "-z", "--"])
            .arg(&p)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !o.status.success() {
            return Err(format!("cannot list files under {p}"));
        }
        let before = out.len();
        for f in o.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            out.push(
                String::from_utf8(f.to_vec()).map_err(|_| "path is not valid UTF-8".to_string())?,
            );
        }
        // A path with no files stays a path: the list must not become empty.
        if out.len() == before {
            out.push(p);
        }
    }
    // First occurrence wins; the order the caller gave stays.
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_variables_are_cleared() {
        let present = [
            "PATH",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_12",
            "GIT_CONFIG_KEY_x",
        ]
        .into_iter()
        .map(OsString::from);
        let clear = git_env_to_clear(present);
        for must in [
            "GIT_DIR",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_12",
        ] {
            assert!(clear.contains(&OsString::from(must)), "{must}");
        }
        assert!(!clear.contains(&OsString::from("PATH")));
        assert!(!clear.contains(&OsString::from("GIT_CONFIG_KEY_x")));
    }

    #[test]
    fn git_command_removes_them() {
        let cmd = git(Path::new("."));
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_os_string())
            .collect();
        assert!(removed.contains(&OsString::from("GIT_CONFIG_PARAMETERS")));
        assert!(removed.contains(&OsString::from("GIT_INDEX_FILE")));
        assert!(removed.contains(&OsString::from("GIT_REPLACE_REF_BASE")));
        let set: Vec<_> = cmd
            .get_envs()
            .filter(|(k, v)| *k == "GIT_NO_REPLACE_OBJECTS" && *v == Some("1".as_ref()))
            .collect();
        assert_eq!(set.len(), 1);
        let graft: Vec<_> = cmd
            .get_envs()
            .filter(|(k, v)| *k == "GIT_GRAFT_FILE" && *v == Some("/dev/null".as_ref()))
            .collect();
        assert_eq!(graft.len(), 1);
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args
            .windows(2)
            .any(|w| w == ["-c", "core.commitGraph=false"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-c", "advice.graftFileDeprecated=false"]));
    }

    #[test]
    fn every_git_variable_is_cleared_but_not_others() {
        let present = ["PATH", "GIT_SHALLOW_FILE", "GIT_AUTHOR_NAME", "GITX"]
            .into_iter()
            .map(OsString::from);
        let all = all_git_env(present);
        assert_eq!(
            all,
            vec![
                OsString::from("GIT_SHALLOW_FILE"),
                OsString::from("GIT_AUTHOR_NAME")
            ]
        );
    }
}
