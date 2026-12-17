//! `vouch doctor`: checks the setup and names the remedy of each problem.

use crate::hooks;
use crate::record::{PruneState, Record};
use crate::repo::Repo;
use std::process::ExitCode;

pub fn doctor(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let mut problems: Vec<String> = Vec::new();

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
        Ok((_, p)) => problems.extend(p),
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
