//! Names of commits: one fixed order, collected by vouch itself.

use crate::repo::git;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Branch,
    Tag,
    Other,
}

fn run(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    git(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))
}

fn text(root: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let o = run(root, args)?;
    if !o.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&o.stdout).trim().to_string()))
}

/// The part before the first `~`, `^`, `@{` or `:`, and the rest.
fn split_name(rev: &str) -> (&str, &str) {
    let b = rev.as_bytes();
    for i in 0..b.len() {
        let cut = match b[i] {
            b'~' | b'^' | b':' => true,
            b'@' => b.get(i + 1) == Some(&b'{'),
            _ => false,
        };
        if cut {
            return rev.split_at(i);
        }
    }
    (rev, "")
}

fn ref_exists(root: &Path, full: &str) -> Result<bool, String> {
    Ok(run(root, &["show-ref", "--verify", "--quiet", full])?
        .status
        .success())
}

/// What `name` stands for: a full id, `HEAD`, a full ref name, or `name`
/// unchanged when nothing exists (git decides then).
fn resolve_name(root: &Path, name: &str) -> Result<String, String> {
    let hash_len = match text(root, &["rev-parse", "--show-object-format"])?.as_deref() {
        Some("sha256") => 64,
        _ => 40,
    };
    let is_hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    if name.len() == hash_len && is_hex(name) {
        return Ok(name.to_string());
    }
    let exact = if name == "@" { "HEAD" } else { name };
    if exact == "HEAD" || exact.starts_with("refs/") {
        return if ref_exists(root, exact)? {
            Ok(exact.to_string())
        } else {
            Err(format!("unknown ref: {name}"))
        };
    }

    let mut found: Vec<(Kind, String)> = Vec::new();
    let mut add = |kind: Kind, full: String| {
        if !found.iter().any(|(_, f)| *f == full) {
            found.push((kind, full));
        }
    };
    for (kind, full) in [
        (Kind::Branch, format!("refs/heads/{name}")),
        (Kind::Tag, format!("refs/tags/{name}")),
        (Kind::Other, format!("refs/remotes/{name}")),
        (Kind::Other, format!("refs/remotes/{name}/HEAD")),
        (Kind::Other, format!("refs/{name}")),
    ] {
        if ref_exists(root, &full)? {
            add(kind, full);
        }
    }
    // A file of the git directory such as ORIG_HEAD. With warnAmbiguousRefs on
    // (the default) git prints nothing when a branch or tag has the same name,
    // so the setting is turned off for this one call.
    if name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        && text(
            root,
            &[
                "-c",
                "core.warnAmbiguousRefs=false",
                "rev-parse",
                "--verify",
                "-q",
                "--symbolic-full-name",
                name,
            ],
        )?
        .as_deref()
            == Some(name)
    {
        add(Kind::Other, name.to_string());
    }
    // A commit with that abbreviated id.
    if (4..hash_len).contains(&name.len()) && is_hex(name) {
        let ids =
            text(root, &["rev-parse", &format!("--disambiguate={name}")])?.unwrap_or_default();
        for id in ids.lines() {
            if text(root, &["cat-file", "-t", id])?.as_deref() == Some("commit") {
                add(Kind::Other, id.to_string());
            }
        }
    }

    let only_tags_beside_branch = found.iter().any(|(k, _)| *k == Kind::Branch)
        && found
            .iter()
            .all(|(k, _)| matches!(k, Kind::Branch | Kind::Tag));
    if only_tags_beside_branch {
        let (_, full) = found.iter().find(|(k, _)| *k == Kind::Branch).unwrap();
        return Ok(full.clone());
    }
    match found.len() {
        0 => Ok(name.to_string()),
        1 => Ok(found.remove(0).1),
        _ => Err(format!("ambiguous ref {name}")),
    }
}

/// The full id of the commit `rev` names. A revision expression is resolved
/// by the order on the name before its first `~`, `^`, `@{` or `:`.
pub fn resolve_commit(root: &Path, rev: &str) -> Result<String, String> {
    if rev.starts_with('-') || rev.is_empty() {
        return Err(format!("invalid ref: {rev}"));
    }
    let (name, rest) = split_name(rev);
    let full = if name.is_empty() {
        String::new()
    } else {
        resolve_name(root, name)?
    };
    // `@{upstream}`, `@{u}` and `@{push}` take the short name of a branch.
    let lower = rest.to_ascii_lowercase();
    let tracking = ["@{u}", "@{upstream}", "@{push}"]
        .iter()
        .any(|t| lower.starts_with(t));
    let full = match full.strip_prefix("refs/heads/") {
        Some(short) if tracking => short.to_string(),
        _ => full,
    };
    let expr = format!("{full}{rest}");
    let id = match text(root, &["rev-parse", "--verify", "-q", &expr])? {
        Some(id) if !id.starts_with('^') => id,
        _ => return Err(format!("unknown ref: {rev}")),
    };
    match text(
        root,
        &["rev-parse", "--verify", "-q", &format!("{id}^{{commit}}")],
    )? {
        Some(id) => Ok(id),
        None => Err(format!("{rev} is not a commit")),
    }
}
