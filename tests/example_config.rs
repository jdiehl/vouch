//! The checks of the example project (`fixtures/example/vouch.toml`): the file
//! loads, the path table maps paths to the same checks as the bash runner did,
//! and the computed inputs of the script tests follow the scripts they name.

use serde_json::Value;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/example/vouch.toml");

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn vouch(dir: &Path, args: &[&str]) -> Output {
    Command::new(assert_cmd::cargo::cargo_bin("vouch"))
        .args(args)
        .arg("--dir")
        .arg(dir)
        .output()
        .unwrap()
}

fn write(dir: &Path, rel: &str, text: &str, executable: bool) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
    if executable {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

const SNAPSHOT: &str = include_str!("../fixtures/example/paths.tsv");
/// What each script test of the example names (see gen.py).
const NAMES: &str = include_str!("../fixtures/example/names.tsv");

/// The checks of the fixture, in its order.
fn fixture_checks() -> Vec<(String, toml::Table)> {
    let text = std::fs::read_to_string(FIXTURE).unwrap();
    let t: toml::Table = text.parse().unwrap();
    t["check"]
        .as_table()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_table().unwrap().clone()))
        .collect()
}

/// Whether a check reads the paths of the class "anything else" (`**`); the
/// script tests that do not carry the marker line of the example.
fn reads_wide(check: &toml::Table) -> bool {
    check["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i.as_str() == Some("**"))
}

/// A script or hook as the `computed` grep of a script test finds it.
fn is_script_path(p: &str) -> bool {
    let Some(rest) = p
        .strip_prefix("scripts/")
        .or_else(|| p.strip_prefix(".githooks/"))
    else {
        return false;
    };
    let (stem, ext) = match rest.split_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (rest, None),
    };
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    ok(stem) && ext.is_none_or(ok)
}

/// A small tree with the fixture as its `vouch.toml`: a script for each script
/// test of the fixture (with the marker line unless the test reads `**`), whose
/// body is `body(name)`, and a generic file for each of `files`.
fn tree(body: &dyn Fn(&str) -> String, files: &[String]) -> TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    git(d, &["init", "-q", "--initial-branch=main"]);
    git(d, &["config", "user.name", "Test"]);
    git(d, &["config", "user.email", "test@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    std::fs::copy(FIXTURE, d.join("vouch.toml")).unwrap();
    write(d, "go.mod", "module example\n", false);
    write(d, "internal/server/server.go", "package server\n", false);
    write(d, "web/src/ui/Page.tsx", "export {}\n", false);
    write(d, "docs/specs/a.md", "# a\n", false);
    write(d, "scripts/check-docs", "#!/bin/sh\nexit 0\n", true);
    write(d, "scripts/check-file", "#!/bin/sh\nexit 0\n", true);
    write(d, ".githooks/pre-commit", "#!/bin/sh\nexit 0\n", true);
    for f in files {
        write(d, f, "#!/bin/sh\nexit 0\n", true);
    }
    for (name, c) in fixture_checks() {
        if name.starts_with("test-") {
            let marker = if reads_wide(&c) {
                ""
            } else {
                "# path table: own paths only\n"
            };
            let text = format!("#!/bin/sh\n{marker}{}exit 0\n", body(&name));
            write(d, &format!("scripts/{name}"), &text, true);
        }
    }
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "init"]);
    t
}

fn mini_tree() -> TempDir {
    tree(
        &|name| {
            if name == "test-check-docs" {
                "# runs scripts/check-docs and .githooks/pre-commit\n".to_string()
            } else {
                String::new()
            }
        },
        &[],
    )
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "not json ({e}): {}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

type Which = (BTreeSet<String>, Option<String>);

/// The checks `vouch which` names for each path, and its global glob. Many
/// paths per call; `which` cuts a longer answer short (`omitted`), and then the
/// chunk is halved.
fn which_many(dir: &Path, paths: &[&str]) -> Vec<Which> {
    let mut out = Vec::new();
    for chunk in paths.chunks(8) {
        which_chunk(dir, chunk, &mut out);
    }
    out
}

fn which_chunk(dir: &Path, chunk: &[&str], out: &mut Vec<Which>) {
    let mut args = vec!["which", "--json"];
    args.extend(chunk);
    let o = vouch(dir, &args);
    assert_eq!(o.status.code(), Some(0));
    let v = json(&o);
    let entries = v["paths"].as_array().unwrap();
    if v.get("omitted").is_some() || entries.len() != chunk.len() {
        assert!(chunk.len() > 1, "{v}");
        let (a, b) = chunk.split_at(chunk.len() / 2);
        which_chunk(dir, a, out);
        which_chunk(dir, b, out);
        return;
    }
    for (e, p) in entries.iter().zip(chunk) {
        assert_eq!(e["path"].as_str(), Some(*p));
        let checks = e["run"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["check"].as_str().unwrap().to_string())
            .collect();
        out.push((checks, e["global"].as_str().map(str::to_string)));
    }
}

/// As `which_many` for the paths in one call, by path, without the guard of
/// the config (it reads every script test and has no counterpart in the bash
/// runner).
fn which_map(dir: &Path, paths: &[&str]) -> std::collections::HashMap<String, Which> {
    let got = which_many(dir, paths);
    paths
        .iter()
        .zip(got)
        .map(|(p, (mut checks, global))| {
            checks.remove("scripts-guard");
            (p.to_string(), (checks, global))
        })
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_fixture_loads() {
    let t = mini_tree();
    let o = vouch(t.path(), &["config", "check"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("config ok (41 checks)"), "{stdout}");
}

#[test]
fn paths_map_to_the_checks_of_the_bash_table() {
    let t = mini_tree();
    let d = t.path();
    let go = [
        "docs",
        "openapi",
        "go-lint",
        "migrations",
        "tidy",
        "arch",
        "go-test",
        "sized-tests",
        "client",
        "e2e",
    ];
    let web = [
        "docs",
        "arch",
        "client",
        "suppressions",
        "biome",
        "tsc",
        "vitest",
        "knip",
        "e2e",
    ];

    let w = which_map(
        d,
        &[
            "internal/server/server.go",
            "web/src/ui/Page.tsx",
            "api/openapi.json",
            "internal/store/migrations/20261203120000_x.sql",
            "README.md",
            "docs/specs/a.md",
            "go.mod",
            "web/package.json",
            "scripts/check-docs",
            "scripts/check-suppressions",
            "scripts/test-check-docs",
            "scripts/check",
            "scripts/_env.sh",
        ],
    );
    let which = |_: &Path, p: &str| w[p].clone();

    // A Go source runs the Go steps (arch through go-test), no web step.
    let (c, g) = which(d, "internal/server/server.go");
    assert!(g.is_none());
    let want: BTreeSet<_> = go.iter().map(|s| s.to_string()).collect();
    assert_eq!(c.intersection(&want).count(), want.len(), "{c:?}");
    assert!(!c.contains("tsc") && !c.contains("biome") && !c.contains("test-gate"));

    // A web source runs the web steps and no Go step (e2e-extended reads what
    // e2e reads but is manual).
    let (c, _) = which(d, "web/src/ui/Page.tsx");
    let mut want: BTreeSet<String> = web.iter().map(|s| s.to_string()).collect();
    want.insert("e2e-extended".to_string());
    assert_eq!(c, want);

    // The OpenAPI document is read by both sides.
    let (c, _) = which(d, "api/openapi.json");
    assert!(c.contains("go-test") && c.contains("tsc") && c.contains("openapi"));

    // A migration: Go steps only.
    let (c, _) = which(d, "internal/store/migrations/20261203120000_x.sql");
    assert!(c.contains("migrations") && c.contains("go-test") && !c.contains("tsc"));

    // Documents, at the top or under docs/: docs and arch.
    for p in ["README.md", "docs/specs/a.md"] {
        let (c, _) = which(d, p);
        assert_eq!(c, set(&["docs", "arch"]), "{p}");
    }

    // A top-level config is a wide path: every step, the own-path tests apart.
    let (c, _) = which(d, "go.mod");
    for s in ["docs", "go-test", "tsc", "e2e", "test-gate", "test-hooks"] {
        assert!(c.contains(s), "go.mod must run {s}: {c:?}");
    }
    assert!(!c.contains("test-bench") && !c.contains("test-release"));

    // So is a file in a folder no class names.
    let (c, _) = which(d, "web/package.json");
    assert!(c.contains("tsc") && c.contains("go-test"));

    // A script runs docs, arch and its own test; its program step.
    let (c, _) = which(d, "scripts/check-docs");
    assert_eq!(c, set(&["docs", "arch", "test-check-docs"]));
    let (c, _) = which(d, "scripts/check-suppressions");
    assert!(c.contains("suppressions") && c.contains("docs") && !c.contains("go-test"));

    // A test script runs itself and the gate test.
    let (c, _) = which(d, "scripts/test-check-docs");
    assert_eq!(c, set(&["docs", "arch", "test-check-docs", "test-gate"]));

    // The runner and its environment touch every check through [global].
    let (_, g) = which(d, "scripts/check");
    assert_eq!(g.as_deref(), Some("scripts/check"));
    let (_, g) = which(d, "scripts/_env.sh");
    assert_eq!(g.as_deref(), Some("scripts/_env.sh"));

    // Browser tests for the look: manual, covering e2e; arch is covered by go-test.
    let o = vouch(d, &["plan", "--json"]);
    let v = json(&o);
    let action = |name: &str| -> String {
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == name)
            .unwrap_or_else(|| panic!("no {name}"))["action"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(action("e2e-extended"), "manual");
    assert_eq!(action("arch"), "covered");
    assert_eq!(action("go-test"), "run");
}

#[test]
fn a_script_test_follows_the_scripts_it_names() {
    let t = mini_tree();
    let d = t.path();
    let o = vouch(d, &["run", "--only", "test-check-docs"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    let action = |d: &Path| -> String {
        let v = json(&vouch(d, &["plan", "--json"]));
        v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "test-check-docs")
            .unwrap()["action"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(action(d), "cached");

    // A script the test does not name leaves it cached.
    write(
        d,
        "scripts/check-file",
        "#!/bin/sh\necho changed\nexit 0\n",
        true,
    );
    assert_eq!(action(d), "cached");

    // One it names (the grep of the test script) runs it again.
    write(
        d,
        ".githooks/pre-commit",
        "#!/bin/sh\necho changed\nexit 0\n",
        true,
    );
    assert_eq!(action(d), "run");
}

/// Every path of the snapshot (`fixtures/example/paths.tsv`, written by
/// `gen.py --snapshot` from the bash runner's `--steps-for`) maps to exactly
/// the checks the bash runner chose: the checks `vouch which` names, the
/// script tests whose `computed` command names the path, and every check for
/// a path of `[global]`.
#[test]
fn every_path_of_the_snapshot_runs_the_checks_of_the_bash_runner() {
    let rows: Vec<(&str, BTreeSet<String>)> = SNAPSHOT
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let (p, s) = l.split_once('\t').unwrap();
            (p, s.split(' ').map(str::to_string).collect())
        })
        .collect();
    assert!(rows.len() > 150, "{} rows", rows.len());

    let checks = fixture_checks();
    // Each script test names exactly what the example's real one names, so the
    // fixed inputs have to choose every other script-path row's tests.
    let script_files: Vec<String> = rows
        .iter()
        .filter(|(p, _)| is_script_path(p))
        .map(|(p, _)| p.to_string())
        .collect();
    let names: Vec<(&str, Vec<&str>)> = NAMES
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let (t, ps) = l.split_once('\t').unwrap();
            (t, ps.split(' ').filter(|p| !p.is_empty()).collect())
        })
        .collect();
    let t = tree(
        &|name| {
            names
                .iter()
                .filter(|(t, _)| *t == name)
                .flat_map(|(_, ps)| ps.iter())
                .filter(|p| is_script_path(p))
                .map(|p| format!("# uses {p}\n"))
                .collect()
        },
        &script_files,
    );
    let d = t.path();

    // The computed command of each script test, run in the tree.
    let mut named: Vec<(String, BTreeSet<String>)> = Vec::new();
    for (name, c) in &checks {
        if let Some(cmd) = c.get("computed").and_then(|v| v.as_str()) {
            let o = Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .current_dir(d)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            let paths = String::from_utf8(o.stdout)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            named.push((name.clone(), paths));
        }
    }
    let every_check: BTreeSet<String> = checks
        .iter()
        .filter(|(n, c)| n != "scripts-guard" && c.get("manual").is_none())
        .map(|(n, _)| n.clone())
        .collect();

    let paths: Vec<&str> = rows.iter().map(|(p, _)| *p).collect();
    let got = which_many(d, &paths);
    let mut diffs = Vec::new();
    for ((p, want), (run, global)) in rows.iter().zip(got) {
        let mut have: BTreeSet<String> = if global.is_some() {
            every_check.clone()
        } else {
            run
        };
        for (test, paths) in &named {
            if paths.contains(*p) {
                have.insert(test.clone());
            }
        }
        have.remove("e2e-extended");
        have.remove("scripts-guard");
        if &have != want {
            diffs.push(format!(
                "{p}: only the snapshot {:?}, only vouch {:?}",
                want.difference(&have).collect::<Vec<_>>(),
                have.difference(want).collect::<Vec<_>>()
            ));
        }
    }
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}

/// A grep that finds no name is no error; one that cannot read the script is.
#[test]
fn the_computed_inputs_do_not_hide_a_failing_grep() {
    let t = mini_tree();
    let d = t.path();
    let computed = fixture_checks()
        .into_iter()
        .find(|(n, _)| n == "test-check-docs")
        .unwrap()
        .1["computed"]
        .as_str()
        .unwrap()
        .to_string();
    let run = |d: &Path| {
        Command::new("sh")
            .arg("-c")
            .arg(&computed)
            .current_dir(d)
            .output()
            .unwrap()
    };
    let o = run(d);
    assert!(o.status.success());
    let names: BTreeSet<String> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(names, set(&["scripts/check-docs", ".githooks/pre-commit"]));
    write(d, "scripts/test-check-docs", "#!/bin/sh\nexit 0\n", true);
    let o = run(d);
    assert!(o.status.success() && o.stdout.is_empty());
    std::fs::remove_file(d.join("scripts/test-check-docs")).unwrap();
    assert!(!run(d).status.success());
}

/// The guard's command, run directly (a `vouch run` is much slower).
fn guard(d: &Path) -> (Option<i32>, String) {
    let run = fixture_checks()
        .into_iter()
        .find(|(n, _)| n == "scripts-guard")
        .unwrap()
        .1["run"]
        .as_str()
        .unwrap()
        .to_string();
    let o = Command::new("sh")
        .arg("-c")
        .arg(run)
        .current_dir(d)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code(), text)
}

/// The guard as a check of `vouch run`.
fn guard_run(d: &Path) -> (Option<i32>, String) {
    let o = vouch(d, &["run", "--only", "scripts-guard"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code(), text)
}

#[test]
fn the_guard_fails_when_the_script_tests_and_the_config_part() {
    let t = mini_tree();
    let d = t.path();
    let (rc, text) = guard_run(d);
    assert_eq!(rc, Some(0), "{text}");
    assert_eq!(guard(d).0, Some(0));

    // A new script test no check names.
    write(d, "scripts/test-brand-new", "#!/bin/sh\nexit 0\n", true);
    let (rc, text) = guard_run(d);
    assert_eq!(rc, Some(1), "{text}");
    assert!(text.contains("has no [check.test-brand-new]"), "{text}");
    std::fs::remove_file(d.join("scripts/test-brand-new")).unwrap();
    assert_eq!(guard(d).0, Some(0));

    // One that is not executable (the bash runner fails it too).
    std::fs::set_permissions(
        d.join("scripts/test-check-docs"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let (rc, text) = guard(d);
    assert_eq!(rc, Some(1), "{text}");
    assert!(text.contains("is not executable"), "{text}");
    std::fs::set_permissions(
        d.join("scripts/test-check-docs"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(guard(d).0, Some(0));

    // A script test that lost, or gained, the marker line.
    let checks = fixture_checks();
    let wide = checks
        .iter()
        .find(|(n, c)| n.starts_with("test-") && reads_wide(c))
        .unwrap()
        .0
        .clone();
    let own = checks
        .iter()
        .find(|(n, c)| n.starts_with("test-") && !reads_wide(c))
        .unwrap()
        .0
        .clone();
    write(
        d,
        &format!("scripts/{wide}"),
        "#!/bin/sh\n# path table: own paths only\nexit 0\n",
        true,
    );
    let (rc, text) = guard(d);
    assert_eq!(rc, Some(1), "{text}");
    assert!(
        text.contains(&format!("scripts/{wide} reads own paths")),
        "{text}"
    );
    write(d, &format!("scripts/{wide}"), "#!/bin/sh\nexit 0\n", true);
    write(d, &format!("scripts/{own}"), "#!/bin/sh\nexit 0\n", true);
    let (rc, text) = guard(d);
    assert_eq!(rc, Some(1), "{text}");
    assert!(
        text.contains(&format!("scripts/{own} reads wide paths")),
        "{text}"
    );
    write(
        d,
        &format!("scripts/{own}"),
        "#!/bin/sh\n# path table: own paths only\nexit 0\n",
        true,
    );
    assert_eq!(guard(d).0, Some(0));

    // A check whose script is gone.
    std::fs::remove_file(d.join(format!("scripts/{own}"))).unwrap();
    let (rc, text) = guard(d);
    assert_eq!(rc, Some(1), "{text}");
    assert!(
        text.contains(&format!(
            "has [check.{own}] but scripts/{own} does not exist"
        )),
        "{text}"
    );
}
