use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A git command in `dir`, immune to the caller's git environment.
pub fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(var);
    }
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
