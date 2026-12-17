//! `vouch prune`: drops old record lines and run logs.

use crate::config;
use crate::events;
use crate::hooks;
use crate::record::Record;
use crate::repo::Repo;
use crate::run;
use std::collections::HashSet;
use std::path::Path;
use std::process::ExitCode;

const DAY_MS: i64 = 86_400_000;
const IDLE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Run-log folders of worktrees that no longer exist go whole; those of the
/// others keep the newest `keep_runs` with a `done` marker. Returns
/// `(worktree folders removed, run folders removed)`. Symlinks are skipped.
fn prune_logs(
    logs: &Path,
    live: &HashSet<String>,
    keep_runs: usize,
) -> Result<(usize, usize), String> {
    let rd = match std::fs::read_dir(logs) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(format!("cannot read {}: {e}", logs.display())),
    };
    let (mut gone, mut old) = (0, 0);
    for e in rd.filter_map(|e| e.ok()) {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = e.path();
        if live.contains(e.file_name().to_string_lossy().as_ref()) {
            old += run::prune_runs(&path, keep_runs);
        } else {
            // The worktree may have been added after the list was taken, so
            // only finished runs, or runs idle for a day, are removed, and the
            // folder only when nothing is left.
            old += prune_gone_worktree(&path);
            if std::fs::remove_dir(&path).is_ok() {
                gone += 1;
            }
        }
    }
    Ok((gone, old))
}

/// Remove the run folders of a missing worktree that have a `done` marker or
/// have not been modified for 24 hours; returns how many. Symlinks are skipped.
fn prune_gone_worktree(wt_dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(wt_dir) else {
        return 0;
    };
    let mut removed = 0;
    for e in rd.filter_map(|e| e.ok()) {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = e.path();
        let idle = path
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|d| d > IDLE);
        if (path.join("done").exists() || idle) && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn prune(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let cfg = config::load_for(repo)?;
    let rec = Record::open(root)?;
    rec.verify_trust()?;
    // An overflow means nothing is old enough: keep everything.
    let cutoff = i64::try_from(cfg.run.keep_days)
        .ok()
        .and_then(|d| d.checked_mul(DAY_MS))
        .and_then(|ms| events::now_ms().checked_sub(ms))
        .unwrap_or(i64::MIN);
    let lines = rec.prune_older_than(cutoff)?;
    let live: HashSet<String> = hooks::worktree_tops(root)?
        .iter()
        .filter(|t| t.exists())
        .map(|t| events::worktree_id(t))
        .collect();
    let (gone, old) = prune_logs(&rec.dir().join("logs"), &live, cfg.run.keep_runs as usize)?;
    let mut message = format!(
        "pruned {} record line(s) older than {} day(s), {} kept",
        lines.dropped, cfg.run.keep_days, lines.kept
    );
    if lines.unreadable_kept > 0 {
        message.push_str(&format!(
            " ({} unreadable, kept as they are)",
            lines.unreadable_kept
        ));
    }
    message.push_str(&format!(
        "; removed {gone} run-log folder(s) of removed worktrees and {old} old run folder(s)"
    ));
    if lines.stale_removed > 0 {
        message.push_str(&format!(
            "; removed {} stale temp file(s) of a crashed prune",
            lines.stale_removed
        ));
    }
    let exports = crate::export::remove_leftovers();
    if exports > 0 {
        message.push_str(&format!(
            "; removed {exports} leftover export(s) of killed commands"
        ));
    }
    if json {
        hooks::print_json(
            "prune",
            true,
            &message,
            Some((
                "pruned",
                serde_json::json!({
                    "lines_dropped": lines.dropped,
                    "lines_kept": lines.kept,
                    "unreadable_kept": lines.unreadable_kept,
                    "worktree_log_dirs_removed": gone,
                    "run_dirs_removed": old,
                    "stale_temp_files_removed": lines.stale_removed,
                    "exports_removed": exports,
                }),
            )),
        );
    } else {
        println!("vouch: {message}");
    }
    Ok(ExitCode::SUCCESS)
}
