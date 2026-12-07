use std::path::{Path, PathBuf};
use std::process::Command;

/// `--dir <path>` (or `--dir=<path>`) must be the last argument.
pub fn check_dir_last(args: &[String]) -> Result<(), String> {
    let args = &args[1..];
    for (i, a) in args.iter().enumerate() {
        if a == "--" {
            break;
        }
        let last = if a == "--dir" {
            i + 2 == args.len()
        } else if a.starts_with("--dir=") {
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

/// Resolve the git work tree root of `dir` and require the config file there.
pub fn resolve(dir: &Path, config: Option<&Path>) -> Result<PathBuf, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!("{} is not in a git work tree", dir.display()));
    }
    let root = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end());
    let config_file = match config {
        Some(c) => root.join(c),
        None => root.join("vouch.toml"),
    };
    if !config_file.is_file() {
        return Err(format!("no vouch.toml in {}", root.display()));
    }
    Ok(root)
}

/// Root for temporary files: `$TMPDIR/vouch`, falling back to `/tmp/vouch`.
#[allow(dead_code)]
pub fn temp_root() -> PathBuf {
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("vouch")
}
