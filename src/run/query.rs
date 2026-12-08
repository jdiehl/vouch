//! Commands that only read: `which`, `list`, `explain`, `last`, `log`. None
//! of them writes the record, a hint, a run folder or an event.

use super::plan::row_for;
use super::{output, prepare, safe_name, verdict, worktree_id, Line, Prepared, Side, COUNT_ORDER};
use crate::cli::RunArgs;
use crate::config::{self, PathMatcher};
use crate::excerpt::{one_line, Budget, Matchers, Scan, OUTPUT_BYTES, PREFIX};
use crate::record::{self, Loaded, Record};
use crate::repo::Repo;
use crate::scheduler::Outcome;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Put `items` under `key` of `v` while the whole object stays within the
/// output budget; `omitted` counts the rest.
pub(super) fn cap_json(mut v: Value, key: &str, items: Vec<Value>) -> Value {
    let total = items.len();
    let mut used = v.to_string().len() + 40;
    let mut kept: Vec<Value> = Vec::new();
    for c in items {
        used += c.to_string().len() + 1;
        if used > OUTPUT_BYTES {
            break;
        }
        kept.push(c);
    }
    let n = kept.len();
    v[key] = Value::Array(kept);
    if n < total {
        v["omitted"] = json!(total - n);
    }
    v
}

/// The lines as text, as many as the budget holds (counted the larger of the
/// text and the JSON form), then a line that counts the rest.
fn fit(lines: &[String]) -> String {
    let mut out = String::new();
    let mut used = 150;
    for (i, l) in lines.iter().enumerate() {
        let json = serde_json::to_string(l).map_or(l.len() + 2, |s| s.len());
        let cost = l.len().max(json) + 1;
        if used + cost + 40 > OUTPUT_BYTES {
            out.push_str(&format!("... {} more lines\n", lines.len() - i));
            break;
        }
        used += cost;
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Print free text, or the generic JSON object with the text as message.
fn emit(json: bool, command: &str, text: &str) -> ExitCode {
    if json {
        let v = json!({"version": 1, "command": command, "ok": true,
            "message": text.trim_end()});
        println!("{v}");
    } else {
        print!("{text}");
    }
    ExitCode::SUCCESS
}

fn joined(names: &[String]) -> String {
    names
        .iter()
        .map(|n| one_line(n, 200))
        .collect::<Vec<_>>()
        .join(",")
}

// ---- which ----

/// `vouch which <path>...`; `paths` are repository-relative.
pub fn which(repo: &Repo, paths: &[String], json: bool) -> Result<ExitCode, String> {
    // The union of the local and the protected checks as run, plan and status
    // see it, but only from the configs: no fingerprint is computed. A
    // protected check is listed as `name@branch` unless the local config has
    // the same name with the same `inputs`, `run` and `file`; the match can
    // only over-report, never miss.
    let local = config::load_for(repo)?;
    let raw = record::protected_branch(&repo.root)?;
    let branch = super::normalize_branch(&repo.root, &raw, "vouch.branch")?;
    let protected = super::load_protected(&repo.root, &branch)?;
    let mut matchers = Vec::new();
    let mut add = |key: String, c: &config::Check| -> Result<(), String> {
        if !c.inputs.is_empty() {
            matchers.push((
                key,
                c.run.is_some(),
                c.on_file.is_some(),
                PathMatcher::new(&c.inputs)?,
            ));
        }
        Ok(())
    };
    for (name, c) in &local.check {
        add(name.clone(), c)?;
    }
    if let Some(p) = &protected {
        for (name, c) in &p.check {
            let same = local
                .check
                .get(name)
                .is_some_and(|l| l.inputs == c.inputs && l.run == c.run && l.on_file == c.on_file);
            if !same {
                add(format!("{name}@{branch}"), c)?;
            }
        }
    }
    let mut globals = Vec::new();
    for g in [Some(&local), protected.as_ref()].into_iter().flatten() {
        if !g.global.inputs.is_empty() {
            globals.push(PathMatcher::new(&g.global.inputs)?);
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut entries: Vec<Value> = Vec::new();
    for path in paths {
        let shown = one_line(path, 200);
        let global = globals
            .iter()
            .find_map(|m| m.matching_glob(path))
            .map(|g| one_line(g, 200));
        if let Some(g) = &global {
            lines.push(format!("{shown}: every check (global input {g})"));
        }
        let (mut run, mut file) = (Vec::new(), Vec::new());
        for (name, has_run, has_file, m) in &matchers {
            if let Some(glob) = m.matching_glob(path) {
                let glob = one_line(glob, 200);
                if *has_run {
                    lines.push(format!("{shown}: run {name} ({glob})"));
                    run.push(json!({"check": name, "glob": glob}));
                }
                if *has_file {
                    lines.push(format!("{shown}: file {name} ({glob})"));
                    file.push(json!({"check": name, "glob": glob}));
                }
            }
        }
        if run.is_empty() && file.is_empty() && global.is_none() {
            lines.push(format!("{shown}: no check"));
        }
        entries.push(json!({"path": shown, "global": global, "run": run, "file": file}));
    }
    if json {
        let v = json!({"version": 1, "command": "which", "paths": []});
        println!("{}", cap_json(v, "paths", entries));
    } else {
        print!("{}", fit(&lines));
    }
    Ok(ExitCode::SUCCESS)
}

// ---- list ----

/// `vouch list`.
pub fn list(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let p = prepare(repo, &RunArgs::default(), None)?;
    let mut lines = Vec::new();
    let mut entries = Vec::new();
    for item in &p.items {
        let last = item.fp.as_ref().ok().and_then(|fp| {
            p.loaded
                .entries
                .iter()
                .rev()
                .find(|e| e.check == item.name && &e.fp == fp)
                .map(|e| e.outcome.clone())
        });
        let c = &item.check;
        lines.push(format!(
            "{} {} {} after={} not_with={} timeout={}",
            item.key,
            if c.manual { "manual" } else { "-" },
            last.as_deref().unwrap_or("-"),
            joined(&c.after),
            joined(&c.not_with),
            one_line(&c.timeout, 50),
        ));
        entries.push(json!({
            "check": item.key,
            "manual": c.manual,
            "after": c.after.iter().map(|n| one_line(n, 200)).collect::<Vec<_>>(),
            "not_with": c.not_with.iter().map(|n| one_line(n, 200)).collect::<Vec<_>>(),
            "timeout": one_line(&c.timeout, 50),
            "last": last,
        }));
    }
    if json {
        let v = json!({"version": 1, "command": "list", "checks": []});
        println!("{}", cap_json(v, "checks", entries));
        return Ok(ExitCode::SUCCESS);
    }
    if lines.is_empty() {
        println!("vouch list: no checks");
        return Ok(ExitCode::SUCCESS);
    }
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        let more = format!("... {} more checks: vouch list --json\n", lines.len() - i);
        if out.len() + l.len() + 1 + more.len() > OUTPUT_BYTES {
            out.push_str(&more);
            break;
        }
        out.push_str(l);
        out.push('\n');
    }
    print!("{out}");
    Ok(ExitCode::SUCCESS)
}

// ---- explain ----

const SHOWN_FILES: usize = 25;
const SHOWN_OTHER: usize = 10;

fn explain_item(p: &mut Prepared, i: usize, lines: &mut Vec<String>) -> Result<(), String> {
    let side = p.items[i].side;
    lines.push(format!(
        "check {} ({})",
        one_line(&p.items[i].key, 200),
        match side {
            Side::Local => "local config",
            Side::Protected => "protected branch config",
        }
    ));
    match &p.items[i].fp {
        Ok(fp) => lines.push(format!("fingerprint: {fp}")),
        Err(e) => lines.push(format!("fingerprint: error: {}", one_line(e, 200))),
    }
    if p.items[i].check.run.is_none() {
        lines.push("status: no run command (used by vouch file only)".to_string());
    } else {
        let row = row_for(p, i)?;
        let status = match row.action {
            "run" => format!("run: {}", row.text),
            "cached" => format!("cached: {}", row.text),
            "covered" => format!("covered {}", row.text),
            _ => "manual: runs only when named".to_string(),
        };
        lines.push(format!("status: {status}"));
    }
    let c = &p.items[i].check;
    if let Some(cmd) = &c.run {
        lines.push(format!("run: {}", one_line(cmd, 200)));
    }
    if let Some(cmd) = &c.on_file {
        lines.push(format!("on_file: {}", one_line(cmd, 200)));
    }
    if let Some(cmd) = &c.computed {
        lines.push(format!("computed: {}", one_line(cmd, 200)));
    }
    let globs: Vec<String> = c.inputs.iter().map(|g| one_line(g, 100)).collect();
    lines.push(format!("inputs: {}", one_line(&globs.join(", "), 400)));
    if p.items[i].fp.is_err() {
        return Ok(());
    }
    let shared = match side {
        Side::Local => Some(&p.local_shared),
        Side::Protected => p.protected_shared.as_ref(),
    };
    let parts = match shared {
        Some(s) => p.fpr.parts(s, &p.items[i].check)?,
        None => return Ok(()),
    };
    let section = |lines: &mut Vec<String>, label: &str, shown: usize, names: Vec<String>| {
        lines.push(format!("{label}: {}", names.len()));
        for n in names.iter().take(shown) {
            lines.push(format!("  {}", one_line(n, 200)));
        }
        if names.len() > shown {
            lines.push(format!("  ... {} more", names.len() - shown));
        }
    };
    section(
        lines,
        "files",
        SHOWN_FILES,
        parts.files.keys().cloned().collect(),
    );
    section(
        lines,
        "global",
        SHOWN_OTHER,
        parts.global.keys().cloned().collect(),
    );
    // Values are digests: they show that an input changed, never what it is.
    let digest = |v: &String| v.chars().take(12).collect::<String>();
    section(
        lines,
        "env",
        SHOWN_OTHER,
        parts
            .env
            .iter()
            .map(|(k, v)| format!("{k} {}", digest(v)))
            .collect(),
    );
    section(
        lines,
        "versions",
        SHOWN_OTHER,
        parts
            .versions
            .iter()
            .map(|(k, v)| format!("{k} {}", digest(v)))
            .collect(),
    );
    Ok(())
}

/// `vouch explain <check>`.
pub fn explain(repo: &Repo, check: &str, json: bool) -> Result<ExitCode, String> {
    let mut p = prepare(repo, &RunArgs::default(), None)?;
    let found: Vec<usize> = (0..p.items.len())
        .filter(|&i| p.items[i].key == check || p.items[i].name == check)
        .collect();
    if found.is_empty() {
        return Err(format!("unknown check {}", one_line(check, 100)));
    }
    let mut lines = Vec::new();
    for (n, i) in found.into_iter().enumerate() {
        if n > 0 {
            lines.push(String::new());
        }
        explain_item(&mut p, i, &mut lines)?;
    }
    Ok(emit(json, "explain", &fit(&lines)))
}

// ---- last, log ----

/// A run id as `run` makes it; nothing that could name another path.
fn valid_run_id(s: &str) -> bool {
    s.len() <= 40
        && s.starts_with("r-")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A real directory: a symlink is not followed.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// A finished run has its `done` marker (a real file).
fn finished(run_dir: &Path) -> bool {
    std::fs::symlink_metadata(run_dir.join("done")).is_ok_and(|m| m.is_file())
}

/// The run folders of one worktree, newest first. Symlinks are skipped.
fn run_ids(wt_dir: &Path) -> Vec<String> {
    if !real_dir(wt_dir) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(wt_dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_run_id(n))
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}

/// The names of the check logs of a run folder (without `.log`).
fn log_stems(run_dir: &Path) -> Vec<String> {
    if !real_dir(run_dir) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(run_dir) else {
        return Vec::new();
    };
    let mut stems: Vec<String> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".log").map(str::to_string))
        .collect();
    stems.sort();
    stems
}

/// What the record and the run folder say about one run.
struct RunView {
    id: String,
    lines: Vec<Line>,
    /// Logs that no record line explains (discarded, killed or interrupted
    /// checks).
    unrecorded: Vec<String>,
}

fn view_run(loaded: &Loaded, wt_dir: &Path, id: &str) -> RunView {
    let dir = wt_dir.join(id);
    let stems = log_stems(&dir);
    let mut used: HashSet<String> = HashSet::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for e in loaded.entries.iter().filter(|e| e.run == id) {
        let Some(outcome) = COUNT_ORDER
            .iter()
            .copied()
            .find(|o| o.as_str() == e.outcome)
        else {
            continue;
        };
        let key = (e.check.clone(), e.fp.clone());
        // A later line of the same check and fingerprint replaces the first.
        if let Some(at) = seen.iter().position(|k| *k == key) {
            lines.remove(at);
            seen.remove(at);
        }
        let stem = stems
            .iter()
            .find(|s| **s == e.check && !used.contains(*s))
            .or_else(|| {
                stems
                    .iter()
                    .find(|s| s.starts_with(&format!("{}@", e.check)) && !used.contains(*s))
            })
            .cloned();
        if let Some(s) = &stem {
            used.insert(s.clone());
        }
        let name = one_line(stem.as_deref().unwrap_or(&e.check), 200);
        lines.push(Line {
            outcome,
            name,
            check: e.check.clone(),
            config: "local",
            fp: Some(e.fp.clone()),
            attempts: Some(e.attempts),
            secs: Some(e.secs),
            note: (outcome == Outcome::Flaky).then(|| format!("passed on attempt {}", e.attempts)),
            log: stem
                .map(|s| dir.join(format!("{s}.log")))
                .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())),
        });
        seen.push(key);
    }
    let unrecorded = stems
        .into_iter()
        .filter(|s| !used.contains(s))
        .map(|s| one_line(&s, 200))
        .collect();
    RunView {
        id: id.to_string(),
        lines,
        unrecorded,
    }
}

/// The verdict line of `last`: the counts of the run's own verdict line.
fn counts_line(lines: &[Line]) -> String {
    let (v, _) = verdict(lines, lines.len(), false, 0.0);
    let v = v.strip_prefix("vouch: ").unwrap_or(&v);
    let v = v.rsplit_once(" (").map_or(v, |(head, _)| head);
    format!("vouch last: {v}")
}

/// The lines whose text fits `budget` bytes; how many were left out.
fn trim_lines(lines: &[Line], budget: usize) -> (&[Line], usize) {
    let mut used = 0;
    for (i, l) in lines.iter().enumerate() {
        used += l.name.len() + 60 + l.log.as_ref().map_or(0, |p| p.as_os_str().len() + 12);
        if used > budget {
            return (&lines[..i], lines.len() - i);
        }
    }
    (lines, 0)
}

fn unrecorded_line(v: &RunView) -> Option<String> {
    if v.unrecorded.is_empty() {
        return None;
    }
    let mut names = v.unrecorded.join(", ");
    if names.len() > 300 {
        names = format!("{} ...", names.chars().take(300).collect::<String>());
    }
    Some(format!(
        "vouch: no record for {} (discarded, killed or interrupted): {names}",
        v.unrecorded.len()
    ))
}

/// The text of a run view; with `matchers` it holds the failure excerpts.
fn view_text(v: &RunView, matchers: Option<&Matchers>) -> String {
    let (shown, left_out) = trim_lines(&v.lines, 5000);
    let header = format!("vouch last: run {} ({} checks)", v.id, v.lines.len());
    let verdict = if v.lines.is_empty() {
        format!("vouch last: run {}: no recorded results", v.id)
    } else {
        counts_line(&v.lines)
    };
    let mut tail = String::new();
    if left_out > 0 {
        tail.push_str(&format!("... {left_out} more checks\n"));
    }
    if let Some(n) = unrecorded_line(v) {
        tail.push_str(&n);
        tail.push('\n');
    }
    let ex = match matchers {
        Some(m) => {
            let fixed =
                header.len() + 1 + output::text(None, shown, &[], &verdict).len() + tail.len();
            output::excerpts(shown, m, fixed + 150)
        }
        None => Vec::new(),
    };
    let mut out = output::text(Some(&header), shown, &ex, &verdict);
    out.push_str(&tail);
    out
}

/// The run folder to show: the one named, else the newest finished one. The
/// last value is the number of runs in progress that were skipped.
fn pick_run(repo: &Repo, run: Option<&str>) -> Result<(Loaded, PathBuf, String, usize), String> {
    let rec = Record::open(&repo.root)?;
    let loaded = rec.read()?;
    let logs = rec.dir().join("logs");
    if !real_dir(&logs) {
        return Err("no run found for this worktree".to_string());
    }
    let wt_dir = logs.join(worktree_id(&repo.root));
    let (id, running) = match run {
        Some(r) => {
            if !valid_run_id(r) || !real_dir(&wt_dir.join(r)) {
                return Err(format!("unknown run {}", one_line(r, 60)));
            }
            if !finished(&wt_dir.join(r)) {
                return Err(format!("run {r} is in progress"));
            }
            (r.to_string(), 0)
        }
        None => {
            let ids = run_ids(&wt_dir);
            let running = ids.iter().filter(|i| !finished(&wt_dir.join(i))).count();
            let id = ids
                .into_iter()
                .find(|i| finished(&wt_dir.join(i)))
                .ok_or_else(|| {
                    if running > 0 {
                        format!("no finished run found ({running} in progress)")
                    } else {
                        "no run found for this worktree".to_string()
                    }
                })?;
            (id, running)
        }
    };
    Ok((loaded, wt_dir, id, running))
}

fn in_progress_line(n: usize) -> String {
    if n == 0 {
        String::new()
    } else {
        format!(
            "vouch: {n} run{} in progress\n",
            if n == 1 { "" } else { "s" }
        )
    }
}

/// `vouch last`: the summary of the newest finished run, from the record and
/// the run folder.
pub fn last(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let (loaded, wt_dir, id, running) = pick_run(repo, None)?;
    let view = view_run(&loaded, &wt_dir, &id);
    let mut text = view_text(&view, None);
    text.push_str(&in_progress_line(running));
    Ok(emit(json, "last", &text))
}

/// `vouch log [<check>] [--run <id>]`.
pub fn log(
    repo: &Repo,
    check: Option<&str>,
    run: Option<&str>,
    json: bool,
) -> Result<ExitCode, String> {
    let cfg = config::load_for(repo)?;
    let m = Matchers::new(&cfg.run.fail_patterns, &cfg.run.warn_patterns)?;
    let (loaded, wt_dir, id, running) = pick_run(repo, run)?;
    let Some(check) = check else {
        let view = view_run(&loaded, &wt_dir, &id);
        let mut text = view_text(&view, Some(&m));
        text.push_str(&in_progress_line(running));
        return Ok(emit(json, "log", &text));
    };
    // Without --run the newest finished run that has a log of the check.
    let ids = if run.is_some() {
        vec![id]
    } else {
        run_ids(&wt_dir)
            .into_iter()
            .filter(|i| finished(&wt_dir.join(i)))
            .collect()
    };
    let want = safe_name(check);
    for id in ids {
        let dir = wt_dir.join(&id);
        let stems = log_stems(&dir);
        let Some(stem) = stems
            .iter()
            .find(|s| **s == want)
            .or_else(|| stems.iter().find(|s| s.starts_with(&format!("{want}@"))))
        else {
            continue;
        };
        let path = dir.join(format!("{stem}.log"));
        if !std::fs::symlink_metadata(&path).is_ok_and(|md| md.is_file()) {
            continue;
        }
        let head = format!("vouch log: {} (run {id})", one_line(stem, 200));
        let tail = format!("    log: {}", path.display());
        let scan = Scan::of_file(&path, &m);
        let left = OUTPUT_BYTES.saturating_sub(head.len() + tail.len() + 300);
        let ex = Budget::new(left).failure(&scan, stem);
        let mut out = format!("{head}\n");
        for l in &ex {
            out.push_str(PREFIX);
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&tail);
        out.push('\n');
        return Ok(emit(json, "log", &out));
    }
    Err(format!("no log of {} found", one_line(check, 100)))
}
