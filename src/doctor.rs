//! `vouch doctor`: checks the setup and names the remedy of each problem.

use crate::hooks;
use crate::record::{PruneState, Record};
use crate::repo::Repo;
use std::process::ExitCode;

/// The oldest git that honors `GIT_NO_LAZY_FETCH`.
const MIN_GIT: (u32, u32) = (2, 44);

/// `(major, minor)` of the text `git --version` prints.
fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let v = text.trim().strip_prefix("git version ")?;
    let mut parts = v.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// A problem when the git on `PATH` is older than the minimum.
fn old_git() -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let found = parse_git_version(&text)?;
    (found < MIN_GIT).then(|| {
        format!(
            "git {}.{} is older than {}.{}: it ignores GIT_NO_LAZY_FETCH, so a partial clone fetches missing objects into the repository during `vouch status` and the gate; upgrade git",
            found.0, found.1, MIN_GIT.0, MIN_GIT.1
        )
    })
}

pub fn doctor(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let mut problems: Vec<String> = Vec::new();

    problems.extend(old_git());

    // core.hooksPath and the hooks.
    match hooks::hooks_dir(root) {
        Ok(dir) => {
            for h in hooks::inspect_all(&dir) {
                problems.extend(h.problem);
            }
        }
        Err(e) => problems.push(e),
    }

    // vouch.branch against [gate] branch of the protected tip's config.
    match hooks::branch_state(root) {
        Ok(b) => problems.extend(b.problem),
        Err(e) => problems.push(e),
    }

    // The record directory and its lines.
    let rec = Record::open(root)?;
    match rec.verify_trust() {
        Err(e) => problems.push(e),
        Ok(()) => {
            for t in rec.stale_prune_temps() {
                problems.push(format!(
                    "{} is left over from a crashed `vouch prune`; run `vouch prune` to remove it",
                    t.display()
                ));
            }
            let loaded = rec.read()?;
            let ig = loaded.ignored;
            let file = rec.file();
            if ig.unparsable > 0 {
                problems.push(format!(
                    "{} line(s) of {} do not parse; readers ignore them and prune keeps them: inspect the file and remove them by hand",
                    ig.unparsable,
                    file.display()
                ));
            }
            if ig.unknown_version > 0 {
                problems.push(format!(
                    "{} line(s) of {} have an unknown `v`; they come from a newer vouch: upgrade vouch",
                    ig.unknown_version,
                    file.display()
                ));
            }
            if let PruneState::Corrupt(why) = rec.read_prune()? {
                problems.push(format!(
                    "{} is corrupt: {why}; the audit cannot tell what was pruned and calls every missing commit possibly pruned: the next `vouch prune` that drops lines rewrites it",
                    rec.dir().join("prune.json").display()
                ));
            }
            if ig.unterminated > 0 {
                problems.push(format!(
                    "the last line of {} is torn (no newline); the next append repairs it, or remove that line",
                    file.display()
                ));
            }
        }
    }

    let ok = problems.is_empty();
    let message = if ok {
        "doctor: no problems".to_string()
    } else {
        format!("doctor: {} problem(s)", problems.len())
    };
    if json {
        hooks::print_json(
            "doctor",
            ok,
            &message,
            Some(("problems", serde_json::json!(problems))),
        );
    } else {
        for p in &problems {
            println!("problem: {p}");
        }
        println!("vouch: {message}");
    }
    Ok(ExitCode::from(u8::from(!ok)))
}

#[cfg(test)]
mod tests {
    use super::parse_git_version;

    #[test]
    fn the_git_version_text_parses() {
        assert_eq!(parse_git_version("git version 2.39.5\n"), Some((2, 39)));
        assert_eq!(
            parse_git_version("git version 2.44.0 (Apple Git-150)"),
            Some((2, 44))
        );
        assert_eq!(
            parse_git_version("git version 2.54.0.windows.1"),
            Some((2, 54))
        );
        assert_eq!(parse_git_version("something else"), None);
    }
}
