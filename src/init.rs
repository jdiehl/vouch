//! `vouch init`: write a starter `vouch.toml` for the stack found at the top
//! of the repository.
//!
//! The starter inputs err broad: an input too many costs a rerun, an input
//! too few lets a stale pass through. Checks that compile or test read
//! everything but the build and dependency directories at the root (files
//! the repository ignores are not inputs anyway); formatters read their
//! sources and every manifest, lock and tool config at any depth.

use crate::repo::Repo;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const HEADER: &str = "# Starter vouch.toml. Edit it, then run `vouch config check`.\n\
# `inputs` decide when a check runs again; `on_file` is for `vouch file`.\n";

const RUST_FMT: &[&str] = &[
    "**/*.rs",
    "**/Cargo.toml",
    "**/Cargo.lock",
    "**/rust-toolchain",
    "**/rust-toolchain.toml",
    "**/rustfmt.toml",
    "**/.rustfmt.toml",
    "**/.cargo/config.toml",
    "**/.cargo/config",
    "!target/**",
];
const RUST_ALL: &[&str] = &["**", "!target/**"];

const GO_FMT: &[&str] = &[
    "**/*.go",
    "**/go.mod",
    "**/go.sum",
    "**/go.work",
    "**/go.work.sum",
];
const GO_ALL: &[&str] = &["**"];

const NODE_FMT: &[&str] = &[
    "**/*.{js,jsx,ts,tsx,mjs,cjs,mts,cts}",
    "**/package.json",
    "**/tsconfig*.json",
    "**/.eslintrc*",
    "**/eslint.config.*",
    "**/.prettierrc*",
    "**/prettier.config.*",
    "**/pnpm-lock.yaml",
    "**/package-lock.json",
    "**/yarn.lock",
    "**/bun.lockb",
    "**/bun.lock",
    "!**/node_modules/**",
];
const NODE_ALL: &[&str] = &["**", "!**/node_modules/**"];

fn arr(items: &[&str]) -> String {
    let quoted: Vec<String> = items.iter().map(|i| format!("\"{i}\"")).collect();
    format!("[{}]", quoted.join(", "))
}

/// What `rust-fmt` gets for `on_file`.
#[derive(Debug, PartialEq)]
enum RustFmt {
    /// `rustfmt --check {file}`: the crate has no edition, as for cargo.
    Plain,
    Edition(String),
    /// No `on_file`, for the reason given.
    Omit(&'static str),
}

fn rust_section(fmt: &RustFmt) -> String {
    let on_file = match fmt {
        RustFmt::Plain => "on_file = \"rustfmt --check {file}\"\n".to_string(),
        RustFmt::Edition(e) => format!("on_file = \"rustfmt --check --edition {e} {{file}}\"\n"),
        RustFmt::Omit(why) => format!("# on_file left out: {why}\n"),
    };
    format!(
        r#"
[check.rust-fmt]
run = "cargo fmt --all --check"
inputs = {fmt_inputs}
{on_file}
[check.rust-clippy]
run = "cargo clippy --all-targets -- -D warnings"
inputs = {all}
after = ["rust-fmt"]

[check.rust-test]
run = "cargo test"
inputs = {all}
after = ["rust-clippy"]
"#,
        fmt_inputs = arr(RUST_FMT),
        all = arr(RUST_ALL),
    )
}

fn go_section() -> String {
    // `gofmt -l` exits 0 when it lists files; a syntax error must fail too.
    format!(
        r#"
[check.go-fmt]
run = "out=$(gofmt -l .) && test -z \"$out\""
inputs = {fmt}
on_file = "out=$(gofmt -l {{file}}) && test -z \"$out\""

[check.go-vet]
run = "go vet ./..."
inputs = {all}
after = ["go-fmt"]

[check.go-test]
run = "go test ./..."
inputs = {all}
after = ["go-vet"]
"#,
        fmt = arr(GO_FMT),
        all = arr(GO_ALL),
    )
}

#[derive(Debug, PartialEq)]
struct Node {
    pm: &'static str,
    scripts: Vec<&'static str>,
}

const NODE_SCRIPTS: [(&str, &str); 3] = [
    ("lint", "js-lint"),
    ("typecheck", "js-typecheck"),
    ("test", "js-test"),
];

fn node_section(n: &Node) -> String {
    let mut s = String::new();
    if !n.scripts.is_empty() {
        s.push_str(
            "\n# Build output must be gitignored; tracked files under any folder are inputs.\n",
        );
    }
    let mut prev: Option<&str> = None;
    for (script, name) in NODE_SCRIPTS {
        if !n.scripts.contains(&script) {
            continue;
        }
        // Only the linter reads a narrow list; the type checker and the
        // tests read what the compiler and the test run can reach.
        let inputs = if script == "lint" {
            arr(NODE_FMT)
        } else {
            arr(NODE_ALL)
        };
        s.push_str(&format!(
            "\n[check.{name}]\nrun = \"{} run {script}\"\ninputs = {inputs}\n",
            n.pm
        ));
        if let Some(p) = prev {
            s.push_str(&format!("after = [\"{p}\"]\n"));
        }
        prev = Some(name);
    }
    s
}

fn detect_node(root: &Path) -> Option<Node> {
    let text = std::fs::read_to_string(root.join("package.json")).ok()?;
    let has = |f: &str| root.join(f).is_file();
    let pm = if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun"
    } else {
        "npm"
    };
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let scripts = NODE_SCRIPTS
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| json.get("scripts").and_then(|o| o.get(*s)).is_some())
        .collect();
    Some(Node { pm, scripts })
}

fn read_toml(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.parse().ok()
}

fn edition_text(v: &toml::Value) -> Option<String> {
    v.as_str()
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_string)
}

fn inherits(v: &toml::Value) -> bool {
    v.get("workspace").and_then(|w| w.as_bool()) == Some(true)
}

/// The edition a crate's manifest declares: its own, the workspace's when it
/// inherits, or 2015 (what cargo assumes) when it says nothing.
fn crate_edition(t: &toml::Table, workspace: Option<&str>) -> Option<String> {
    let pkg = t.get("package")?;
    match pkg.get("edition") {
        Some(e) if inherits(e) => workspace.map(str::to_string),
        Some(e) => edition_text(e),
        None => Some("2015".to_string()),
    }
}

/// Directories below `dir` (as `/`-separated paths relative to `root`) that
/// match a member pattern with wildcards.
fn walk_dirs(root: &Path, rel: &str, depth: usize, out: &mut Vec<String>) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            out.push(r.clone());
            walk_dirs(root, &r, depth - 1, out);
        }
    }
}

fn member_dirs(root: &Path, ws: &toml::Table) -> Vec<String> {
    let list = |key: &str| -> Vec<String> {
        ws.get(key)
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim_end_matches('/').trim_start_matches("./").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (members, excluded) = (list("members"), list("exclude"));
    let glob = |p: &str| {
        globset::GlobBuilder::new(p)
            .literal_separator(true)
            .build()
            .ok()
            .map(|g| g.compile_matcher())
    };
    let excl: Vec<_> = excluded.iter().filter_map(|p| glob(p)).collect();
    let mut all_dirs: Option<Vec<String>> = None;
    let mut found = Vec::new();
    for m in &members {
        if m.contains(['*', '?', '[', '{']) {
            let dirs = all_dirs.get_or_insert_with(|| {
                let mut v = Vec::new();
                walk_dirs(root, "", 6, &mut v);
                v
            });
            if let Some(g) = glob(m) {
                found.extend(dirs.iter().filter(|d| g.is_match(d.as_str())).cloned());
            }
        } else {
            found.push(m.clone());
        }
    }
    found.retain(|d| !excl.iter().any(|g| g.is_match(d.as_str())));
    found
}

/// What the starter does about the edition of `rustfmt`, from the manifests.
fn detect_rust_fmt(root: &Path) -> RustFmt {
    let Some(top) = read_toml(&root.join("Cargo.toml")) else {
        return RustFmt::Omit("Cargo.toml cannot be read");
    };
    let ws = top.get("workspace").and_then(|w| w.as_table());
    let ws_edition = ws
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("edition"))
        .and_then(edition_text);
    let mut editions: Vec<String> = Vec::new();
    if let Some(e) = crate_edition(&top, ws_edition.as_deref()) {
        editions.push(e);
    }
    if let Some(ws) = ws {
        for dir in member_dirs(root, ws) {
            if let Some(t) = read_toml(&root.join(&dir).join("Cargo.toml")) {
                if let Some(e) = crate_edition(&t, ws_edition.as_deref()) {
                    editions.push(e);
                }
            }
        }
        if editions.is_empty() {
            // A virtual workspace whose members could not be read.
            return match ws_edition {
                Some(e) => RustFmt::Edition(e),
                None => RustFmt::Omit("no crate edition found"),
            };
        }
    }
    editions.sort();
    editions.dedup();
    match editions.as_slice() {
        [] => RustFmt::Plain,
        [e] if e == "2015" && ws.is_none() => RustFmt::Plain,
        [e] => RustFmt::Edition(e.clone()),
        _ => RustFmt::Omit("crates use different editions"),
    }
}

/// The starter file text and the names of the stacks it covers.
fn starter(root: &Path) -> (String, Vec<&'static str>) {
    let mut text = HEADER.to_string();
    let mut stacks = Vec::new();
    if root.join("Cargo.toml").is_file() {
        text.push_str(&rust_section(&detect_rust_fmt(root)));
        stacks.push("Cargo");
    }
    if root.join("go.mod").is_file() {
        text.push_str(&go_section());
        stacks.push("Go");
    }
    if let Some(n) = detect_node(root) {
        let sec = node_section(&n);
        if !sec.is_empty() {
            text.push_str(&sec);
            stacks.push(n.pm);
        }
    }
    if stacks.is_empty() {
        text.push_str(
            "\n# No Cargo, Go or npm/pnpm project found. A check looks like this:\n\
             # [check.test]\n# run = \"make test\"\n# inputs = [\"src/**\"]\n",
        );
    }
    (text, stacks)
}

pub fn init(repo: &Repo, json: bool) -> Result<ExitCode, String> {
    let path = repo.root.join("vouch.toml");
    let (text, stacks) = starter(&repo.root);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} already exists; not overwritten", path.display())
            } else {
                format!("cannot write {}: {e}", path.display())
            }
        })?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let found = if stacks.is_empty() {
        "no stack detected".to_string()
    } else {
        format!("detected {}", stacks.join(", "))
    };
    let message = format!("wrote {} ({found})", path.display());
    if json {
        println!(
            "{}",
            serde_json::json!({"version": 1, "command": "init", "ok": true, "message": message})
        );
    } else {
        println!("vouch: {message}");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, PathMatcher};

    fn node(pm: &'static str) -> String {
        node_section(&Node {
            pm,
            scripts: vec!["lint", "typecheck", "test"],
        })
    }

    fn inputs_match(cfg: &Config, check: &str, path: &str) -> bool {
        PathMatcher::new(&cfg.check[check].inputs)
            .unwrap()
            .is_match(path)
    }

    fn all_stacks(pm: &'static str) -> Config {
        Config::parse(&format!(
            "{HEADER}{}{}{}",
            rust_section(&RustFmt::Plain),
            go_section(),
            node(pm)
        ))
        .unwrap()
    }

    #[test]
    fn every_starter_parses() {
        for f in [
            RustFmt::Plain,
            RustFmt::Edition("2021".into()),
            RustFmt::Omit("crates use different editions"),
        ] {
            Config::parse(&rust_section(&f)).unwrap();
        }
        for pm in ["npm", "pnpm", "yarn", "bun"] {
            Config::parse(&node(pm)).unwrap();
        }
        Config::parse(&go_section()).unwrap();
        Config::parse(&starter(Path::new("/nonexistent")).0).unwrap();
    }

    #[test]
    fn inputs_cover_nested_manifests_and_data() {
        let cfg = all_stacks("pnpm");
        for p in [
            "crates/a/Cargo.toml",
            "Cargo.lock",
            "crates/a/tests/data.json",
            "rust-toolchain.toml",
            "src/target/mod.rs",
            "crates/a/target/x.rs",
        ] {
            assert!(inputs_match(&cfg, "rust-test", p), "{p}");
            assert!(inputs_match(&cfg, "rust-clippy", p), "{p}");
        }
        assert!(!inputs_match(&cfg, "rust-test", "target/debug/x"));
        assert!(!inputs_match(&cfg, "rust-clippy", "target/debug/x"));
        for p in [
            "crates/a/Cargo.toml",
            "Cargo.toml",
            "a/b/c.rs",
            "rustfmt.toml",
            "crates/a/.cargo/config.toml",
            "src/target/mod.rs",
        ] {
            assert!(inputs_match(&cfg, "rust-fmt", p), "{p}");
        }
        for p in [
            "internal/x/testdata/golden.json",
            "go.mod",
            "svc/go.sum",
            "x/y.go",
        ] {
            assert!(inputs_match(&cfg, "go-test", p), "{p}");
            assert!(inputs_match(&cfg, "go-vet", p), "{p}");
        }
        for p in ["go.mod", "svc/go.mod", "svc/go.sum", "a/b.go", "go.work"] {
            assert!(inputs_match(&cfg, "go-fmt", p), "{p}");
        }
        for p in [
            "pnpm-lock.yaml",
            "package-lock.json",
            "yarn.lock",
            "bun.lockb",
            "bun.lock",
            "web/src/a.ts",
            "web/fixtures/a.json",
            "package.json",
            "src/build/x.ts",
            "packages/x/src/dist/y.ts",
            "tsconfig.json",
            "build/webpack.config.js",
            "dist/a.js",
        ] {
            assert!(inputs_match(&cfg, "js-test", p), "{p}");
            assert!(inputs_match(&cfg, "js-typecheck", p), "{p}");
        }
        for p in ["web/node_modules/x/y.js", "node_modules/a"] {
            assert!(!inputs_match(&cfg, "js-test", p), "{p}");
            assert!(!inputs_match(&cfg, "js-typecheck", p), "{p}");
        }
        for p in [
            "pnpm-lock.yaml",
            "web/yarn.lock",
            "bun.lock",
            "package-lock.json",
            "web/package.json",
            "web/tsconfig.base.json",
            "a/b.mjs",
            ".eslintrc.json",
            "eslint.config.js",
            ".prettierrc",
            "src/build/x.ts",
            "packages/x/src/dist/y.ts",
        ] {
            assert!(inputs_match(&cfg, "js-lint", p), "{p}");
        }
        assert!(!inputs_match(&cfg, "js-lint", "node_modules/a/b.js"));
    }

    #[test]
    fn node_picks_the_package_manager_from_the_lockfile() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
        assert_eq!(detect_node(t.path()).unwrap().pm, "npm");
        for (lock, pm) in [
            ("yarn.lock", "yarn"),
            ("bun.lockb", "bun"),
            ("pnpm-lock.yaml", "pnpm"),
        ] {
            let t = tempfile::tempdir().unwrap();
            std::fs::write(t.path().join("package.json"), r#"{"scripts":{"test":"x"}}"#).unwrap();
            std::fs::write(t.path().join(lock), "").unwrap();
            let n = detect_node(t.path()).unwrap();
            assert_eq!(n.pm, pm);
            assert!(node_section(&n).contains(&format!("run = \"{pm} run test\"")));
        }
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn edition_comes_from_the_manifests() {
        let one = |s: &str| {
            let t = tempfile::tempdir().unwrap();
            write(t.path(), "Cargo.toml", s);
            detect_rust_fmt(t.path())
        };
        assert_eq!(one("[package]\nname = \"x\"\n"), RustFmt::Plain);
        assert_eq!(
            one("[package]\nname = \"x\"\nedition = \"2018\"\n"),
            RustFmt::Edition("2018".into())
        );
        assert_eq!(
            one("[package]\nedition = \"2021; rm -rf\"\n"),
            RustFmt::Plain
        );
        assert_eq!(
            one("[package]\nname=\"x\"\nedition.workspace = true\n[workspace.package]\nedition = \"2024\"\n"),
            RustFmt::Edition("2024".into())
        );
        let text = rust_section(&RustFmt::Plain);
        assert!(!text.contains("--edition"));
        assert!(rust_section(&RustFmt::Edition("2018".into())).contains("--edition 2018 {file}"));
    }

    #[test]
    fn virtual_workspace_reads_the_members() {
        let t = tempfile::tempdir().unwrap();
        write(
            t.path(),
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\", \"tools/x\"]\nexclude = [\"crates/old\"]\n",
        );
        write(
            t.path(),
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\nedition = \"2021\"\n",
        );
        write(
            t.path(),
            "crates/old/Cargo.toml",
            "[package]\nname = \"old\"\nedition = \"2015\"\n",
        );
        write(
            t.path(),
            "tools/x/Cargo.toml",
            "[package]\nname = \"x\"\nedition = \"2021\"\n",
        );
        let f = detect_rust_fmt(t.path());
        assert_eq!(f, RustFmt::Edition("2021".into()));
        assert!(rust_section(&f).contains("--edition 2021 {file}"));

        write(
            t.path(),
            "tools/x/Cargo.toml",
            "[package]\nname = \"x\"\nedition = \"2018\"\n",
        );
        let f = detect_rust_fmt(t.path());
        assert_eq!(f, RustFmt::Omit("crates use different editions"));
        let text = rust_section(&f);
        assert!(text.contains("# on_file left out: crates use different editions"));
        let cfg = Config::parse(&text).unwrap();
        assert!(cfg.check["rust-fmt"].on_file.is_none());
    }

    #[test]
    fn virtual_workspace_without_members_omits_on_file() {
        let t = tempfile::tempdir().unwrap();
        write(t.path(), "Cargo.toml", "[workspace]\nmembers = []\n");
        assert_eq!(
            detect_rust_fmt(t.path()),
            RustFmt::Omit("no crate edition found")
        );
    }
}
