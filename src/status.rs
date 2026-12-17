//! `vouch status [<ref>]`: whether a commit passed every required check.

use crate::config::Config;
use crate::excerpt::{one_line, OUTPUT_BYTES};
use crate::export;
use crate::fingerprint::{is_computed_error, Fingerprinter, Memo, Source};
use crate::hint::FAILED_TEXT;
use crate::record::{Loaded, Record};
use crate::repo::{git, Repo};
use crate::run::{self, Side};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;

/// One required entry without a pass.
#[derive(Debug, Clone)]
pub struct Missing {
    /// The check's name in the record.
    pub name: String,
    /// The shown name: `<name>@<branch>` for a protected entry.
    pub key: String,
    /// The config that defines the entry.
    pub side: Side,
    /// `None` when the entry's `computed` command failed.
    pub fp: Option<String>,
    /// Why it is missing, when there is a reason (`failed after its last pass`).
    pub reason: Option<String>,
}

impl Missing {
    /// The name with its reason, for the refusal of the gate.
    pub fn described(&self) -> String {
        match &self.reason {
            Some(r) => format!("{} ({r})", self.key),
            None => self.key.clone(),
        }
    }
}

/// What `status` found at one commit.
#[derive(Debug, Clone)]
pub struct Judgement {
    /// The full id of the commit.
    pub commit: String,
    /// Required entries (not manual, with a command).
    pub entries: usize,
    pub missing: Vec<Missing>,
}

impl Judgement {
    pub fn passed(&self) -> bool {
        self.missing.is_empty()
    }
}

fn git_out(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    git(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))
}

use crate::refname::resolve_commit;

/// Whether any check of the configs has a `computed` command.
fn has_computed(local: &Config, protected: Option<&Config>) -> bool {
    local
        .check
        .values()
        .chain(protected.into_iter().flat_map(|p| p.check.values()))
        .any(|c| c.computed.is_some())
}

/// Judge `rev` against the union of its own `vouch.toml` and the protected
/// branch's (or of the commit `against` names). Prints nothing.
pub fn judge(repo: &Repo, rev: &str, against: Option<&str>) -> Result<Judgement, String> {
    let root = &repo.root;
    let side = run::load_protected_side(root, against)?;
    let commit = resolve_commit(root, rev)?;
    let loaded = Record::open(root)?.read()?;
    judge_with(root, &commit, &side.label, side.config, &loaded)
}

/// Like [`fingerprints`](run::fingerprints), but stops starting `computed`
/// commands once the process was signalled.
fn fingerprints(
    fpr: &mut Fingerprinter,
    cfg: &Config,
    shared: &crate::fingerprint::Shared,
) -> run::Fingerprints {
    cfg.check
        .iter()
        .map(|(n, c)| {
            let fp = if run::SIGNALLED.load(Ordering::SeqCst) {
                Err("interrupted".to_string())
            } else {
                fpr.check(shared, c)
            };
            (n.clone(), fp)
        })
        .collect()
}

/// [`judge`] with everything the gate resolves itself: the commit id, the
/// protected side (its config as it was before the update) and the record
/// loaded once for the decision.
pub fn judge_with(
    root: &Path,
    commit: &str,
    branch: &str,
    protected: Option<Config>,
    loaded: &Loaded,
) -> Result<Judgement, String> {
    let short = &commit[..commit.len().min(7)];
    let local = run::load_config_at(root, commit, short)?;
    if run::SIGNALLED.load(Ordering::SeqCst) {
        return Err("interrupted".to_string());
    }
    if local.is_none() && protected.is_none() {
        return Err(format!("no vouch.toml at {short} or on {branch}"));
    }
    judge_with_local(
        root,
        commit,
        branch,
        local,
        protected,
        loaded,
        &Memo::default(),
    )
}

/// [`judge_with`] with the commit's own config already read (`None`: the
/// commit has none; at least one side must have a config). `branch` names the
/// protected side in the keys of its entries.
pub fn judge_with_local(
    root: &Path,
    commit: &str,
    branch: &str,
    local: Option<Config>,
    protected: Option<Config>,
    loaded: &Loaded,
    memo: &Memo,
) -> Result<Judgement, String> {
    let commit = commit.to_string();
    let local = local.unwrap_or_default();

    // `computed` commands run in an export of the commit; no export is made
    // when no check has one.
    let export = if has_computed(&local, protected.as_ref()) {
        Some(export::commit(root, &commit)?)
    } else {
        None
    };
    let export_dir = export
        .as_ref()
        .map_or_else(|| root.to_path_buf(), |e| e.path().to_path_buf());
    let mut fpr = Fingerprinter::with_memo(
        root,
        Source::Commit {
            rev: commit.clone(),
            export_dir,
        },
        Some(memo),
    )?;
    judge_source(&mut fpr, commit, &local, protected, branch, loaded)
}

/// The staged `vouch.toml` (of the hook's index); `None` when it is not staged.
fn load_config_index(root: &Path) -> Result<Option<Config>, String> {
    let o = git_out(root, &["ls-files", "-s", "-z", "--", "vouch.toml"])?;
    if !o.status.success() {
        return Err("cannot read the index".to_string());
    }
    if o.stdout.is_empty() {
        return Ok(None);
    }
    let o = git_out(root, &["show", ":vouch.toml"])?;
    if !o.status.success() {
        return Err("cannot read the staged vouch.toml".to_string());
    }
    let text = String::from_utf8(o.stdout)
        .map_err(|_| "staged vouch.toml: not valid UTF-8".to_string())?;
    Config::parse(&text)
        .map(Some)
        .map_err(|m| format!("staged vouch.toml: {m}"))
}

/// What the `pre-commit` gate needs to know about the staged content.
pub struct IndexJudgement {
    pub judgement: Judgement,
    /// Entries whose fingerprint of the work tree differs from the one of the
    /// index: a tracked input changed, deleted or unstaged, or an untracked
    /// input exists.
    pub differing: Vec<String>,
}

/// Judge the index (`GIT_INDEX_FILE` of the hook, through the hook
/// environment) the way [`judge_with`] judges a commit, and compare it with
/// the work tree.
pub fn judge_index(
    root: &Path,
    branch: &str,
    protected: Option<Config>,
    loaded: &Loaded,
) -> Result<IndexJudgement, String> {
    let local = load_config_index(root)?;
    if local.is_none() && protected.is_none() {
        return Err(format!("no vouch.toml staged or on {branch}"));
    }
    let local = local.unwrap_or_default();
    // `computed` commands of the index run in an export of it.
    let export = if has_computed(&local, protected.as_ref()) {
        Some(export::index(root)?)
    } else {
        None
    };
    let mut idx = Fingerprinter::new(root, Source::Index { index_file: None })?;
    if let Some(e) = &export {
        idx = idx.with_export(e.path());
    }
    let mut wt = Fingerprinter::new(root, Source::Worktree)?;
    let mut differing = Vec::new();
    let mut compare = |cfg: &Config, name_suffix: &str| -> Result<(), String> {
        let interrupted = || -> Result<(), String> {
            if run::SIGNALLED.load(Ordering::SeqCst) {
                Err("interrupted".to_string())
            } else {
                Ok(())
            }
        };
        interrupted()?;
        let si = idx.shared(cfg)?;
        interrupted()?;
        let sw = wt.shared(cfg)?;
        for (n, c) in &cfg.check {
            if c.run.is_none() {
                continue;
            }
            interrupted()?;
            let (staged, work) = (idx.check(&si, c), wt.check(&sw, c));
            // A failing `computed` command of the index is its own reason
            // (the entry is missing with it), not a difference.
            let computed_failed = staged.as_ref().is_err_and(|e| is_computed_error(e));
            if staged != work && !computed_failed {
                differing.push(format!("{n}{name_suffix}"));
            }
        }
        Ok(())
    };
    compare(&local, "")?;
    if let Some(p) = &protected {
        compare(p, &format!("@{branch}"))?;
    }
    let judgement = judge_source(
        &mut idx,
        "index".to_string(),
        &local,
        protected,
        branch,
        loaded,
    )?;
    Ok(IndexJudgement {
        judgement,
        differing,
    })
}

/// The judging shared by commits and the index: fingerprints from `fpr`,
/// both configs merged into entries, each entry needs a pass in `loaded`.
fn judge_source(
    fpr: &mut Fingerprinter,
    commit: String,
    local: &Config,
    protected: Option<Config>,
    branch: &str,
    loaded: &Loaded,
) -> Result<Judgement, String> {
    let local_shared = fpr.shared(local)?;
    let protected_shared = protected.as_ref().map(|c| fpr.shared(c)).transpose()?;
    let local_fps = fingerprints(fpr, local, &local_shared);
    let protected_fps = match (&protected, &protected_shared) {
        (Some(c), Some(s)) => Some(fingerprints(fpr, c, s)),
        _ => None,
    };
    let (items, map) = run::build_items(
        local,
        protected.as_ref(),
        branch,
        &local_fps,
        protected_fps.as_ref(),
    );
    let covers = run::covers_of(&items, &map);
    let coverers = run::coverers_of(items.len(), &covers);

    let mut entries = 0;
    let mut missing = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if !item.has_command() || item.check.manual {
            continue;
        }
        // A failing `computed` command makes the entry missing; any other
        // fingerprint error is an error of the command.
        let (fp, computed_reason) = match &item.fp {
            Ok(fp) => (Some(fp.clone()), None),
            Err(e) if is_computed_error(e) => (None, Some(e.clone())),
            Err(e) => return Err(format!("check {}: {e}", item.key)),
        };
        entries += 1;
        let standing = run::entry_standing(&items, &coverers, loaded, i);
        if !standing.is_pass() {
            missing.push(Missing {
                name: item.name.clone(),
                key: item.key.clone(),
                side: item.side,
                fp,
                reason: computed_reason
                    .or_else(|| standing.is_failed().then(|| FAILED_TEXT.to_string())),
            });
        }
    }
    Ok(Judgement {
        commit,
        entries,
        missing,
    })
}

fn config_label(side: Side) -> &'static str {
    match side {
        Side::Local => "commit config",
        Side::Protected => "protected branch config",
    }
}

/// `vouch status`: print the judgement and give the exit code.
pub fn status(
    repo: &Repo,
    git_ref: Option<&str>,
    since: Option<&str>,
    against: Option<&str>,
    json: bool,
) -> Result<ExitCode, String> {
    let rev = git_ref.unwrap_or("HEAD");
    run::install_signal_handlers();
    if let Some(base) = since {
        if against.is_some() {
            return Err("--against cannot be combined with --since".to_string());
        }
        return crate::audit::audit(repo, rev, base, json);
    }
    let judged = judge(repo, rev, against);
    // The temporary export is gone by now: `judge` has returned.
    if run::SIGNALLED.load(Ordering::SeqCst) {
        eprintln!("vouch: interrupted");
        if json {
            println!(
                "{}",
                serde_json::json!({"version": 1, "command": "status",
                    "error": {"exit": 1, "message": "interrupted"}})
            );
        }
        return Ok(ExitCode::from(1));
    }
    let j = judged?;
    let short = &j.commit[..7];
    let code = u8::from(!j.passed());
    if json {
        let checks: Vec<_> = j
            .missing
            .iter()
            .map(|m| {
                serde_json::json!({
                    "check": m.name,
                    "config": side_word(m.side),
                    "outcome": "missing",
                    "fp": m.fp,
                    "reason": m.reason,
                })
            })
            .collect();
        // `gate` and `gate_reason` are not determined yet: `null`.
        let mut obj = serde_json::json!({
            "version": 1,
            "command": "status",
            "ref": crate::refname::shown(rev),
            "commit": j.commit,
            "verdict": if j.passed() { "pass" } else { "fail" },
            "exit": code,
            "gate": null,
            "gate_reason": null,
            "since": null,
            "ancestor": null,
            "commits": null,
            "weakened": null,
            "audited_written": null,
            "audit_note": null,
        });
        let used = obj.to_string().len() + 40;
        let sizes: Vec<usize> = checks.iter().map(|c| c.to_string().len() + 1).collect();
        let kept = keep_within(&sizes, OUTPUT_BYTES.saturating_sub(used));
        let total = checks.len();
        obj["checks"] = serde_json::Value::Array(checks.into_iter().take(kept).collect());
        if kept < total {
            obj["omitted"] = serde_json::json!(total - kept);
        }
        println!("{obj}");
    } else {
        let names: Vec<String> = j.missing.iter().map(|m| m.key.clone()).collect();
        let verdict = if j.passed() {
            format!(
                "vouch status: pass: {} entries passed at {short}",
                j.entries
            )
        } else {
            format!(
                "vouch status: fail: {} of {} entries missing at {short} ({})",
                j.missing.len(),
                j.entries,
                name_list(&names)
            )
        };
        // With `--against` the protected entries carry their `@<short>`.
        let shown = |m: &Missing| {
            if against.is_some() {
                m.key.clone()
            } else {
                m.name.clone()
            }
        };
        let width = j
            .missing
            .iter()
            .take(MISSING_LINES)
            .map(|m| shown(m).chars().count())
            .max()
            .unwrap_or(0);
        let lines: Vec<String> = j
            .missing
            .iter()
            .take(MISSING_LINES)
            .map(|m| {
                let reason = m
                    .reason
                    .as_ref()
                    .map_or(String::new(), |r| format!(": {r}"));
                one_line(
                    &format!(
                        "{:<9} {:<width$} {}{reason}",
                        "missing",
                        shown(m),
                        config_label(m.side)
                    ),
                    LINE_CHARS,
                )
            })
            .collect();
        let more_cost = format!("... {} more entries\n", j.missing.len()).len();
        let room = OUTPUT_BYTES.saturating_sub(verdict.len() + 1 + more_cost);
        let shown = fit_lines(&lines, room);
        for l in &lines[..shown] {
            println!("{l}");
        }
        if j.missing.len() > shown {
            println!("... {} more entries", j.missing.len() - shown);
        }
        println!("{verdict}");
    }
    Ok(ExitCode::from(code))
}

/// The most `missing` lines a plain `status` prints.
const MISSING_LINES: usize = 20;
/// Every line of the output but the verdict is cut to this many characters.
pub(crate) const LINE_CHARS: usize = 200;
/// The names a verdict lists.
pub(crate) const VERDICT_NAMES: usize = 5;

pub(crate) fn side_word(side: Side) -> &'static str {
    match side {
        Side::Local => "local",
        Side::Protected => "protected",
    }
}

/// `a, b, c, d, e, and 2 more`: at most [`VERDICT_NAMES`] names.
pub(crate) fn name_list(names: &[String]) -> String {
    let mut out: Vec<String> = names.iter().take(VERDICT_NAMES).cloned().collect();
    if names.len() > VERDICT_NAMES {
        out.push(format!("and {} more", names.len() - VERDICT_NAMES));
    }
    out.join(", ")
}

/// How many of `lines` fit in `room` bytes, each with its newline.
pub(crate) fn fit_lines(lines: &[String], room: usize) -> usize {
    let mut used = 0;
    for (i, l) in lines.iter().enumerate() {
        used += l.len() + 1;
        if used > room {
            return i;
        }
    }
    lines.len()
}

/// How many leading items fit in `room` bytes, `sizes` being the cost of each.
pub(crate) fn keep_within(sizes: &[usize], room: usize) -> usize {
    let mut used = 0;
    for (i, s) in sizes.iter().enumerate() {
        used += *s;
        if used > room {
            return i;
        }
    }
    sizes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Entry;

    fn g(dir: &Path, args: &[&str]) {
        let s = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(s.success(), "git {args:?}");
    }

    #[test]
    fn the_record_passed_in_decides_not_the_one_of_the_cwd() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        g(d, &["init", "-q", "--initial-branch=main"]);
        g(d, &["config", "user.name", "T"]);
        g(d, &["config", "user.email", "t@example.com"]);
        g(d, &["config", "commit.gpgsign", "false"]);
        std::fs::write(
            d.join("vouch.toml"),
            "[check.t]\nrun = \"true\"\ninputs = [\"a.txt\"]\n",
        )
        .unwrap();
        std::fs::write(d.join("a.txt"), "one").unwrap();
        g(d, &["add", "."]);
        g(d, &["commit", "-q", "-m", "init"]);
        let repo = Repo {
            root: d.canonicalize().unwrap(),
            config: None,
        };
        let commit = resolve_commit(&repo.root, "HEAD").unwrap();
        let none = Loaded::default();
        let first = judge_with(&repo.root, &commit, "main", None, &none).unwrap();
        let fp = first.missing[0].fp.clone().unwrap();

        // The record of the working directory has the pass.
        Record::open(&repo.root)
            .unwrap()
            .append(&Entry::new("t", &fp, "pass"))
            .unwrap();
        assert!(judge(&repo, "HEAD", None).unwrap().passed());
        // The gate passes a record of its own: it lacks the pass.
        let j = judge_with(&repo.root, &commit, "main", None, &none).unwrap();
        assert_eq!(j.missing.len(), 1);
        let with = Loaded {
            entries: vec![Entry::new("t", &fp, "pass")],
            ..Loaded::default()
        };
        assert!(judge_with(&repo.root, &commit, "main", None, &with)
            .unwrap()
            .passed());
    }
}
