//! `vouch plan`: what `run` would do, and why. The decision is the one `run`
//! makes (`prepare`); the hint only words the reason of a `run` line.

use super::{prepare, record, Prepared, Side};
use crate::cli::{PlanArgs, RunArgs};
use crate::excerpt::{one_line, OUTPUT_BYTES};
use crate::hint::{self, Change, Reason};
use crate::record::Standing;
use crate::repo::{git, Repo};
use serde_json::{json, Value};
use std::process::ExitCode;

pub(super) struct Row {
    pub(super) action: &'static str,
    pub(super) name: String,
    check: String,
    config: &'static str,
    fp: Option<String>,
    /// The text after the name.
    pub(super) text: String,
    reason: Option<Value>,
}

fn pass_time(p: &Prepared, x: usize) -> String {
    if p.items[x].fp.is_err() {
        return String::new();
    }
    match super::entry_standing(&p.items, &p.coverers, &p.loaded, x) {
        Standing::Pass(e) => format!("passed {}", e.ts),
        _ => String::new(),
    }
}

/// The plan line of entry `i`, which must have a run command. When the
/// selection is limited to changed paths, the reason of a `run` line is what
/// touches the entry.
pub(super) fn row_for(p: &mut Prepared, i: usize) -> Result<Row, String> {
    let (shared_side, key) = (p.items[i].side, p.items[i].key.clone());
    let item = &p.items[i];
    let mut row = Row {
        action: "manual",
        name: key.clone(),
        check: item.name.clone(),
        config: match shared_side {
            Side::Local => "local",
            Side::Protected => "protected",
        },
        fp: item.fp.as_ref().ok().cloned(),
        text: String::new(),
        reason: None,
    };
    if let Some(y) = p.sel.cover_by[i] {
        row.action = "covered";
        row.text = format!("by {}", p.items[y].key);
    } else if p.sel.runs[i] {
        row.action = "run";
        let touch = p.sel.touch.as_ref().and_then(|t| t[i].clone());
        let failed = super::entry_standing(&p.items, &p.coverers, &p.loaded, i).is_failed();
        if failed {
            // The reason that takes precedence over the others.
            row.text = Reason::Failed.text();
            row.reason = Some(Reason::Failed.json());
        } else if let Some(t) = touch {
            row.text = t.text();
            row.reason = Some(t.json());
        } else {
            let reason = match &p.items[i].fp {
                Err(e) => {
                    row.text = e.clone();
                    Reason::None
                }
                Ok(_) => {
                    let shared = match shared_side {
                        Side::Local => Some(&p.local_shared),
                        Side::Protected => p.protected_shared.as_ref(),
                    };
                    let now = shared.and_then(|s| p.fpr.parts(s, &p.items[i].check).ok());
                    let old = hint::read(p.record.dir(), &key);
                    match &now {
                        Some(now) => hint::reason(old.as_ref(), now),
                        None => Reason::None,
                    }
                }
            };
            if row.text.is_empty() {
                row.text = reason.text();
            }
            row.reason = Some(reason.json());
        }
    } else if p.sel.cached[i] {
        row.action = "cached";
        row.text = pass_time(p, i);
    }
    // Reason texts can hold command output or hint contents: one line,
    // bounded.
    row.text = one_line(&row.text, 200);
    Ok(row)
}

/// The paths changed since `merge-base <base> HEAD`, with how.
fn branch_changes(repo: &Repo, base: Option<&str>) -> Result<Vec<(String, Change)>, String> {
    let root = &repo.root;
    let base = match base {
        Some(b) => b.to_string(),
        None => super::normalize_branch(root, &record::protected_branch(root)?, "vouch.branch")?,
    };
    if base.is_empty() || base.starts_with('-') {
        return Err(format!("invalid ref: {base}"));
    }
    let run = |args: &[&str]| {
        git(root)
            .args(args)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))
    };
    let o = run(&["merge-base", &base, "HEAD"])?;
    if !o.status.success() {
        return Err(format!("no merge base of {base} and HEAD"));
    }
    let mb = String::from_utf8_lossy(&o.stdout).trim().to_string();
    // The work tree against the merge base: commits, staged and unstaged
    // changes, deletions.
    let o = run(&["diff", "--name-status", "-z", "--no-renames", &mb])?;
    if !o.status.success() {
        return Err(format!("cannot compare {base} with the work tree"));
    }
    let mut fields = o.stdout.split(|b| *b == 0).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let path = String::from_utf8(path.to_vec())
            .map_err(|_| format!("path is not valid UTF-8: {}", String::from_utf8_lossy(path)))?;
        let change = match status.first() {
            Some(b'A') => Change::Added,
            Some(b'D') => Change::Removed,
            _ => Change::Changed,
        };
        out.push((path, change));
    }
    let o = run(&["ls-files", "-o", "--exclude-standard", "-z"])?;
    if !o.status.success() {
        return Err("cannot list untracked files".to_string());
    }
    for path in o.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let path = String::from_utf8(path.to_vec())
            .map_err(|_| format!("path is not valid UTF-8: {}", String::from_utf8_lossy(path)))?;
        out.push((path, Change::Added));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

pub fn plan(repo: &Repo, args: &PlanArgs, json: bool) -> Result<ExitCode, String> {
    let changes = if args.branch {
        Some(branch_changes(repo, args.base.as_deref())?)
    } else {
        None
    };
    let run_args = RunArgs {
        against: args.against.clone(),
        ..RunArgs::default()
    };
    let mut p = prepare(repo, &run_args, changes.as_deref())?;
    let mut rows: Vec<Row> = Vec::new();
    for i in 0..p.items.len() {
        if p.items[i].check.run.is_none() {
            continue;
        }
        // A branch plan lists what its changes touch, nothing else.
        let touched = p.sel.touch.as_ref().is_some_and(|t| t[i].is_some());
        if args.branch && !touched {
            continue;
        }
        rows.push(row_for(&mut p, i)?);
    }

    let count = |a: &str| rows.iter().filter(|r| r.action == a).count();
    let mut parts = Vec::new();
    for (a, label) in [
        ("run", "to run"),
        ("cached", "cached"),
        ("manual", "manual"),
        ("covered", "covered"),
    ] {
        if count(a) > 0 {
            parts.push(format!("{} {label}", count(a)));
        }
    }
    if json {
        let checks: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "check": r.check,
                    "config": r.config,
                    "action": r.action,
                    "fp": r.fp,
                    "reason": r.reason,
                })
            })
            .collect();
        let v = json!({"version": 1, "command": "plan", "branch": args.branch, "checks": []});
        println!("{}", super::query::cap_json(v, "checks", checks));
        return Ok(ExitCode::SUCCESS);
    }
    if parts.is_empty() {
        parts.push("nothing to run".to_string());
    }
    let mut out = format!("vouch plan: {}\n", parts.join(", "));
    let width = rows.iter().map(|r| r.name.len()).max().unwrap_or(0);
    for (i, r) in rows.iter().enumerate() {
        let line = format!("{:<8} {:<w$} {}", r.action, r.name, r.text, w = width);
        let line = line.trim_end();
        let more = format!("... {} more checks: vouch plan --json\n", rows.len() - i);
        if out.len() + line.len() + 1 + more.len() > OUTPUT_BYTES {
            out.push_str(&more);
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    print!("{out}");
    Ok(ExitCode::SUCCESS)
}
