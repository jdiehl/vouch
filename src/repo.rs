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

/// A git command in `dir`, immune to the caller's git environment.
pub fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    clear_git_env(&mut cmd);
    // Replace refs must not change what a commit contains.
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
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
    }
}
