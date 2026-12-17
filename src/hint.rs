//! The hint of a check: the components of the fingerprint of its last run.
//! `plan` compares the current components with it to say why a check runs.
//! The hint is untrusted and only ever shapes reason text; a pass is decided
//! by the record alone.

use crate::fingerprint::Parts;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The hint files are small; anything larger is not read.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Hint {
    v: u64,
    fp: String,
    #[serde(flatten)]
    parts: Parts,
}

fn path(dir: &Path, key: &str) -> PathBuf {
    dir.join("hints")
        .join(format!("{}.json", key.replace('/', "_")))
}

/// Write the hint of `key` through a temp file and a rename. Best effort: a
/// hint that cannot be written only costs a less precise reason.
pub fn write(dir: &Path, key: &str, fp: &str, parts: &Parts) {
    let target = path(dir, key);
    let Some(parent) = target.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let hint = Hint {
        v: 1,
        fp: fp.to_string(),
        parts: parts.clone(),
    };
    let Ok(bytes) = serde_json::to_vec(&hint) else {
        return;
    };
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hint"),
        std::process::id()
    ));
    let written = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&bytes));
    if written.is_err() || std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The components of the last run of `key`, when the file reads.
pub fn read(dir: &Path, key: &str) -> Option<Parts> {
    let p = path(dir, key);
    let md = std::fs::metadata(&p).ok()?;
    if !md.is_file() || md.len() > MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(&p).ok()?;
    let hint: Hint = serde_json::from_slice(&bytes).ok()?;
    (hint.v == 1).then_some(hint.parts)
}

/// How a path differs from the hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Changed,
    Added,
    Removed,
}

impl Change {
    fn word(&self) -> &'static str {
        match self {
            Change::Changed => "changed",
            Change::Added => "added",
            Change::Removed => "removed",
        }
    }
}

/// The words of the reason `failed`, in `plan` and in `status`.
pub const FAILED_TEXT: &str = "failed after its last pass";

/// Why a check has no pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Changed(Vec<(String, Change)>),
    Definition,
    Global(String),
    Env(String),
    Version(String),
    /// The current fingerprint had a pass and its last effective line is
    /// `fail` or `timeout`.
    Failed,
    None,
}

fn differences(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<(String, Change)> {
    // Names come from an untrusted hint: one line, at most 200 characters.
    let name = |p: &String| crate::excerpt::one_line(p, 200);
    let mut out = Vec::new();
    for (p, v) in new {
        match old.get(p) {
            None => out.push((name(p), Change::Added)),
            Some(o) if o != v => out.push((name(p), Change::Changed)),
            Some(_) => {}
        }
    }
    for p in old.keys() {
        if !new.contains_key(p) {
            out.push((name(p), Change::Removed));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Compare the components of the last run with the current ones.
pub fn reason(old: Option<&Parts>, new: &Parts) -> Reason {
    let Some(old) = old else {
        return Reason::None;
    };
    let files = differences(&old.files, &new.files);
    if !files.is_empty() {
        return Reason::Changed(files);
    }
    if old.def != new.def {
        return Reason::Definition;
    }
    if let Some((p, _)) = differences(&old.global, &new.global).into_iter().next() {
        return Reason::Global(p);
    }
    if let Some((n, _)) = differences(&old.env, &new.env).into_iter().next() {
        return Reason::Env(n);
    }
    if let Some((n, _)) = differences(&old.versions, &new.versions).into_iter().next() {
        return Reason::Version(n);
    }
    Reason::None
}

impl Reason {
    pub fn kind(&self) -> &'static str {
        match self {
            Reason::Changed(_) => "changed",
            Reason::Definition => "definition",
            Reason::Global(_) => "global",
            Reason::Env(_) => "env",
            Reason::Version(_) => "version",
            Reason::Failed => "failed",
            Reason::None => "none",
        }
    }

    pub fn text(&self) -> String {
        match self {
            Reason::Changed(list) => {
                let mut s: Vec<String> = list
                    .iter()
                    .take(3)
                    .map(|(p, c)| format!("{p} {}", c.word()))
                    .collect();
                if list.len() > 3 {
                    let last = s.pop().unwrap_or_default();
                    s.push(format!("{last} and {} more", list.len() - 3));
                }
                s.join(", ")
            }
            Reason::Definition => "definition changed".to_string(),
            Reason::Global(p) => format!("global input {p} changed"),
            Reason::Env(n) => format!("env {n} changed"),
            Reason::Version(n) => format!("version {n} changed"),
            Reason::Failed => FAILED_TEXT.to_string(),
            Reason::None => "no pass recorded".to_string(),
        }
    }

    pub fn json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Reason::Changed(list) => json!({
                "kind": "changed",
                "paths": list.iter().take(20).map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            }),
            Reason::Global(p) => json!({"kind": "global", "paths": [p]}),
            Reason::Env(n) => json!({"kind": "env", "name": n}),
            Reason::Version(n) => json!({"kind": "version", "name": n}),
            other => json!({"kind": other.kind()}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_three_paths_are_counted() {
        let list = (0..5).map(|i| (format!("f{i}"), Change::Changed)).collect();
        assert_eq!(
            Reason::Changed(list).text(),
            "f0 changed, f1 changed, f2 changed and 2 more"
        );
    }
}
