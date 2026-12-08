//! `vouch plan`: what `run` would do, and why. The decision is the one `run`
//! makes (`prepare`); the hint only words the reason of a `run` line.

use super::{prepare, Item, Prepared, Side};
use crate::cli::{PlanArgs, RunArgs};
use crate::excerpt::{one_line, OUTPUT_BYTES};
use crate::hint::{self, Reason};
use crate::repo::Repo;
use serde_json::{json, Value};
use std::process::ExitCode;

fn kept_len(v: &Value) -> usize {
    v["checks"].as_array().map_or(0, Vec::len)
}

struct Row {
    action: &'static str,
    name: String,
    check: String,
    config: &'static str,
    fp: Option<String>,
    /// The text after the name.
    text: String,
    reason: Option<Value>,
}

fn pass_time(p: &Prepared, item: &Item) -> String {
    let Ok(fp) = &item.fp else {
        return String::new();
    };
    p.loaded
        .entries
        .iter()
        .rev()
        .find(|e| e.check == item.name && &e.fp == fp && e.is_pass())
        .map(|e| format!("passed {}", e.ts))
        .unwrap_or_default()
}

pub fn plan(repo: &Repo, args: &PlanArgs, json: bool) -> Result<ExitCode, String> {
    if args.branch {
        return Err("plan --branch is not implemented yet".to_string());
    }
    let mut p = prepare(repo, &RunArgs::default())?;
    let mut rows: Vec<Row> = Vec::new();
    for (i, item) in p.items.iter().enumerate() {
        if item.check.run.is_none() {
            continue;
        }
        let mut row = Row {
            action: "manual",
            name: item.key.clone(),
            check: item.name.clone(),
            config: match item.side {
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
            let reason = match &item.fp {
                Err(e) => {
                    row.text = e.clone();
                    Reason::None
                }
                Ok(_) => {
                    let shared = match item.side {
                        Side::Local => Some(&p.local_shared),
                        Side::Protected => p.protected_shared.as_ref(),
                    };
                    let now = shared.and_then(|s| p.fpr.parts(s, &item.check).ok());
                    let old = hint::read(p.record.dir(), &item.key);
                    let r = match &now {
                        Some(now) => hint::reason(old.as_ref(), now),
                        None => Reason::None,
                    };
                    row.text = r.text();
                    r
                }
            };
            row.reason = Some(reason.json());
        } else if p.sel.cached[i] {
            row.action = "cached";
            row.text = pass_time(&p, item);
        }
        // Reason texts can hold command output or hint contents: one line,
        // bounded.
        row.text = one_line(&row.text, 200);
        rows.push(row);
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
        // Entries are kept while the whole object stays within the budget;
        // `omitted` counts the rest.
        let total = checks.len();
        let mut used = 120;
        let mut kept: Vec<Value> = Vec::new();
        for c in checks {
            used += c.to_string().len() + 1;
            if used > OUTPUT_BYTES {
                break;
            }
            kept.push(c);
        }
        let mut v = json!({"version": 1, "command": "plan", "branch": false, "checks": kept});
        if kept_len(&v) < total {
            v["omitted"] = json!(total - kept_len(&v));
        }
        println!("{v}");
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
