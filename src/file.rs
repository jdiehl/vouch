//! `vouch file <path>...`: the per-file `on_file` commands, for the
//! after-edit hook. Never cached, never recorded.

use crate::config::{self, Check, PathMatcher};
use crate::excerpt::{self, Budget, Matchers, Scan};
use crate::process::{self, Status};
use crate::repo::Repo;
use crate::run::{install_signal_handlers, SIGNALLED};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// Bytes the result lines may use; the excerpts have their own budget, so
/// the whole stdout stays under `excerpt::OUTPUT_BYTES`.
const LINES_BYTES: usize = 5_000;
const EXCERPT_BYTES: usize = 6_000;
/// Characters of a path shown in a line.
const PATH_CHARS: usize = 200;
/// Bytes of a command's output that are kept (head and tail).
const CAPTURE_BYTES: usize = 1_000_000;

struct Entry {
    path: String,
    /// `None`: no check ran for the path.
    check: Option<String>,
    pass: bool,
    secs: f64,
    note: Option<String>,
    excerpt: Vec<String>,
}

impl Entry {
    fn failed(&self) -> bool {
        self.check.is_some() && !self.pass
    }

    /// The result line, without the excerpt.
    fn line(&self) -> String {
        let Some(check) = &self.check else {
            return match &self.note {
                Some(n) => format!("vouch file: no check for {} ({n})", self.path),
                None => format!("vouch file: no check for {}", self.path),
            };
        };
        let outcome = if self.pass { "pass" } else { "fail" };
        let mut s = format!("{outcome} {check} {} {:.1}s", self.path, self.secs);
        if let Some(n) = &self.note {
            s.push_str("   ");
            s.push_str(n);
        }
        s
    }

    fn text(&self) -> String {
        let mut s = self.line();
        for l in &self.excerpt {
            s.push('\n');
            s.push_str(excerpt::PREFIX);
            s.push_str(l);
        }
        s
    }

    fn json_with(&self, excerpt: &[String]) -> serde_json::Value {
        let outcome = match (&self.check, self.pass) {
            (None, _) => "no_check",
            (_, true) => "pass",
            (_, false) => "fail",
        };
        serde_json::json!({
            "path": self.path,
            "check": self.check,
            "outcome": outcome,
            "secs": if self.check.is_some() { Some((self.secs * 10.0).round() / 10.0) } else { None },
            "note": self.note,
            "excerpt": excerpt,
        })
    }

    fn json(&self) -> serde_json::Value {
        self.json_with(&self.excerpt)
    }

    /// Bytes the entry counts against the lines cap (not its excerpt).
    fn cost(&self) -> usize {
        serde_json::to_string(&self.json_with(&[])).map_or(0, |s| s.len())
    }
}

/// Lexical normalisation: no `.`, `..` resolved against the preceding part.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[derive(Debug, PartialEq)]
enum Kind {
    File,
    Missing,
    Dir,
}

/// The file name as the directory spells it, when the file system matched
/// another case (case-insensitive file systems).
fn real_case(parent: &Path, name: &std::ffi::OsStr) -> std::ffi::OsString {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return name.to_os_string();
    };
    let mut fold = None;
    for e in entries.flatten() {
        let n = e.file_name();
        if n == name {
            return n;
        }
        if n.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase() {
            fold = Some(n);
        }
    }
    fold.unwrap_or_else(|| name.to_os_string())
}

/// The repo-relative path (with `/`) of `arg` and what it is, or the error
/// message (exit 2): not UTF-8, or outside the repository.
fn resolve(root: &Path, base: &Path, arg: &Path) -> Result<(String, Kind), String> {
    let shown = arg.to_string_lossy();
    if arg.to_str().is_none() {
        return Err(format!("{shown}: path is not valid UTF-8"));
    }
    let outside = || format!("{shown}: outside the repository");
    let joined = normalize(&base.join(arg));
    // Resolve symlinks of the directory, so a path through `/tmp` meets the
    // real root git reported.
    // Directories that no longer exist are appended lexically to the longest
    // prefix that does.
    let abs = match (joined.parent(), joined.file_name()) {
        (Some(parent), Some(name)) => {
            let mut existing = parent.to_path_buf();
            let mut rest: Vec<std::ffi::OsString> = Vec::new();
            let base = loop {
                if let Ok(p) = existing.canonicalize() {
                    break p;
                }
                match existing.file_name() {
                    Some(n) => {
                        rest.push(n.to_os_string());
                        existing.pop();
                    }
                    None => break existing,
                }
            };
            let mut p = base;
            for n in rest.iter().rev() {
                p.push(n);
            }
            let name = if rest.is_empty() && p.join(name).symlink_metadata().is_ok() {
                real_case(&p, name)
            } else {
                name.to_os_string()
            };
            p.join(name)
        }
        _ => joined,
    };
    let rel = abs.strip_prefix(root).map_err(|_| outside())?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(
                s.to_str()
                    .ok_or_else(|| format!("{shown}: path is not valid UTF-8"))?,
            ),
            _ => return Err(outside()),
        }
    }
    if parts.is_empty() {
        return Ok((String::new(), Kind::Dir));
    }
    let rel = parts.join("/");
    if abs.symlink_metadata().is_err() {
        return Ok((rel, Kind::Missing));
    }
    // The target of a symlink must stay inside the repository.
    let Ok(target) = abs.canonicalize() else {
        return Ok((rel, Kind::Missing));
    };
    if !target.starts_with(root) {
        return Err(outside());
    }
    let kind = if target.is_dir() {
        Kind::Dir
    } else {
        Kind::File
    };
    Ok((rel, kind))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn command_for(check: &Check, rel: &str) -> Option<String> {
    let on_file = check.on_file.as_ref()?;
    // A name that starts with `-` must not read as an option.
    let arg = if rel.starts_with('-') {
        format!("./{rel}")
    } else {
        rel.to_string()
    };
    Some(on_file.replace("{file}", &shell_quote(&arg)))
}

pub fn file(
    repo: &Repo,
    dir: Option<&Path>,
    paths: &[PathBuf],
    quiet: bool,
    json: bool,
) -> Result<ExitCode, String> {
    let cfg = config::load_for(repo)?;
    let matchers = Matchers::new(&cfg.run.fail_patterns, &cfg.run.warn_patterns)?;
    let mut checks: Vec<(&Check, PathMatcher)> = Vec::new();
    for c in cfg.checks().filter(|c| c.on_file.is_some()) {
        checks.push((c, PathMatcher::new(&c.inputs)?));
    }
    let root = repo
        .root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", repo.root.display()))?;
    let base = match dir {
        Some(d) => d
            .canonicalize()
            .map_err(|e| format!("{}: {e}", d.display()))?,
        None => std::env::current_dir()
            .and_then(|d| d.canonicalize())
            .map_err(|e| format!("cannot read the current directory: {e}"))?,
    };
    // A path that cannot be used is an error before anything runs.
    let mut resolved = Vec::new();
    for arg in paths {
        resolved.push(resolve(&root, &base, arg)?);
    }
    install_signal_handlers();

    let mut budget = Budget::new(EXCERPT_BYTES);
    let mut entries: Vec<Entry> = Vec::new();
    let mut interrupted = false;
    'paths: for (arg, (rel, kind)) in paths.iter().zip(resolved) {
        let shown = excerpt::one_line(&arg.to_string_lossy(), PATH_CHARS);
        let none = |note: Option<&str>| Entry {
            path: shown.clone(),
            check: None,
            pass: true,
            secs: 0.0,
            note: note.map(str::to_string),
            excerpt: Vec::new(),
        };
        let selected: Vec<&(&Check, PathMatcher)> =
            checks.iter().filter(|(_, m)| m.is_match(&rel)).collect();
        if selected.is_empty() {
            entries.push(none(None));
            continue;
        }
        match kind {
            Kind::Missing => {
                entries.push(none(Some("deleted or missing")));
                continue;
            }
            Kind::Dir => {
                entries.push(none(Some("a directory")));
                continue;
            }
            Kind::File => {}
        }
        for (check, _) in selected {
            if SIGNALLED.load(Ordering::SeqCst) {
                interrupted = true;
                break 'paths;
            }
            let cmd = command_for(check, &rel).unwrap_or_default();
            let start = Instant::now();
            let out = process::run_sh_capped(&cmd, &root, check.timeout_dur, CAPTURE_BYTES)?;
            let secs = start.elapsed().as_secs_f64();
            if SIGNALLED.load(Ordering::SeqCst) {
                interrupted = true;
                break 'paths;
            }
            let (pass, note) = match out.status {
                Status::Exit(0) => (true, None),
                Status::Exit(_) => (false, None),
                Status::Signal(n) => (false, Some(format!("signal {n}"))),
                Status::Timeout => (false, Some(format!("timeout after {}", check.timeout))),
            };
            let lines = if pass {
                Vec::new()
            } else {
                let text = String::from_utf8_lossy(&out.stdout);
                let lines = budget.failure(&Scan::of_text(&text, &matchers), &check.name);
                match lines.as_slice() {
                    [l] if l.starts_with("... more: vouch log") => {
                        vec!["... more output omitted".to_string()]
                    }
                    _ => lines,
                }
            };
            entries.push(Entry {
                path: shown.clone(),
                check: Some(check.name.clone()),
                pass,
                secs,
                note,
                excerpt: lines,
            });
        }
    }

    let ran = entries.iter().filter(|e| e.check.is_some()).count();
    let failed = interrupted || entries.iter().any(Entry::failed);
    // Failures are shown before anything else is; the passes and the "no
    // check" lines that do not fit are counted.
    let mut keep = vec![false; entries.len()];
    let mut used = 0;
    let mut room = true;
    for want_fail in [true, false] {
        for (i, e) in entries.iter().enumerate() {
            if e.failed() != want_fail {
                continue;
            }
            let cost = e.cost();
            if room && (used + cost <= LINES_BYTES || used == 0) {
                used += cost;
                keep[i] = true;
            } else {
                room = false;
            }
        }
    }
    let shown: Vec<&Entry> = entries
        .iter()
        .zip(&keep)
        .filter(|(_, k)| **k)
        .map(|(e, _)| e)
        .collect();
    let omitted = entries.len() - shown.len();
    let verdict = if interrupted {
        "vouch file: fail: interrupted".to_string()
    } else if failed {
        "vouch file: fail".to_string()
    } else {
        "vouch file: pass".to_string()
    };
    if json {
        let results: Vec<serde_json::Value> = shown.iter().map(|e| e.json()).collect();
        println!(
            "{}",
            serde_json::json!({
                "version": 1,
                "command": "file",
                "ok": !failed,
                "message": verdict,
                "results": results,
                "omitted": omitted,
            })
        );
    } else {
        if !quiet {
            for e in &shown {
                println!("{}", e.text());
            }
            if omitted > 0 {
                println!("... {omitted} more results not shown");
            }
        }
        // With nothing run, the "no check" lines are the whole answer.
        if quiet || ran > 0 || failed {
            println!("{verdict}");
        }
    }
    Ok(ExitCode::from(u8::from(failed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_single_quotes() {
        assert_eq!(shell_quote("a b'c"), "'a b'\\''c'");
    }

    #[test]
    fn paths_outside_the_root_are_errors() {
        let root = Path::new("/nonexistent-root");
        let e = resolve(
            root,
            Path::new("/nonexistent-root/sub"),
            Path::new("../../x"),
        );
        assert!(e.unwrap_err().ends_with("outside the repository"));
        let e = resolve(root, root, Path::new("/etc/passwd"));
        assert!(e.unwrap_err().ends_with("outside the repository"));
    }

    #[test]
    fn missing_file_inside_the_root() {
        let root = Path::new("/nonexistent-root");
        assert_eq!(
            resolve(
                root,
                Path::new("/nonexistent-root/sub"),
                Path::new("../a/./b.go")
            ),
            Ok(("a/b.go".to_string(), Kind::Missing))
        );
    }

    #[test]
    fn leading_dash_gets_a_prefix() {
        let c = Check {
            on_file: Some("cat {file}".to_string()),
            ..Check::default()
        };
        assert_eq!(command_for(&c, "-x y").unwrap(), "cat './-x y'");
    }
}
