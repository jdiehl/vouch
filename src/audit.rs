//! `vouch status <ref> --since <base>`: the audit of the commits that landed.

use crate::config::{Check, Config};
use crate::excerpt::{one_line, OUTPUT_BYTES};
use crate::fingerprint::Memo;
use crate::record::Record;
use crate::refname::{resolve_commit, shown};
use crate::repo::{git, Repo};
use crate::run;
use crate::status::{
    fit_lines, judge_with_local, keep_within, name_list, side_word, Judgement, LINE_CHARS,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;

/// The most lines of one kind (`weakened`; `merge`, `error` and `missing`).
const LINES: usize = 20;
/// The most checks a `missing` line names.
const NAMED: usize = 3;
/// The most `missing` entries of one commit and the most characters of its
/// `error` in the JSON, tried in turn until every failing commit fits the
/// output budget.
const CAPS: [(usize, usize); 4] = [(20, 300), (3, 120), (0, 40), (0, 10)];
/// The longest check name in the JSON.
const NAME_CHARS: usize = 80;

/// What the audit found at one commit.
enum Outcome {
    Pass,
    Missing(Judgement),
    Merge,
    Error(String),
}

struct Audited {
    commit: String,
    result: Outcome,
}

/// One entry of the list of changed config.
#[derive(Debug, Clone, PartialEq)]
struct Weakened {
    commit: String,
    check: Option<String>,
    /// The JSON word of the change.
    change: &'static str,
}

impl Weakened {
    /// The words of the text form.
    fn words(&self) -> &'static str {
        match self.change {
            "removed" => "removed",
            "definition" => "definition changed",
            "manual" => "made manual",
            "coverage" => "coverage changed",
            "global" => "global inputs changed",
            "env" => "env changed",
            "versions" => "versions changed",
            "gate" => "gate changed",
            "retries" => "retries changed",
            "require" => "require changed",
            "timeout" => "timeout changed",
            _ => "config deleted",
        }
    }

    fn line(&self) -> String {
        let detail = match &self.check {
            Some(c) => format!("{} {c}", self.words()),
            None => self.words().to_string(),
        };
        one_line(
            &format!("{:<9} {} {detail}", "weakened", short(&self.commit)),
            LINE_CHARS,
        )
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

fn git_ok(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    git(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))
}

/// The commit configs of one audit, each read once, by the code the gate uses.
struct Configs<'a> {
    root: &'a Path,
    cache: HashMap<String, Result<Option<Config>, run::ConfigFault>>,
}

impl Configs<'_> {
    /// `role` names the commit in an error (`the commit`, `the parent`); the
    /// config is read once whatever the role.
    fn get(&mut self, commit: &str, role: &str) -> Result<Option<Config>, String> {
        let c = match self.cache.get(commit) {
            Some(c) => c.clone(),
            None => {
                let c = run::read_config_at(self.root, commit);
                self.cache.insert(commit.to_string(), c.clone());
                c
            }
        };
        c.map_err(|e| e.text(&format!("{role} {}", short(commit))))
    }
}

fn check_changes(commit: &str, name: &str, old: &Check, new: &Check, out: &mut Vec<Weakened>) {
    let mut add = |change: &'static str| {
        out.push(Weakened {
            commit: commit.to_string(),
            check: Some(name.to_string()),
            change,
        });
    };
    if old.run != new.run
        || old.inputs != new.inputs
        || old.computed != new.computed
        || old.findings_exit != new.findings_exit
    {
        add("definition");
    }
    if new.manual && !old.manual {
        add("manual");
    }
    if old.covers != new.covers {
        add("coverage");
    }
    if old.retries != new.retries {
        add("retries");
    }
    if old.require != new.require {
        add("require");
    }
    if old.timeout_dur != new.timeout_dur {
        add("timeout");
    }
}

/// What `commit` changed in the config of its (first) parent.
fn changes(commit: &str, old: &Option<Config>, new: &Option<Config>) -> Vec<Weakened> {
    let mut out = Vec::new();
    let Some(old) = old else {
        return out;
    };
    let Some(new) = new else {
        out.push(Weakened {
            commit: commit.to_string(),
            check: None,
            change: "config_deleted",
        });
        return out;
    };
    for (name, o) in &old.check {
        match new.check.get(name) {
            None => out.push(Weakened {
                commit: commit.to_string(),
                check: Some(name.clone()),
                change: "removed",
            }),
            Some(n) => check_changes(commit, name, o, n, &mut out),
        }
    }
    // A new check that covers others can switch them off; one without
    // `covers` only tightens.
    for (name, n) in &new.check {
        if !old.check.contains_key(name) && !n.covers.is_empty() {
            out.push(Weakened {
                commit: commit.to_string(),
                check: Some(name.clone()),
                change: "coverage",
            });
        }
    }
    let mut whole = |changed: bool, change: &'static str| {
        if changed {
            out.push(Weakened {
                commit: commit.to_string(),
                check: None,
                change,
            });
        }
    };
    whole(old.global.inputs != new.global.inputs, "global");
    whole(old.env != new.env, "env");
    whole(old.versions != new.versions, "versions");
    whole(
        old.gate.branch != new.gate.branch || old.gate.direct_paths != new.gate.direct_paths,
        "gate",
    );
    out
}

fn is_ancestor(root: &Path, base: &str, tip: &str) -> Result<bool, String> {
    let o = git_ok(root, &["merge-base", "--is-ancestor", base, tip])?;
    match o.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "cannot compare {} with {}",
            short(base),
            short(tip)
        )),
    }
}

/// `(commit, parents)` of `<base>..<tip>`, oldest first.
fn range(root: &Path, base: &str, tip: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let o = git_ok(
        root,
        &[
            "rev-list",
            "--parents",
            "--topo-order",
            "--reverse",
            &format!("{base}..{tip}"),
        ],
    )?;
    if !o.status.success() {
        return Err(format!("cannot list {}..{}", short(base), short(tip)));
    }
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| {
            let mut f = l.split(' ').map(str::to_string);
            let c = f.next().unwrap_or_default();
            (c, f.collect())
        })
        .collect())
}

/// Judge one commit; the changed config it brings is added to `weakened`.
fn judge_commit(
    root: &Path,
    configs: &mut Configs,
    loaded: &crate::record::Loaded,
    memo: &Memo,
    commit: &str,
    parents: &[String],
    weakened: &mut Vec<Weakened>,
) -> Outcome {
    let sh = short(commit);
    let own = configs.get(commit, "the commit");
    let parent = parents
        .first()
        .map(|p| (p.clone(), configs.get(p, "the parent")));
    if let (Ok(o), Some((_, Ok(p)))) = (&own, &parent) {
        weakened.extend(changes(commit, p, o));
    }
    if parents.len() > 1 {
        return Outcome::Merge;
    }
    let own = match own {
        Ok(c) => c,
        Err(m) => return Outcome::Error(m),
    };
    let (protected, label) = match parent {
        None => (None, sh.to_string()),
        Some((p, Ok(cfg))) => (cfg, short(&p).to_string()),
        Some((_, Err(m))) => return Outcome::Error(m),
    };
    if own.is_none() && protected.is_none() {
        return Outcome::Error(if parents.is_empty() {
            format!("no vouch.toml in {sh}")
        } else {
            format!("no vouch.toml in {sh} or its parent")
        });
    }
    match judge_with_local(root, commit, &label, own, protected, loaded, memo) {
        Ok(j) if j.passed() => Outcome::Pass,
        Ok(j) => Outcome::Missing(j),
        Err(m) => Outcome::Error(m),
    }
}

fn missing_detail(j: &Judgement) -> String {
    let mut names: Vec<String> = j
        .missing
        .iter()
        .take(NAMED)
        .map(|m| m.described())
        .collect();
    if j.missing.len() > NAMED {
        names.push(format!("and {} more", j.missing.len() - NAMED));
    }
    format!(
        "{} of {} entries missing: {}",
        j.missing.len(),
        j.entries,
        names.join(", ")
    )
}

impl Audited {
    fn violation(&self) -> bool {
        !matches!(self.result, Outcome::Pass)
    }

    fn line(&self) -> String {
        let (kind, detail) = match &self.result {
            Outcome::Merge => ("merge", "merge commit".to_string()),
            Outcome::Error(m) => ("error", m.clone()),
            Outcome::Missing(j) => ("missing", missing_detail(j)),
            Outcome::Pass => ("pass", String::new()),
        };
        one_line(
            &format!("{kind:<9} {} {detail}", short(&self.commit)),
            LINE_CHARS,
        )
    }

    /// The JSON of the commit with at most `cap.0` entries of `missing` and
    /// `cap.1` characters of `error`; `missing_omitted` counts the entries
    /// left out (0 when nothing was cut).
    fn json(&self, (cap, error_chars): (usize, usize)) -> Value {
        let mut omitted = 0;
        let (result, missing, error) = match &self.result {
            Outcome::Pass => ("pass", Value::Null, Value::Null),
            Outcome::Merge => ("merge", Value::Null, Value::Null),
            Outcome::Error(m) => ("error", Value::Null, json!(one_line(m, error_chars))),
            Outcome::Missing(j) => {
                omitted = j.missing.len().saturating_sub(cap);
                (
                    "missing",
                    Value::Array(
                        j.missing
                            .iter()
                            .take(cap)
                            .map(|m| {
                                json!({"check": one_line(&m.name, NAME_CHARS),
                                    "config": side_word(m.side), "reason": m.reason})
                            })
                            .collect(),
                    ),
                    Value::Null,
                )
            }
        };
        json!({
            "commit": self.commit,
            "result": result,
            "missing": missing,
            "missing_omitted": omitted,
            "error": error,
            "pass_may_be_pruned": null,
        })
    }
}

/// What the audit found, ready to print.
struct Report {
    rev: String,
    tip: String,
    base: String,
    base_name: String,
    ancestor: bool,
    commits: Vec<Audited>,
    weakened: Vec<Weakened>,
}

impl Report {
    fn unpassed(&self) -> usize {
        self.commits.iter().filter(|c| c.violation()).count()
    }

    fn passed(&self) -> bool {
        self.ancestor && self.unpassed() == 0
    }

    fn range_text(&self) -> String {
        format!("{}..{}", short(&self.base), short(&self.tip))
    }

    fn verdict(&self) -> String {
        let range = self.range_text();
        if !self.ancestor {
            return format!(
                "vouch status: fail: {} is not an ancestor of {}, nothing judged",
                short(&self.base),
                short(&self.tip)
            );
        }
        let bad = self.unpassed();
        if bad > 0 {
            let names: Vec<String> = self
                .commits
                .iter()
                .filter(|c| c.violation())
                .map(|c| short(&c.commit).to_string())
                .collect();
            format!(
                "vouch status: fail: {bad} of {} commits not passed in {range} ({})",
                self.commits.len(),
                name_list(&names)
            )
        } else if self.commits.is_empty() {
            format!("vouch status: pass: 0 commits in {range}")
        } else {
            format!(
                "vouch status: pass: {} commits passed in {range} (0 audited earlier)",
                self.commits.len()
            )
        }
    }

    fn print_text(&self) {
        let base_line = format!("vouch: base: {} -> {}", shown(&self.base_name), self.base);
        let verdict = self.verdict();
        let mut lines: Vec<String> = Vec::new();
        let mut room = OUTPUT_BYTES.saturating_sub(base_line.len() + 1 + verdict.len() + 1);
        println!("{base_line}");
        if !self.ancestor {
            let line = one_line(
                &format!(
                    "{:<9} {} is not an ancestor of {}",
                    "ancestry",
                    short(&self.base),
                    short(&self.tip)
                ),
                LINE_CHARS,
            );
            println!("{line}");
            println!("{verdict}");
            return;
        }
        // Room is kept for the headline and the count lines before any line
        // is printed; the violations come first in the budget.
        let header = format!(
            "vouch: warning: config changed in {} (informational):",
            self.range_text()
        );
        let weak_total = self.weakened.len();
        let viol: Vec<&Audited> = self.commits.iter().filter(|c| c.violation()).collect();
        if weak_total > 0 {
            room = room.saturating_sub(header.len() + 1 + format!("... {weak_total} more\n").len());
        }
        if !viol.is_empty() {
            room =
                room.saturating_sub(format!("... {} more commits not passed\n", viol.len()).len());
        }
        lines.extend(viol.iter().take(LINES).map(|c| c.line()));
        let shown_v = fit_lines(&lines, room);
        room -= lines[..shown_v].iter().map(|l| l.len() + 1).sum::<usize>();
        let weak_lines: Vec<String> = self
            .weakened
            .iter()
            .take(LINES)
            .map(Weakened::line)
            .collect();
        let shown_w = fit_lines(&weak_lines, room);
        if weak_total > 0 {
            println!("{header}");
            for l in &weak_lines[..shown_w] {
                println!("{l}");
            }
            if weak_total > shown_w {
                println!("... {} more", weak_total - shown_w);
            }
        }
        for l in &lines[..shown_v] {
            println!("{l}");
        }
        if viol.len() > shown_v {
            println!("... {} more commits not passed", viol.len() - shown_v);
        }
        println!("{verdict}");
    }

    fn print_json(&self) {
        let code = u8::from(!self.passed());
        let mut obj = json!({
            "version": 1,
            "command": "status",
            "ref": shown(&self.rev),
            "commit": self.tip,
            "verdict": if self.passed() { "pass" } else { "fail" },
            "exit": code,
            "gate": null,
            "gate_reason": null,
            "since": self.base,
            "ancestor": self.ancestor,
            "checks": null,
            "audited_written": 0,
            "audit_note": null,
        });
        // Passes go first when the budget is short, then the last failures,
        // then the last entries of the changed-config list.
        let size = |v: &Value| v.to_string().len() + 1;
        let room = OUTPUT_BYTES.saturating_sub(obj.to_string().len() + 80);
        // The longest cap for `missing` at which every failing commit fits.
        let cap = CAPS
            .iter()
            .copied()
            .find(|cap| {
                let failing: usize = self
                    .commits
                    .iter()
                    .filter(|c| c.violation())
                    .map(|c| size(&c.json(*cap)))
                    .sum();
                failing <= room
            })
            .unwrap_or(CAPS[CAPS.len() - 1]);
        let mut commits: Vec<(Value, bool)> = self
            .commits
            .iter()
            .map(|c| (c.json(cap), c.violation()))
            .collect();
        let mut weak: Vec<Value> = self
            .weakened
            .iter()
            .map(|w| {
                json!({"commit": w.commit,
                    "check": w.check.as_deref().map(|c| one_line(c, NAME_CHARS)),
                    "change": w.change})
            })
            .collect();
        let mut omitted = 0;
        let need: usize = commits.iter().map(|(v, _)| size(v)).sum::<usize>()
            + weak.iter().map(size).sum::<usize>();
        let mut over = need.saturating_sub(room);
        if over > 0 {
            let mut kept = Vec::new();
            for (v, bad) in commits {
                if !bad && over > 0 {
                    over = over.saturating_sub(size(&v));
                    omitted += 1;
                } else {
                    kept.push((v, bad));
                }
            }
            commits = kept;
        }
        // Failures and the list: whatever still does not fit goes from the end.
        let sizes: Vec<usize> = commits
            .iter()
            .map(|(v, _)| size(v))
            .chain(weak.iter().map(size))
            .collect();
        let n_commits = commits.len();
        let keep = keep_within(&sizes, room);
        if keep < sizes.len() {
            omitted += sizes.len() - keep;
            if keep >= n_commits {
                weak.truncate(keep - n_commits);
            } else {
                commits.truncate(keep);
                weak.clear();
            }
        }
        obj["commits"] = if self.ancestor {
            Value::Array(commits.into_iter().map(|(v, _)| v).collect())
        } else {
            json!([])
        };
        obj["weakened"] = Value::Array(weak);
        if omitted > 0 {
            obj["omitted"] = json!(omitted);
        }
        println!("{obj}");
    }
}

/// `vouch status <rev> --since <base_name>`.
pub fn audit(repo: &Repo, rev: &str, base_name: &str, json_out: bool) -> Result<ExitCode, String> {
    let root = &repo.root;
    let tip = resolve_commit(root, rev)?;
    let base = resolve_commit(root, base_name)?;
    let loaded = Record::open(root)?.read()?;
    let ancestor = is_ancestor(root, &base, &tip)?;
    let mut commits = Vec::new();
    let mut weakened = Vec::new();
    if ancestor {
        let memo = Memo::default();
        let mut configs = Configs {
            root,
            cache: HashMap::new(),
        };
        for (commit, parents) in range(root, &base, &tip)? {
            let result = judge_commit(
                root,
                &mut configs,
                &loaded,
                &memo,
                &commit,
                &parents,
                &mut weakened,
            );
            if run::SIGNALLED.load(Ordering::SeqCst) {
                eprintln!("vouch: interrupted");
                if json_out {
                    println!(
                        "{}",
                        json!({"version": 1, "command": "status",
                            "error": {"exit": 1, "message": "interrupted"}})
                    );
                }
                return Ok(ExitCode::from(1));
            }
            commits.push(Audited { commit, result });
        }
    }
    let report = Report {
        rev: rev.to_string(),
        tip,
        base,
        base_name: base_name.to_string(),
        ancestor,
        commits,
        weakened,
    };
    if json_out {
        report.print_json();
    } else {
        report.print_text();
    }
    Ok(ExitCode::from(u8::from(!report.passed())))
}
