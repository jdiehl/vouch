//! The text and JSON form of a run's result.

use super::{format_line, Line};
use crate::excerpt::{self, Budget, Matchers, Scan};
use crate::scheduler::Outcome;
use serde_json::{json, Value};

fn shows_failure(l: &Line) -> bool {
    matches!(
        l.outcome,
        Outcome::Fail | Outcome::Timeout | Outcome::Findings
    )
}

fn shows_warnings(l: &Line) -> bool {
    matches!(l.outcome, Outcome::Pass | Outcome::Flaky)
}

fn log_line(l: &Line) -> Option<String> {
    let log = l.log.as_ref().filter(|_| shows_failure(l))?;
    Some(format!("    log: {}", log.display()))
}

/// The text of a run: header, one block per check, verdict.
pub(super) fn text(
    header: Option<&str>,
    lines: &[Line],
    excerpts: &[Vec<String>],
    verdict: &str,
) -> String {
    let mut out = String::new();
    if let Some(h) = header {
        out.push_str(h);
        out.push('\n');
    }
    let width = lines.iter().map(|l| l.name.len()).max().unwrap_or(0);
    for (i, l) in lines.iter().enumerate() {
        out.push_str(&format_line(l, width));
        out.push('\n');
        for e in excerpts.get(i).into_iter().flatten() {
            out.push_str(excerpt::PREFIX);
            out.push_str(e);
            out.push('\n');
        }
        if let Some(s) = log_line(l) {
            out.push_str(&s);
            out.push('\n');
        }
    }
    out.push_str(verdict);
    out.push('\n');
    out
}

/// The JSON object of a run.
pub(super) fn json(
    run: Option<&str>,
    verdict_word: &str,
    exit: u8,
    secs: f64,
    lines: &[Line],
    excerpts: &[Vec<String>],
    gate: &crate::hooks::GateState,
) -> Value {
    let (gate_word, gate_reason) = gate.json();
    let checks: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            json!({
                "check": l.check,
                "config": l.config,
                "outcome": l.outcome.as_str(),
                "secs": l.secs,
                "fp": l.fp,
                "attempts": l.attempts,
                "note": l.note,
                "log": l.log.as_ref().map(|p| p.display().to_string()),
                "excerpt": excerpts.get(i).cloned().unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "version": 1,
        "command": "run",
        "run": run,
        "verdict": verdict_word,
        "exit": exit,
        "secs": secs,
        "gate": gate_word,
        "gate_reason": gate_reason,
        "checks": checks,
    })
}

/// The excerpt of each line, within what is left of the output budget after
/// `fixed` bytes of everything else. Checks are served in order; a check that
/// finds the budget used up gets a line that names `vouch log`.
pub(super) fn excerpts(lines: &[Line], m: &Matchers, fixed: usize) -> Vec<Vec<String>> {
    let scans: Vec<Option<Scan>> = lines
        .iter()
        .map(|l| {
            let log = l.log.as_ref()?;
            if shows_failure(l) {
                return Some(Scan::of_file(log, m));
            }
            if shows_warnings(l) {
                let s = Scan::of_file(log, m);
                if !s.warnings().is_empty() {
                    return Some(s);
                }
            }
            None
        })
        .collect();
    // Room for the line that refers to the log, for every check that has one.
    let reserve: usize = lines
        .iter()
        .zip(&scans)
        .filter(|(_, s)| s.is_some())
        .map(|(l, _)| excerpt::more_cost(&l.name))
        .sum();
    let left = excerpt::OUTPUT_BYTES.saturating_sub(fixed + reserve);
    let mut budget = Budget::new(left);
    lines
        .iter()
        .zip(&scans)
        .map(|(l, s)| match s {
            Some(s) if shows_failure(l) => budget.failure(s, &l.name),
            Some(s) => budget.warnings(s, &l.name),
            None => Vec::new(),
        })
        .collect()
}
