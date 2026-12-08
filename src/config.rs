//! `vouch.toml`: parsing, defaults and validation.

use crate::repo::{git, Repo};
use globset::{Glob, GlobMatcher};
use indexmap::IndexMap;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn default_fail_patterns() -> Vec<String> {
    ["--- FAIL", "^FAIL", "panic:", "✘", "×", "(?i)\\berror\\b"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn default_warn_patterns() -> Vec<String> {
    vec!["(?i)\\bwarning\\b".to_string()]
}

/// `[run] jobs`: an integer or the string `"auto"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Jobs {
    Count(u64),
    Name(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RunSection {
    pub jobs: Jobs,
    pub fail_fast: bool,
    pub keep_runs: u64,
    pub keep_days: u64,
    pub fail_patterns: Vec<String>,
    pub warn_patterns: Vec<String>,
}

impl Default for RunSection {
    fn default() -> Self {
        RunSection {
            jobs: Jobs::Name("auto".to_string()),
            fail_fast: false,
            keep_runs: 10,
            keep_days: 90,
            fail_patterns: default_fail_patterns(),
            warn_patterns: default_warn_patterns(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GlobalSection {
    pub inputs: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GateSection {
    pub branch: String,
    pub direct_paths: Vec<String>,
}

impl Default for GateSection {
    fn default() -> Self {
        GateSection {
            branch: "main".to_string(),
            direct_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Check {
    pub run: Option<String>,
    pub inputs: Vec<String>,
    pub on_file: Option<String>,
    pub manual: bool,
    pub covers: Vec<String>,
    pub findings_exit: Option<i64>,
    pub require: Option<String>,
    pub timeout: String,
    pub retries: u32,
    pub after: Vec<String>,
    pub not_with: Vec<String>,
    pub exclusive: bool,
    pub weight: u32,
    pub computed: Option<String>,
    /// `timeout` parsed; set by validation.
    #[serde(skip)]
    pub timeout_dur: Duration,
    /// The check's name; set by validation.
    #[serde(skip)]
    pub name: String,
}

impl Default for Check {
    fn default() -> Self {
        Check {
            run: None,
            inputs: Vec::new(),
            on_file: None,
            manual: false,
            covers: Vec::new(),
            findings_exit: None,
            require: None,
            timeout: "30m".to_string(),
            retries: 0,
            after: Vec::new(),
            not_with: Vec::new(),
            exclusive: false,
            weight: 1,
            computed: None,
            timeout_dur: Duration::from_secs(30 * 60),
            name: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub run: RunSection,
    pub global: GlobalSection,
    /// Environment variable names that are inputs (`NAME = true`).
    pub env: IndexMap<String, bool>,
    pub versions: BTreeMap<String, String>,
    pub gate: GateSection,
    /// Checks in declaration order.
    pub check: IndexMap<String, Check>,
}

impl Config {
    /// Parse and validate the text of a `vouch.toml`.
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| {
            let line = e
                .span()
                .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
            let msg = e.message().trim().replace('\n', " ");
            match line {
                Some(l) => format!("{msg} (line {l})"),
                None => msg,
            }
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read and validate a config file.
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Config::parse(&text)
    }

    pub fn checks(&self) -> impl Iterator<Item = &Check> {
        self.check.values()
    }

    fn validate(&mut self) -> Result<(), String> {
        match &self.run.jobs {
            Jobs::Count(0) => return Err("[run] jobs must be at least 1".to_string()),
            Jobs::Name(n) if n != "auto" => {
                return Err(format!(
                    "[run] jobs: expected an integer or \"auto\", got \"{n}\""
                ))
            }
            _ => {}
        }
        if self.run.keep_runs < 1 {
            return Err("[run] keep_runs must be at least 1".to_string());
        }
        if self.run.keep_days < 1 {
            return Err("[run] keep_days must be at least 1".to_string());
        }
        for (key, list) in [
            ("fail_patterns", &self.run.fail_patterns),
            ("warn_patterns", &self.run.warn_patterns),
        ] {
            for p in list {
                regex::Regex::new(p)
                    .map_err(|e| format!("[run] {key}: invalid regex {p:?}: {}", first_line(&e)))?;
            }
        }
        for g in &self.global.inputs {
            check_glob(g).map_err(|e| format!("[global] inputs: {e}"))?;
        }
        for g in &self.gate.direct_paths {
            check_glob(g).map_err(|e| format!("[gate] direct_paths: {e}"))?;
        }
        if self.gate.branch.is_empty() {
            return Err("[gate] branch must not be empty".to_string());
        }
        for (name, v) in &self.env {
            if !*v {
                return Err(format!("[env] {name}: the value must be true"));
            }
            if name.is_empty() || name.contains('=') {
                return Err(format!("[env] {name:?}: not a valid variable name"));
            }
        }
        for (name, cmd) in &self.versions {
            if cmd.trim().is_empty() {
                return Err(format!("[versions] {name}: the command is empty"));
            }
        }

        let names: Vec<String> = self.check.keys().cloned().collect();
        for (name, c) in self.check.iter_mut() {
            c.name = name.clone();
            validate_check(name, c, &names)?;
        }
        for (key, edges) in [
            ("after", edges_of(&self.check, |c| &c.after)),
            ("covers", edges_of(&self.check, |c| &c.covers)),
        ] {
            if let Some(cycle) = find_cycle(&names, &edges) {
                return Err(format!("{key} cycle: {}", cycle.join(" -> ")));
            }
        }
        Ok(())
    }

    /// Warnings for `inputs` globs that match no file among `files`
    /// (repo-relative paths with `/`).
    pub fn input_warnings(&self, files: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let mut scan = |who: String, globs: &[String]| {
            for g in globs {
                if g.starts_with('!') {
                    continue;
                }
                let Ok(m) = PathMatcher::new(std::slice::from_ref(g)) else {
                    continue;
                };
                if !files.iter().any(|f| m.is_match(f)) {
                    out.push(format!("vouch: warning: {who}: input {g} matches no file"));
                }
            }
        };
        scan("[global]".to_string(), &self.global.inputs);
        for c in self.checks() {
            scan(format!("check {}", c.name), &c.inputs);
        }
        out
    }
}

/// A glob must compile, and `**` must be a whole path segment.
fn check_glob(g: &str) -> Result<(), String> {
    let body = strip_bang(g);
    if body.split('/').any(|s| s.contains("**") && s != "**") {
        return Err(format!("invalid glob {g}: ** must be a whole path segment"));
    }
    Glob::new(body).map_err(|e| format!("invalid glob {g}: {e}"))?;
    Ok(())
}

fn first_line(e: &impl std::fmt::Display) -> String {
    e.to_string().lines().next().unwrap_or("").to_string()
}

fn strip_bang(g: &str) -> &str {
    g.strip_prefix('!').unwrap_or(g)
}

fn valid_name(n: &str) -> bool {
    let mut chars = n.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn validate_check(name: &str, c: &mut Check, names: &[String]) -> Result<(), String> {
    let err = |msg: String| Err(format!("check {name}: {msg}"));
    if !valid_name(name) {
        return err("the name must match [a-z0-9][a-z0-9_-]*".to_string());
    }
    if c.run.is_none() && c.on_file.is_none() {
        return err("`run` or `on_file` is required".to_string());
    }
    for (key, v) in [
        ("run", &c.run),
        ("on_file", &c.on_file),
        ("require", &c.require),
        ("computed", &c.computed),
    ] {
        if matches!(v, Some(s) if s.trim().is_empty()) {
            return err(format!("{key} is empty"));
        }
    }
    for g in &c.inputs {
        if let Err(e) = check_glob(g) {
            return err(e);
        }
    }
    if c.on_file.is_some() && c.inputs.iter().all(|g| g.starts_with('!')) {
        return err("`on_file` needs `inputs` to match files against".to_string());
    }
    c.timeout_dur = parse_duration(&c.timeout).ok_or_else(|| {
        format!(
            "check {name}: invalid timeout {:?} (use 30s, 10m or 1h)",
            c.timeout
        )
    })?;
    if c.weight < 1 {
        return err("weight must be at least 1".to_string());
    }
    if let Some(code) = c.findings_exit {
        if !(1..=255).contains(&code) {
            return err("findings_exit must be between 1 and 255".to_string());
        }
    }
    for (key, list) in [
        ("after", &c.after),
        ("not_with", &c.not_with),
        ("covers", &c.covers),
    ] {
        for n in list {
            if !names.contains(n) {
                return err(format!("{key}: unknown check {n:?}"));
            }
        }
    }
    if c.not_with.iter().any(|n| n == name) {
        return err("not_with names the check itself".to_string());
    }
    Ok(())
}

/// `30s`, `10m`, `1h`: a positive integer and one unit.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let unit = s.chars().last()?;
    let mult = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    };
    let digits = &s[..s.len() - 1];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    if n == 0 {
        return None;
    }
    Some(Duration::from_secs(n.checked_mul(mult)?))
}

fn edges_of<'a>(
    checks: &'a IndexMap<String, Check>,
    f: impl Fn(&'a Check) -> &'a Vec<String>,
) -> IndexMap<&'a str, &'a [String]> {
    checks
        .iter()
        .map(|(n, c)| (n.as_str(), f(c).as_slice()))
        .collect()
}

/// A cycle as a closed path (`a`, `b`, `a`), searched in declaration order.
fn find_cycle(names: &[String], edges: &IndexMap<&str, &[String]>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Open,
        Done,
    }
    fn visit<'a>(
        n: &'a str,
        edges: &IndexMap<&'a str, &'a [String]>,
        marks: &mut BTreeMap<&'a str, Mark>,
        path: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        match marks.get(n) {
            Some(Mark::Done) => return None,
            Some(Mark::Open) => {
                let start = path.iter().position(|p| *p == n).unwrap_or(0);
                let mut cycle: Vec<String> = path[start..].iter().map(|s| s.to_string()).collect();
                cycle.push(n.to_string());
                return Some(cycle);
            }
            None => {}
        }
        marks.insert(n, Mark::Open);
        path.push(n);
        for next in edges.get(n).copied().unwrap_or(&[]) {
            if let Some(c) = visit(next.as_str(), edges, marks, path) {
                return Some(c);
            }
        }
        path.pop();
        marks.insert(n, Mark::Done);
        None
    }
    let mut marks = BTreeMap::new();
    for n in names {
        if let Some(c) = visit(n, edges, &mut marks, &mut Vec::new()) {
            return Some(c);
        }
    }
    None
}

/// Ordered include/exclude globs: evaluated in order, the last match wins;
/// a leading `!` excludes. `*` does not cross `/`, `**` does.
#[derive(Debug, Clone)]
pub struct PathMatcher {
    rules: Vec<(bool, GlobMatcher)>,
    /// The glob of each rule without its `!`.
    globs: Vec<String>,
}

impl PathMatcher {
    pub fn new(patterns: &[String]) -> Result<PathMatcher, String> {
        let mut rules = Vec::new();
        let mut globs = Vec::new();
        for p in patterns {
            check_glob(p)?;
            let (exclude, g) = match p.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, p.as_str()),
            };
            let glob = globset::GlobBuilder::new(g)
                .literal_separator(true)
                .build()
                .map_err(|e| format!("invalid glob {p:?}: {e}"))?;
            rules.push((exclude, glob.compile_matcher()));
            globs.push(g.to_string());
        }
        Ok(PathMatcher { rules, globs })
    }

    /// The last positive glob that matches `path`, when the path is matched
    /// at all (a later exclude removes it).
    pub fn matching_glob(&self, path: &str) -> Option<&str> {
        let mut found = None;
        for (i, (exclude, m)) in self.rules.iter().enumerate() {
            if m.is_match(path) {
                found = if *exclude { None } else { Some(i) };
            }
        }
        found.map(|i| self.globs[i].as_str())
    }

    /// `path` is repo-relative with `/` separators.
    pub fn is_match(&self, path: &str) -> bool {
        let mut matched = false;
        for (exclude, m) in &self.rules {
            if m.is_match(path) {
                matched = !exclude;
            }
        }
        matched
    }
}

/// Files of the work tree that git knows: tracked plus untracked, not ignored.
pub fn list_files(root: &Path) -> Result<Vec<String>, String> {
    let out = git(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err("git ls-files failed".to_string());
    }
    paths_from_z(&out.stdout)
}

/// NUL-separated paths (git `-z`: never quoted); each must be valid UTF-8.
fn paths_from_z(bytes: &[u8]) -> Result<Vec<String>, String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| {
            String::from_utf8(s.to_vec())
                .map_err(|_| format!("path is not valid UTF-8: {}", String::from_utf8_lossy(s)))
        })
        .collect()
}

/// Load the config of `repo` (or fail with the message to print after `vouch: `).
pub fn load_for(repo: &Repo) -> Result<Config, String> {
    let path = repo
        .config
        .as_ref()
        .ok_or_else(|| "no config file".to_string())?;
    Config::load(path).map_err(|m| format!("vouch.toml: {m}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
[run]
jobs = "auto"
fail_fast = false

[global]
inputs = ["go.mod", "go.sum", "web/pnpm-lock.yaml", "rust-toolchain.toml"]

[env]
GOFLAGS = true

[versions]
go = "go version"
node = "node --version"

[gate]
branch = "main"
direct_paths = ["docs/**", "*.md"]

[check.fmt]
run = "test -z \"$(gofmt -l .)\""
inputs = ["**/*.go"]
on_file = "gofmt -l {file}"

[check.go-test]
run = "go test ./..."
inputs = ["**/*.go", "go.mod", "testdata/**", "!**/*_gen.go"]
timeout = "10m"
retries = 1
weight = 4
after = ["fmt"]

[check.arch]
run = "scripts/check-arch"
inputs = ["internal/**/*.go"]

[check.scripts-test]
run = "scripts/run-script-tests"
inputs = ["scripts/**"]
computed = "grep -lE 'scripts/' scripts/test-*"
not_with = ["go-test"]

[check.e2e]
run = "pnpm --dir web exec playwright test"
inputs = ["web/**", "!web/**/*.md"]
manual = true
exclusive = true
require = "test $(df -k . | awk 'NR==2{print $4}') -gt 2000000"
"#;

    fn err(text: &str) -> String {
        Config::parse(text).unwrap_err()
    }

    #[test]
    fn example_parses() {
        let c = Config::parse(EXAMPLE).unwrap();
        let names: Vec<&str> = c.checks().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["fmt", "go-test", "arch", "scripts-test", "e2e"]);
        let t = &c.check["go-test"];
        assert_eq!(t.timeout_dur, Duration::from_secs(600));
        assert_eq!(t.retries, 1);
        assert_eq!(t.weight, 4);
        assert_eq!(t.after, ["fmt"]);
        assert!(c.check["e2e"].manual && c.check["e2e"].exclusive);
        assert_eq!(c.gate.direct_paths, ["docs/**", "*.md"]);
        assert_eq!(c.versions["go"], "go version");
    }

    #[test]
    fn defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.run.jobs, Jobs::Name("auto".into()));
        assert!(!c.run.fail_fast);
        assert_eq!((c.run.keep_runs, c.run.keep_days), (10, 90));
        assert_eq!(c.run.fail_patterns.len(), 6);
        assert_eq!(c.run.warn_patterns.len(), 1);
        assert_eq!(c.gate.branch, "main");
        assert!(c.check.is_empty());
        let c = Config::parse("[check.a]\nrun = \"true\"\n").unwrap();
        let a = &c.check["a"];
        assert_eq!(a.timeout_dur, Duration::from_secs(1800));
        assert_eq!((a.retries, a.weight), (0, 1));
        assert!(!a.manual && !a.exclusive);
        assert!(a.findings_exit.is_none() && a.inputs.is_empty());
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(err("bogus = 1").contains("bogus"));
        assert!(err("[run]\nbogus = 1").contains("bogus"));
        assert!(err("[check.a]\nrun = \"x\"\nbogus = 1").contains("bogus"));
        assert!(err("[gate]\nbogus = 1").contains("bogus"));
    }

    #[test]
    fn wrong_types_are_errors() {
        assert!(err("[check.a]\nrun = 1").contains("line 2"));
        assert!(err("[run]\njobs = true").contains("line 2"));
    }

    #[test]
    fn jobs_and_keep() {
        assert!(err("[run]\njobs = 0").contains("jobs"));
        assert!(err("[run]\njobs = \"many\"").contains("jobs"));
        assert!(Config::parse("[run]\njobs = 3").is_ok());
        assert!(err("[run]\nkeep_runs = 0").contains("keep_runs"));
        assert!(err("[run]\nkeep_days = 0").contains("keep_days"));
        assert!(err("[run]\nkeep_runs = -1").contains("line 2"));
    }

    #[test]
    fn invalid_regex_and_glob() {
        assert!(err("[run]\nfail_patterns = [\"(\"]").contains("fail_patterns"));
        assert!(err("[global]\ninputs = [\"[\"]").contains("[global] inputs"));
        let e = err("[check.a]\nrun = \"x\"\ninputs = [\"a/[\"]");
        assert!(e.contains("check a") && e.contains("glob"), "{e}");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        for bad in ["", "10", "m", "0s", "1d", "-5s", "1.5h", "10 m"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
        let e = err("[check.a]\nrun = \"x\"\ntimeout = \"soon\"");
        assert!(e.contains("check a") && e.contains("timeout"), "{e}");
    }

    #[test]
    fn check_requires_run_or_on_file() {
        assert!(err("[check.a]\ninputs = [\"x\"]").contains("`run` or `on_file`"));
        assert!(Config::parse("[check.a]\non_file = \"f {file}\"\ninputs = [\"*.x\"]").is_ok());
        assert!(err("[check.a]\non_file = \"f {file}\"").contains("inputs"));
    }

    #[test]
    fn names_are_checked() {
        assert!(err("[check.Bad]\nrun = \"x\"").contains("name"));
        assert!(err("[check.\"-a\"]\nrun = \"x\"").contains("name"));
        assert!(Config::parse("[check.a_b-1]\nrun = \"x\"").is_ok());
    }

    #[test]
    fn duplicate_check_is_an_error() {
        assert!(Config::parse("[check.a]\nrun = \"x\"\n[check.a]\nrun = \"y\"").is_err());
    }

    #[test]
    fn unknown_references() {
        for key in ["after", "not_with", "covers"] {
            let e = err(&format!("[check.a]\nrun = \"x\"\n{key} = [\"nope\"]"));
            assert!(
                e.contains("check a") && e.contains(key) && e.contains("nope"),
                "{e}"
            );
        }
    }

    #[test]
    fn cycles() {
        let e = err("[check.a]\nrun=\"x\"\nafter=[\"b\"]\n[check.b]\nrun=\"x\"\nafter=[\"a\"]");
        assert!(e.contains("after cycle: a -> b -> a"), "{e}");
        let e = err("[check.a]\nrun=\"x\"\nafter=[\"a\"]");
        assert!(e.contains("a -> a"), "{e}");
        let e = err("[check.a]\nrun=\"x\"\ncovers=[\"b\"]\n[check.b]\nrun=\"x\"\ncovers=[\"c\"]\n[check.c]\nrun=\"x\"\ncovers=[\"b\"]");
        assert!(e.contains("covers cycle: b -> c -> b"), "{e}");
        // A diamond is not a cycle.
        let ok = "[check.a]\nrun=\"x\"\n[check.b]\nrun=\"x\"\nafter=[\"a\"]\n[check.c]\nrun=\"x\"\nafter=[\"a\"]\n[check.d]\nrun=\"x\"\nafter=[\"b\",\"c\"]";
        assert!(Config::parse(ok).is_ok());
        // not_with may be mutual.
        assert!(Config::parse(
            "[check.a]\nrun=\"x\"\nnot_with=[\"b\"]\n[check.b]\nrun=\"x\"\nnot_with=[\"a\"]"
        )
        .is_ok());
    }

    #[test]
    fn weight_retries_findings_exit() {
        assert!(err("[check.a]\nrun=\"x\"\nweight=0").contains("weight"));
        assert!(err("[check.a]\nrun=\"x\"\nretries=-1").contains("line 3"));
        assert!(err("[check.a]\nrun=\"x\"\nfindings_exit=0").contains("findings_exit"));
        let c = Config::parse("[check.a]\nrun=\"x\"\nfindings_exit=3").unwrap();
        assert_eq!(c.check["a"].findings_exit, Some(3));
    }

    #[test]
    fn env_must_be_true() {
        assert!(err("[env]\nA = false").contains("[env] A"));
        assert!(err("[env]\nA = \"x\"").contains("line 2"));
    }

    fn m(p: &[&str]) -> PathMatcher {
        PathMatcher::new(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn matcher_last_match_wins() {
        let x = m(&["**/*.go", "go.mod", "testdata/**", "!**/*_gen.go"]);
        assert!(x.is_match("a.go"));
        assert!(x.is_match("internal/x/y.go"));
        assert!(x.is_match("go.mod"));
        assert!(x.is_match("testdata/a/b.txt"));
        assert!(!x.is_match("internal/x_gen.go"));
        assert!(!x.is_match("readme.md"));
        let y = m(&["web/**", "!web/**/*.md", "web/keep.md"]);
        assert!(y.is_match("web/a.ts"));
        assert!(!y.is_match("web/docs/a.md"));
        assert!(y.is_match("web/keep.md"));
        assert!(!m(&["!a"]).is_match("a"));
        assert!(!m(&[]).is_match("a"));
    }

    #[test]
    fn star_does_not_cross_directories() {
        let x = m(&["*.md"]);
        assert!(x.is_match("README.md"));
        assert!(!x.is_match("docs/a.md"));
    }

    #[test]
    fn warns_on_unmatched_input() {
        let c = Config::parse(
            "[global]\ninputs=[\"go.mod\"]\n[check.a]\nrun=\"x\"\ninputs=[\"src/**\", \"nothing/**\", \"!src/x\"]",
        )
        .unwrap();
        let w = c.input_warnings(&["src/a.rs".to_string()]);
        assert_eq!(
            w,
            [
                "vouch: warning: [global]: input go.mod matches no file",
                "vouch: warning: check a: input nothing/** matches no file"
            ]
        );
    }

    #[test]
    fn double_star_must_be_a_whole_segment() {
        for g in ["src/**.rs", "**.go", "!a/b**/c", "x/**y"] {
            let e = err(&format!("[check.a]\nrun=\"x\"\ninputs=[\"{g}\"]"));
            assert!(
                e.contains(&format!(
                    "check a: invalid glob {g}: ** must be a whole path segment"
                )),
                "{e}"
            );
            assert!(err(&format!("[global]\ninputs=[\"{g}\"]")).contains("whole path segment"));
            assert!(err(&format!("[gate]\ndirect_paths=[\"{g}\"]")).contains("whole path segment"));
            assert!(PathMatcher::new(&[g.to_string()]).is_err());
        }
        for g in ["**", "**/x", "x/**", "x/**/y", "!x/**"] {
            assert!(
                Config::parse(&format!("[check.a]\nrun=\"x\"\ninputs=[\"{g}\"]")).is_ok(),
                "{g}"
            );
        }
        assert!(m(&["src/**/*.rs"]).is_match("src/sub/b.rs"));
        assert!(m(&["src/**/*.rs"]).is_match("src/b.rs"));
    }

    #[test]
    fn non_utf8_paths_are_refused() {
        assert_eq!(
            paths_from_z(b"a b\0\"q\"\nx\0").unwrap(),
            ["a b", "\"q\"\nx"]
        );
        let e = paths_from_z(b"ok\0bad\xff\0").unwrap_err();
        assert!(e.starts_with("path is not valid UTF-8: bad"), "{e}");
    }
}
