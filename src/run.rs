//! `vouch run`: selection, preconditions, execution and the text output.

use crate::cli::RunArgs;
use crate::config::{self, Check, Config};
use crate::events::{self, Event};
use crate::excerpt::Matchers;
use crate::export;
use crate::fingerprint::{definition, Fingerprinter, Parts, Shared, Source};
use crate::hint;
use crate::process::{self, Status};
use crate::record::{self, Entry as RecordEntry, Loaded, Record, Standing};
use crate::repo::{git, Repo};
use crate::scheduler::{self, Outcome, Resolved};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

mod output;
mod plan;
mod query;

pub use plan::plan;
pub use query::{explain, last, list, log, which};

/// Time a `require` command may take.
const REQUIRE_TIMEOUT: Duration = Duration::from_secs(300);

/// What the command line says besides the run arguments.
pub struct Options {
    pub jobs: Option<usize>,
    /// `Some` when `--fail-fast` or `--no-fail-fast` was given.
    pub fail_fast: Option<bool>,
    pub quiet: bool,
    pub json: bool,
}

/// Set by the signal handler (SIGINT, SIGTERM): the run is cancelled.
pub(crate) static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

/// Handle SIGINT and SIGTERM: the scheduler sees the flag and cancels; the
/// watcher signals the live groups at once and kills what is left after the
/// grace period.
pub(crate) fn install_signal_handlers() {
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    std::thread::spawn(|| {
        while !SIGNALLED.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        process::terminate_all();
        std::thread::sleep(process::KILL_GRACE);
        process::kill_all();
    });
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Side {
    Local,
    Protected,
}

impl Side {
    fn index(self) -> usize {
        match self {
            Side::Local => 0,
            Side::Protected => 1,
        }
    }
}

/// One check of one config (or of both, collapsed).
pub(crate) struct Item {
    /// Shown name: `<name>`, or `<name>@<branch>` for a protected entry.
    pub(crate) key: String,
    /// The name in the record.
    pub(crate) name: String,
    pub(crate) side: Side,
    pub(crate) check: Check,
    /// `require` commands, in the order they run.
    pub(crate) requires: Vec<String>,
    pub(crate) fp: Result<String, String>,
}

impl Item {
    pub(crate) fn has_command(&self) -> bool {
        self.check.run.is_some()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The first 12 hex characters of the SHA-256 of the top directory.
fn worktree_id(root: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    sha256_hex(root.as_os_str().as_bytes())[..12].to_string()
}

/// `r-<UTC yyyymmddThhmmssmmm>-<6 hex>`: ids sort by start time.
fn new_run_id(root: &Path) -> String {
    let ts = record::now_ts();
    let stamp: String = ts
        .chars()
        .take(23)
        .filter(|c| c.is_ascii_digit() || *c == 'T')
        .collect();
    let seed = format!(
        "{}:{}:{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        root.display()
    );
    format!("r-{stamp}-{}", &sha256_hex(seed.as_bytes())[..6])
}

/// The protected branch as a short name: one leading `refs/heads/` is
/// stripped and the result must be a valid branch name.
/// `setting` names where `raw` came from, for the error message.
pub(crate) fn normalize_branch(root: &Path, raw: &str, setting: &str) -> Result<String, String> {
    let name = raw.strip_prefix("refs/heads/").unwrap_or(raw);
    let bad = || format!("invalid {setting}: {raw}");
    if name.is_empty() || name.starts_with('-') {
        return Err(bad());
    }
    let o = git(root)
        .args(["check-ref-format", &format!("refs/heads/{name}")])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if o.status.success() {
        Ok(name.to_string())
    } else {
        Err(bad())
    }
}

/// The config of the protected tip; `None` when the branch or the file does
/// not exist.
pub(crate) fn load_protected(root: &Path, branch: &str) -> Result<Option<Config>, String> {
    let full = format!("refs/heads/{branch}");
    // Only an absent ref means no protected config; a ref that exists but is
    // broken is an error (load_config_at).
    let o = git(root)
        .args(["show-ref", "--verify", "-q", &full])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match o.status.code() {
        Some(0) => {}
        Some(1) => {
            if loose_ref_in_the_way(root, &full)
                .map_err(|_| format!("cannot read branch {branch}"))?
            {
                return Err(format!("{branch} does not resolve to a commit"));
            }
            return Ok(None);
        }
        _ => return Err(format!("cannot read branch {branch}")),
    }
    load_config_at(root, &full, branch)
}

/// The protected side of a command: its config and the name that follows
/// `@` in the shown names of its entries.
pub(crate) struct ProtectedSide {
    pub(crate) label: String,
    pub(crate) config: Option<Config>,
}

/// The protected side of `run`, `plan` and `status`: the config of the
/// protected branch's tip, or with `against` the config of the commit it names
/// (shown by its first 7 characters). A missing `vouch.toml` at either is
/// no protected config; a broken one is an error.
pub(crate) fn load_protected_side(
    root: &Path,
    against: Option<&str>,
) -> Result<ProtectedSide, String> {
    match against {
        Some(rev) => {
            let full = crate::refname::resolve_commit(root, rev)?;
            let short = full[..full.len().min(7)].to_string();
            let config = load_config_at(root, &full, &short)?;
            Ok(ProtectedSide {
                label: short,
                config,
            })
        }
        None => {
            let raw = record::protected_branch(root)?;
            let branch = normalize_branch(root, &raw, "vouch.branch")?;
            let config = load_protected(root, &branch)?;
            Ok(ProtectedSide {
                label: branch,
                config,
            })
        }
    }
}

/// `show-ref --verify` also exits 1 for a loose ref file with garbage, an
/// empty one, a dangling symref or the null id, and `for-each-ref` skips those
/// too. A file (not a directory) at the ref's place in the common git
/// directory means the ref exists and is broken.
pub(crate) fn loose_ref_in_the_way(root: &Path, full: &str) -> Result<bool, String> {
    // `refs/heads` is never a ref; the reftable format keeps a placeholder
    // file there.
    if full == "refs/heads" {
        return Ok(false);
    }
    let c = git(root)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !c.status.success() {
        return Err("cannot find the git directory".to_string());
    }
    let printed = String::from_utf8_lossy(&c.stdout).trim_end().to_string();
    let loose = root.join(printed).join(full);
    // A directory is a branch like `main/x`, not a broken `main`.
    Ok(std::fs::symlink_metadata(&loose).is_ok_and(|m| !m.is_dir()))
}

/// The `vouch.toml` of the commit `full` names (a full ref or a commit id);
/// `None` when the commit has no file; a name that is not a commit is an
/// error. `label` names it in errors.
pub(crate) fn load_config_at(
    root: &Path,
    full: &str,
    label: &str,
) -> Result<Option<Config>, String> {
    read_config_at(root, full).map_err(|e| e.text(label))
}

/// Why the config of a commit could not be read; the wording needs the label
/// of the commit, which the caller of the cached read adds.
#[derive(Clone)]
pub(crate) enum ConfigFault {
    /// git could not run.
    Git(String),
    NotACommit,
    /// git could not read the file; the first line of its stderr (names the
    /// object a partial clone lacks).
    Unreadable(String),
    NotUtf8,
    Parse(String),
}

impl ConfigFault {
    pub(crate) fn text(&self, label: &str) -> String {
        match self {
            ConfigFault::Git(m) => m.clone(),
            ConfigFault::NotACommit => format!("{label} does not resolve to a commit"),
            ConfigFault::Unreadable(why) if why.is_empty() => {
                format!("cannot read vouch.toml on {label}")
            }
            ConfigFault::Unreadable(why) => format!("cannot read vouch.toml on {label}: {why}"),
            ConfigFault::NotUtf8 => format!("vouch.toml on {label}: not valid UTF-8"),
            ConfigFault::Parse(m) => format!("vouch.toml on {label}: {m}"),
        }
    }
}

/// `load_config_at` without the label: the commit's config is read once.
pub(crate) fn read_config_at(root: &Path, full: &str) -> Result<Option<Config>, ConfigFault> {
    let run_git = |args: &[&str]| {
        git(root)
            .args(args)
            .output()
            .map_err(|e| ConfigFault::Git(format!("cannot run git: {e}")))
    };
    let o = run_git(&["rev-parse", "--verify", "-q", &format!("{full}^{{commit}}")])?;
    if !o.status.success() {
        return Err(ConfigFault::NotACommit);
    }
    let o = run_git(&["ls-tree", "-z", full, "--", "vouch.toml"])?;
    let unreadable = |o: &std::process::Output, object: &str| {
        let why = crate::excerpt::first_line(&o.stderr, 200);
        ConfigFault::Unreadable(if object.is_empty() {
            why
        } else {
            format!("{why} (object {object})")
        })
    };
    if !o.status.success() {
        return Err(unreadable(&o, ""));
    }
    if o.stdout.is_empty() {
        return Ok(None);
    }
    // `<mode> <type> <object>\t<path>`: the object a partial clone may lack.
    let listed = String::from_utf8_lossy(&o.stdout).into_owned();
    let object = listed.split_whitespace().nth(2).unwrap_or("");
    let out = run_git(&["show", &format!("{full}:vouch.toml")])?;
    if !out.status.success() {
        return Err(unreadable(&out, object));
    }
    let text = String::from_utf8(out.stdout).map_err(|_| ConfigFault::NotUtf8)?;
    Config::parse(&text).map(Some).map_err(ConfigFault::Parse)
}

pub(crate) type Fingerprints = HashMap<String, Result<String, String>>;

pub(crate) fn fingerprints(fpr: &mut Fingerprinter, cfg: &Config, shared: &Shared) -> Fingerprints {
    cfg.check
        .iter()
        .map(|(n, c)| (n.clone(), fpr.check(shared, c)))
        .collect()
}

fn covers_set(c: &Check) -> BTreeSet<&str> {
    c.covers.iter().map(String::as_str).collect()
}

/// The names of the checks of `cfg` that cover `name`.
fn coverers<'a>(cfg: &'a Config, name: &str) -> BTreeSet<&'a str> {
    cfg.check
        .iter()
        .filter(|(n, c)| n.as_str() != name && c.covers.iter().any(|x| x == name))
        .map(|(n, _)| n.as_str())
        .collect()
}

/// The entries of both configs: the local checks in declaration order, then
/// the protected ones that did not collapse into a local one.
pub(crate) fn build_items(
    local: &Config,
    protected: Option<&Config>,
    branch: &str,
    local_fps: &Fingerprints,
    protected_fps: Option<&Fingerprints>,
) -> (Vec<Item>, HashMap<(Side, String), usize>) {
    let mut items: Vec<Item> = Vec::new();
    let mut map: HashMap<(Side, String), usize> = HashMap::new();
    // Equal definitions collapse, but never next to a covering check that
    // does not collapse too: coverage is accepted within one side.
    let mut collapsed: HashSet<&str> = HashSet::new();
    if let (Some(p), Some(pfps)) = (protected, protected_fps) {
        for (name, c) in &local.check {
            if let Some(pc) = p.check.get(name) {
                if pfps[name] == local_fps[name]
                    && pc.manual == c.manual
                    && covers_set(pc) == covers_set(c)
                    && coverers(p, name) == coverers(local, name)
                {
                    collapsed.insert(name.as_str());
                }
            }
        }
        loop {
            let gone: Vec<&str> = collapsed
                .iter()
                .copied()
                .filter(|n| coverers(local, n).iter().any(|y| !collapsed.contains(y)))
                .collect();
            if gone.is_empty() {
                break;
            }
            for n in gone {
                collapsed.remove(n);
            }
        }
    }
    for (name, c) in &local.check {
        let idx = items.len();
        let mut check = c.clone();
        let mut requires: Vec<String> = c.require.iter().cloned().collect();
        if let Some(p) = protected {
            if let Some(pc) = p.check.get(name) {
                if collapsed.contains(name.as_str()) {
                    if pc.timeout_dur < check.timeout_dur {
                        check.timeout_dur = pc.timeout_dur;
                        check.timeout = pc.timeout.clone();
                    }
                    if let Some(r) = &pc.require {
                        if !requires.contains(r) {
                            requires.push(r.clone());
                        }
                    }
                    map.insert((Side::Protected, name.clone()), idx);
                }
            }
        }
        map.insert((Side::Local, name.clone()), idx);
        items.push(Item {
            key: name.clone(),
            name: name.clone(),
            side: Side::Local,
            check,
            requires,
            fp: local_fps[name].clone(),
        });
    }
    if let (Some(p), Some(pfps)) = (protected, protected_fps) {
        for (name, c) in &p.check {
            if collapsed.contains(name.as_str()) {
                continue;
            }
            map.insert((Side::Protected, name.clone()), items.len());
            items.push(Item {
                key: format!("{name}@{branch}"),
                name: name.clone(),
                side: Side::Protected,
                check: c.clone(),
                requires: c.require.iter().cloned().collect(),
                fp: pfps[name].clone(),
            });
        }
    }
    (items, map)
}

/// A recorded pass is keyed by name and fingerprint, and neither `timeout` nor
/// `require` is in the fingerprint. An entry whose name and definition equal
/// those of an entry of `tip` therefore runs under the smaller timeout and
/// with the tip's precondition too. The definition, not the fingerprint, is
/// compared: the fingerprint also holds file contents and the shared sections,
/// which can differ during a run and be equal on the commit the gate judges.
fn tighten(items: &mut [Item], tip: &Config) {
    for item in items.iter_mut() {
        let Some(tc) = tip.check.get(&item.name) else {
            continue;
        };
        if definition(tc) != definition(&item.check) {
            continue;
        }
        if tc.timeout_dur < item.check.timeout_dur {
            item.check.timeout_dur = tc.timeout_dur;
            item.check.timeout = tc.timeout.clone();
        }
        if let Some(r) = &tc.require {
            if !item.requires.contains(r) {
                item.requires.push(r.clone());
            }
        }
    }
}

/// Indices of the items that `covers` names, per covering item.
pub(crate) fn covers_of(items: &[Item], map: &HashMap<(Side, String), usize>) -> Vec<Vec<usize>> {
    items
        .iter()
        .map(|y| {
            y.check
                .covers
                .iter()
                .filter_map(|n| map.get(&(y.side, n.clone())).copied())
                .collect()
        })
        .collect()
}

/// Per entry, the entries that cover it.
pub(crate) fn coverers_of(n: usize, covers: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut coverers: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (y, xs) in covers.iter().enumerate() {
        for &x in xs {
            if x != y {
                coverers[x].push(y);
            }
        }
    }
    coverers
}

/// What the record decides for entry `x` and its fingerprint: the one rule of
/// `run`, `plan`, `status` and the gate. A `covered` line holds when a covering
/// entry of the same side has that fingerprint and a direct pass.
pub(crate) fn entry_standing<'a>(
    items: &[Item],
    coverers: &[Vec<usize>],
    loaded: &'a Loaded,
    x: usize,
) -> Standing<'a> {
    let item = &items[x];
    let Ok(fp) = &item.fp else {
        return Standing::NoPass;
    };
    loaded.standing(&item.name, fp, &|by| {
        covering_holds(items, coverers, loaded, x, by)
    })
}

/// Whether a `covered` line of entry `x` with `by` holds: a covering entry of
/// its side has the fingerprint `by` and a pass of its own.
pub(crate) fn covering_holds(
    items: &[Item],
    coverers: &[Vec<usize>],
    loaded: &Loaded,
    x: usize,
    by: &str,
) -> bool {
    coverers[x].iter().any(|&y| {
        items[y].fp.as_ref().is_ok_and(|f| f == by) && loaded.has_direct_pass(&items[y].name, by)
    })
}

/// Whether entry `x` has a pass for its fingerprint.
pub(crate) fn entry_has_pass(
    items: &[Item],
    coverers: &[Vec<usize>],
    loaded: &Loaded,
    x: usize,
) -> bool {
    entry_standing(items, coverers, loaded, x).is_pass()
}

struct Selection {
    selected: Vec<bool>,
    /// Selected and runs its own command.
    runs: Vec<bool>,
    /// Selected and covered by the running item.
    cover_by: Vec<Option<usize>>,
    /// Smart run only: an entry with a pass for its fingerprint.
    cached: Vec<bool>,
    /// Limited selection only: why each entry is touched.
    touch: Option<Vec<Option<Touch>>>,
}

/// Why a set of changed paths touches an entry. A path set that vouch cannot
/// tie to an entry's inputs touches it: selection may run too much, never too
/// little.
#[derive(Clone)]
pub(crate) enum Touch {
    /// Changed paths that match the entry's own inputs.
    Paths(Vec<(String, hint::Change)>),
    /// A changed path matches `[global] inputs`.
    Global(String),
    /// The config file itself changed (its repository-relative path).
    Config(String),
    /// The entry has `computed` inputs.
    Computed,
    /// The entry has no inputs.
    NoInputs,
}

impl Touch {
    pub(crate) fn text(&self) -> String {
        match self {
            Touch::Paths(p) => hint::Reason::Changed(p.clone()).text(),
            Touch::Global(p) => format!("global input {p}"),
            Touch::Config(c) => format!("{c} changed"),
            Touch::Computed => "computed inputs".to_string(),
            Touch::NoInputs => "no inputs: always".to_string(),
        }
    }

    pub(crate) fn json(&self) -> serde_json::Value {
        match self {
            Touch::Paths(p) => hint::Reason::Changed(p.clone()).json(),
            Touch::Global(p) => hint::Reason::Global(p.clone()).json(),
            Touch::Config(c) => serde_json::json!({"kind": "config", "path": c}),
            Touch::Computed => serde_json::json!({"kind": "computed"}),
            Touch::NoInputs => serde_json::json!({"kind": "no_inputs"}),
        }
    }
}

/// Whether `changes` touch `check`; `global` are the `[global] inputs` of the
/// config the entry comes from, `config_path` is the entry's config file.
fn touch_of(
    check: &Check,
    global: &[String],
    config_path: Option<&str>,
    changes: &[(String, hint::Change)],
) -> Result<Option<Touch>, String> {
    if !check.inputs.is_empty() {
        let m = config::PathMatcher::new(&check.inputs)?;
        let own: Vec<_> = changes
            .iter()
            .filter(|(p, _)| m.is_match(p))
            .cloned()
            .collect();
        if !own.is_empty() {
            return Ok(Some(Touch::Paths(own)));
        }
    }
    if !global.is_empty() {
        let g = config::PathMatcher::new(global)?;
        if let Some((p, _)) = changes.iter().find(|(p, _)| g.is_match(p)) {
            return Ok(Some(Touch::Global(p.clone())));
        }
    }
    if let Some(c) = config_path.filter(|c| changes.iter().any(|(p, _)| p == c)) {
        return Ok(Some(Touch::Config(c.to_string())));
    }
    if check.computed.is_some() {
        return Ok(Some(Touch::Computed));
    }
    if check.inputs.is_empty() {
        return Ok(Some(Touch::NoInputs));
    }
    Ok(None)
}

/// Per entry, whether `changes` touch it.
fn touches(
    items: &[Item],
    local: &Config,
    protected: Option<&Config>,
    config_path: Option<&str>,
    changes: &[(String, hint::Change)],
) -> Result<Vec<Option<Touch>>, String> {
    items
        .iter()
        .map(|item| match item.side {
            Side::Local => touch_of(&item.check, &local.global.inputs, config_path, changes),
            // Its own config is the protected tip's: a local edit of the
            // file does not change it.
            Side::Protected => touch_of(
                &item.check,
                protected.map_or(&[][..], |c| &c.global.inputs[..]),
                None,
                changes,
            ),
        })
        .collect()
}

fn select(
    items: &[Item],
    covers: &[Vec<usize>],
    args: &RunArgs,
    loaded: &Loaded,
    touch: Option<Vec<Option<Touch>>>,
) -> Result<Selection, String> {
    let n = items.len();
    let smart = !args.all && args.only.is_empty();
    let coverers = coverers_of(n, covers);
    let touched: Vec<bool> = match &touch {
        None => vec![true; n],
        Some(t) => t.iter().map(Option::is_some).collect(),
    };
    let has_pass = |x: usize| touched[x] && entry_has_pass(items, &coverers, loaded, x);
    let mut cached = vec![false; n];
    let mut selected = vec![false; n];
    if args.all {
        for (i, item) in items.iter().enumerate() {
            selected[i] = item.has_command();
        }
    } else if !args.only.is_empty() {
        for name in &args.only {
            let mut found = false;
            for (i, item) in items.iter().enumerate() {
                if item.key == *name || item.name == *name {
                    found = true;
                    if !item.has_command() {
                        return Err(format!("check {name} has no run command"));
                    }
                    selected[i] = true;
                }
            }
            if !found {
                return Err(format!("unknown check {name}"));
            }
        }
    } else {
        for (i, item) in items.iter().enumerate() {
            if !item.has_command() {
                continue;
            }
            cached[i] = has_pass(i);
            selected[i] = !item.check.manual && !cached[i] && touched[i];
        }
    }
    if !smart {
        cached = vec![false; n];
    }

    // Of two selected entries where one covers the other only the covering
    // one runs. Coverage does not chain: an entry that is itself covered
    // does not cover.
    let mut runs = vec![false; n];
    let mut cover_by = vec![None; n];
    let mut decided = vec![false; n];
    loop {
        let mut progress = false;
        for x in 0..n {
            if !selected[x] || decided[x] {
                continue;
            }
            let ys: Vec<usize> = coverers[x]
                .iter()
                .copied()
                .filter(|&y| selected[y])
                .collect();
            if ys.iter().all(|&y| decided[y]) {
                if let Some(&y) = ys.iter().find(|&&y| runs[y]) {
                    cover_by[x] = Some(y);
                } else {
                    runs[x] = true;
                }
                decided[x] = true;
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    for x in 0..n {
        if selected[x] && !decided[x] {
            runs[x] = true;
        }
    }
    Ok(Selection {
        selected,
        runs,
        cover_by,
        cached,
        touch,
    })
}

struct FpState {
    fpr: Fingerprinter,
    shared: [Option<Shared>; 2],
    /// When the latest listing of the work tree started.
    listed_at: Option<Instant>,
    /// When the shared part of each side was last computed (from a listing
    /// no older than `listed_at`).
    shared_at: [Option<Instant>; 2],
}

/// How an item ended.
struct Done {
    outcome: Outcome,
    secs: f64,
    note: Option<String>,
    log: Option<PathBuf>,
    attempts: Option<u32>,
}

impl Done {
    fn new(outcome: Outcome, note: Option<String>) -> Done {
        Done {
            outcome,
            secs: 0.0,
            note,
            log: None,
            attempts: None,
        }
    }
}

struct Ctx<'a> {
    /// Where the checks run: the work tree, or the export of the index.
    root: &'a Path,
    in_export: bool,
    items: &'a [Item],
    cfgs: [Option<&'a Config>; 2],
    fp: Mutex<FpState>,
    record: &'a Record,
    run_id: String,
    wt: String,
    run_dir: PathBuf,
    /// For a running item, the items it covers in this run.
    covers_run: Vec<Vec<usize>>,
    /// The fingerprint components of each entry, for its hint.
    parts: Vec<Option<Parts>>,
    results: Mutex<Vec<Option<Done>>>,
    errors: &'a Mutex<Vec<String>>,
    /// Name and fingerprint of the checks whose own command ended `fail` or
    /// `timeout` in this run. Guards the record writes of `fail`, `timeout`
    /// and `covered`.
    failed: Mutex<HashSet<(String, String)>>,
}

/// Write one event; a failure is collected like a failed record write.
fn emit(record: &Record, errors: &Mutex<Vec<String>>, event: &Event) {
    if let Err(msg) = events::append(record, event) {
        lock(errors).push(msg);
    }
}

/// Pairs every `run_start` with a `run_end`: when `run` returns early (an
/// error after the start), the drop writes `run_end` with exit 2.
struct RunEndGuard<'a> {
    record: &'a Record,
    wt: &'a str,
    run: &'a str,
    started: Instant,
    armed: bool,
}

impl Drop for RunEndGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let secs = self.started.elapsed().as_secs_f64();
            let _ = events::append(
                self.record,
                &Event::run_end(self.wt, self.run, "fail", 2, secs),
            );
        }
    }
}

/// The `check_end` event of an entry; `log` is `None` for a result without one.
fn end_event(
    wt: &str,
    run: &str,
    item: &Item,
    outcome: Outcome,
    attempts: u32,
    secs: f64,
    log: Option<&Path>,
) -> Event {
    let fp = item.fp.as_deref().ok();
    let log = log.map(|p| p.to_string_lossy().into_owned());
    Event::check_end(
        wt,
        run,
        &item.key,
        fp,
        outcome.as_str(),
        attempts,
        secs,
        log.as_deref(),
    )
}

impl Ctx<'_> {
    /// The fingerprint of `item` from the work tree as it is after `ended`.
    /// A listing and a shared part that started after `ended` are reused, so
    /// checks that end close together share one refresh.
    fn rehash(&self, item: &Item, ended: Instant) -> Result<String, String> {
        let s = item.side.index();
        let cfg = self.cfgs[s].ok_or("no config")?;
        let mut guard = lock(&self.fp);
        let st = &mut *guard;
        if !st.listed_at.is_some_and(|l| l > ended) {
            let started = Instant::now();
            st.fpr.relist()?;
            st.listed_at = Some(started);
            st.shared_at = [None, None];
        }
        if !st.shared_at[s].is_some_and(|a| a > ended) {
            let started = Instant::now();
            st.shared[s] = Some(st.fpr.shared(cfg)?);
            st.shared_at[s] = Some(started);
        }
        let shared = st.shared[s].as_ref().ok_or("no shared fingerprint")?;
        st.fpr.check(shared, &item.check)
    }

    /// Remember what the fingerprint of `idx` was made of.
    fn write_hint(&self, idx: usize, fp: &str) {
        if let Some(p) = &self.parts[idx] {
            hint::write(self.record.dir(), &self.items[idx].key, fp, p);
        }
    }

    fn append(
        &self,

        name: &str,
        fp: &str,
        outcome: &str,
        attempts: u32,
        secs: f64,
        by: Option<&str>,
    ) {
        let mut e = RecordEntry::new(name, fp, outcome);
        e.attempts = attempts;
        e.secs = secs;
        e.run = self.run_id.clone();
        e.wt = self.wt.clone();
        e.by = by.map(str::to_string);
        if let Err(msg) = self.record.append(&e) {
            lock(self.errors).push(msg);
        }
    }
}

fn safe_name(key: &str) -> String {
    key.replace('/', "_")
}

/// Run one item to the end of its attempts, re-hash, record.
fn run_item(ctx: &Ctx, idx: usize, stop: &AtomicBool) -> Done {
    let item = &ctx.items[idx];
    let fp = match &item.fp {
        Ok(f) => f.clone(),
        Err(e) => return Done::new(Outcome::Fail, Some(e.clone())),
    };
    let cmd = item.check.run.clone().unwrap_or_default();
    let log_path = ctx.run_dir.join(format!("{}.log", safe_name(&item.key)));
    let mut log = match File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            return Done::new(
                Outcome::Fail,
                Some(format!("cannot create {}: {e}", log_path.display())),
            )
        }
    };
    let _ = writeln!(log, "# vouch: {cmd}");
    let start = Instant::now();
    let max_attempts = 1 + item.check.retries;
    let mut attempt = 0u32;
    let (mut outcome, mut note);
    loop {
        attempt += 1;
        if attempt >= 2 {
            let _ = writeln!(log, "# vouch: attempt {attempt}");
        }
        emit(
            ctx.record,
            ctx.errors,
            &Event::check_start(&ctx.wt, &ctx.run_id, &item.key, &fp, attempt),
        );
        let ran = log
            .try_clone()
            .map_err(|e| format!("cannot use the log file: {e}"))
            .and_then(|l| {
                process::run_logged(
                    &cmd,
                    ctx.root,
                    l,
                    item.check.timeout_dur,
                    stop,
                    ctx.in_export,
                )
            });
        let (status, stopped) = match ran {
            Ok(r) => r,
            Err(e) => {
                outcome = Outcome::Fail;
                note = Some(e);
                break;
            }
        };
        // After Ctrl-C nothing counts, whatever the group exited with (a
        // trap can turn the signal into exit 0). A group that got the signal
        // from the watcher before this thread saw the stop flag ends with a
        // signal and not as `stopped`.
        if stopped
            || SIGNALLED.load(Ordering::SeqCst)
            || (stop.load(Ordering::SeqCst) && status != Status::Exit(0))
        {
            outcome = Outcome::Killed;
            note = None;
            break;
        }
        match status {
            Status::Exit(0) => {
                if attempt >= 2 {
                    outcome = Outcome::Flaky;
                    note = Some(format!("passed on attempt {attempt}"));
                } else {
                    outcome = Outcome::Pass;
                    note = None;
                }
                break;
            }
            Status::Exit(c) if item.check.findings_exit == Some(i64::from(c)) => {
                outcome = Outcome::Findings;
                note = Some(format!("exit {c}"));
                break;
            }
            Status::Timeout => {
                outcome = Outcome::Timeout;
                note = Some(format!("after {}", item.check.timeout));
                break;
            }
            Status::Exit(c) => {
                outcome = Outcome::Fail;
                note = Some(format!("exit {c}"));
            }
            Status::Signal(n) => {
                outcome = Outcome::Fail;
                note = Some(format!("signal {n}"));
            }
        }
        if attempt >= max_attempts {
            break;
        }
    }
    let ended = Instant::now();
    let secs = start.elapsed().as_secs_f64();

    if matches!(
        outcome,
        Outcome::Pass | Outcome::Flaky | Outcome::Findings | Outcome::Fail | Outcome::Timeout
    ) && ctx.rehash(item, ended).ok().as_ref() != Some(&fp)
    {
        outcome = Outcome::Discarded;
        note = Some("inputs changed during the run".to_string());
    }
    if matches!(outcome, Outcome::Fail | Outcome::Timeout) {
        // The line and the mark go under one lock: a `covered` line of the
        // same name and fingerprint is either already in the file before this
        // line, or never written in this run.
        let mut failed = lock(&ctx.failed);
        ctx.append(&item.name, &fp, outcome.as_str(), attempt, secs, None);
        failed.insert((item.name.clone(), fp.clone()));
        drop(failed);
        ctx.write_hint(idx, &fp);
    } else if matches!(outcome, Outcome::Pass | Outcome::Flaky | Outcome::Findings) {
        ctx.append(&item.name, &fp, outcome.as_str(), attempt, secs, None);
        ctx.write_hint(idx, &fp);
    }
    if matches!(outcome, Outcome::Pass | Outcome::Flaky | Outcome::Findings) {
        for &x in &ctx.covers_run[idx] {
            let covered = &ctx.items[x];
            let d = match &covered.fp {
                Ok(cfp) => {
                    if ctx.rehash(covered, ended).ok().as_ref() == Some(cfp) {
                        // Decided and written under the lock that guards a
                        // failure's line, so no order of finishing leaves a
                        // `covered` line after a `fail` of the same inputs.
                        let failed = lock(&ctx.failed);
                        if failed.contains(&(covered.name.clone(), cfp.clone())) {
                            Done::new(
                                Outcome::NotRun,
                                Some(format!("{} failed on the same inputs", covered.name)),
                            )
                        } else {
                            ctx.append(&covered.name, cfp, "covered", 1, 0.0, Some(&fp));
                            drop(failed);
                            ctx.write_hint(x, cfp);
                            Done::new(Outcome::Covered, Some(format!("by {}", item.key)))
                        }
                    } else {
                        Done::new(
                            Outcome::Discarded,
                            Some("inputs changed during the run".to_string()),
                        )
                    }
                }
                Err(e) => Done::new(Outcome::Fail, Some(e.clone())),
            };
            lock(&ctx.results)[x] = Some(d);
        }
    }
    Done {
        outcome,
        secs,
        note,
        log: Some(log_path),
        attempts: Some(attempt),
    }
}

/// One line of the result list.
struct Line {
    outcome: Outcome,
    /// Shown name: `<name>@<branch>` for a protected entry.
    name: String,
    /// The name in the record.
    check: String,
    /// `local` or `protected`.
    config: &'static str,
    fp: Option<String>,
    attempts: Option<u32>,
    secs: Option<f64>,
    note: Option<String>,
    log: Option<PathBuf>,
}

impl Line {
    fn of(item: &Item, outcome: Outcome) -> Line {
        Line {
            outcome,
            name: item.key.clone(),
            check: item.name.clone(),
            config: match item.side {
                Side::Local => "local",
                Side::Protected => "protected",
            },
            fp: item.fp.as_ref().ok().cloned(),
            attempts: None,
            secs: None,
            note: None,
            log: None,
        }
    }
}

/// The one place that formats a result line.
fn format_line(l: &Line, name_width: usize) -> String {
    let secs = l
        .secs
        .map_or_else(|| "-".to_string(), |s| format!("{s:.1}s"));
    let mut s = format!(
        "{:<9} {:<w$} {secs}",
        l.outcome.as_str(),
        l.name,
        w = name_width
    );
    if let Some(n) = &l.note {
        s.push_str("   ");
        s.push_str(n);
    }
    s
}

const COUNT_ORDER: [Outcome; 10] = [
    Outcome::Fail,
    Outcome::Timeout,
    Outcome::Discarded,
    Outcome::Killed,
    Outcome::Findings,
    Outcome::NotRun,
    Outcome::Flaky,
    Outcome::Pass,
    Outcome::Covered,
    Outcome::Cached,
];

/// The verdict line and whether the verdict is `fail`.
fn verdict(lines: &[Line], selected: usize, cancelled: bool, secs: f64) -> (String, bool) {
    let count = |o: Outcome| lines.iter().filter(|l| l.outcome == o).count();
    if selected == 0 && !cancelled {
        return (
            format!(
                "vouch: pass: nothing to run, {} cached ({secs:.1}s)",
                count(Outcome::Cached)
            ),
            false,
        );
    }
    let mut parts = Vec::new();
    for o in COUNT_ORDER {
        let n = count(o);
        if n == 0 {
            continue;
        }
        let mut p = format!("{n} {}", o.as_str());
        if matches!(
            o,
            Outcome::Fail
                | Outcome::Timeout
                | Outcome::Discarded
                | Outcome::Killed
                | Outcome::Findings
        ) {
            let names: Vec<&str> = lines
                .iter()
                .filter(|l| l.outcome == o)
                .map(|l| l.name.as_str())
                .collect();
            p.push_str(&format!(" ({})", names.join(", ")));
        }
        parts.push(p);
    }
    let failed = cancelled
        || [
            Outcome::Fail,
            Outcome::Timeout,
            Outcome::Discarded,
            Outcome::Killed,
        ]
        .iter()
        .any(|o| count(*o) > 0);
    let word = if failed { "fail" } else { "pass" };
    (
        format!("vouch: {word}: {} ({secs:.1}s)", parts.join(", ")),
        failed,
    )
}

struct DoneMarker(PathBuf);

impl Drop for DoneMarker {
    fn drop(&mut self) {
        let _ = File::create(self.0.join("done"));
    }
}

/// Keep the newest `keep` run folders with a `done` marker; folders without
/// one are never deleted.
pub(crate) fn prune_runs(wt_dir: &Path, keep: usize) -> usize {
    let Ok(rd) = std::fs::read_dir(wt_dir) else {
        return 0;
    };
    // Real directories only: a symlink is never followed.
    let mut done: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| p.join("done").is_file())
        .collect();
    done.sort();
    let excess = done.len().saturating_sub(keep);
    let mut removed = 0;
    for p in done.into_iter().take(excess) {
        if std::fs::remove_dir_all(p).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Everything `run` and `plan` need to decide what runs: the one selection.
struct Prepared {
    local: Config,
    protected: Option<Config>,
    fpr: Fingerprinter,
    local_shared: Shared,
    protected_shared: Option<Shared>,
    items: Vec<Item>,
    map: HashMap<(Side, String), usize>,
    /// Per entry, the entries of its side that cover it.
    coverers: Vec<Vec<usize>>,
    record: Record,
    loaded: Loaded,
    sel: Selection,
    /// `run --staged`: the export of the index the checks run in.
    export: Option<export::Export>,
}

/// `changed` (else `args.files`) limits a smart selection to the entries
/// those paths touch; the cache is asked as in any smart run.
fn prepare(
    repo: &Repo,
    args: &RunArgs,
    changed: Option<&[(String, hint::Change)]>,
) -> Result<Prepared, String> {
    // Only `--against` starts without a work-tree config: the commit it names
    // may be the one that removed it.
    // With `--staged` the local config is the staged `vouch.toml` and the
    // checks run in an export of the index.
    // The export is built first: the config and the listing both come from
    // its tree, so a `git add` during startup cannot mix two states.
    let export = if args.staged {
        Some(export::index(&repo.root)?)
    } else {
        None
    };
    let (local, no_local) = if let Some(e) = &export {
        let staged = crate::status::load_config_tree(e.path(), e.tree_id())?;
        let none = staged.is_none();
        (staged.unwrap_or_default(), none)
    } else {
        match repo.config {
            Some(_) => (config::load_for(repo)?, false),
            None => (Config::default(), true),
        }
    };
    // The work tree listing and the protected tip's config are independent
    // git calls: read them side by side. Errors keep their old order.
    let (protected_cfg, tip_cfg, fpr) = std::thread::scope(|s| {
        let listing = s.spawn(|| match &export {
            Some(e) => Fingerprinter::new(
                e.path(),
                Source::Commit {
                    rev: e.tree_id().to_string(),
                    export_dir: e.path().to_path_buf(),
                },
            )
            .map(|f| f.with_export(e.path()).with_versions_dir(&repo.root)),
            None => Fingerprinter::new(&repo.root, Source::Worktree),
        });
        let protected_cfg = load_protected_side(&repo.root, args.against.as_deref());
        // With `--against` the protected branch's tip still bounds what a
        // recorded pass may have been run with.
        let tip_cfg = args
            .against
            .as_ref()
            .map(|_| load_protected_side(&repo.root, None));
        let fpr = listing
            .join()
            .unwrap_or_else(|_| Err("git worker failed".into()));
        (protected_cfg, tip_cfg, fpr)
    });
    let ProtectedSide {
        label: branch,
        config: protected,
    } = protected_cfg?;
    if no_local && protected.is_none() {
        return Err(if args.staged {
            format!("no vouch.toml staged or on {branch}")
        } else {
            format!("no vouch.toml in {} or on {branch}", repo.root.display())
        });
    }
    let tip = match tip_cfg {
        Some(t) => t?.config,
        None => None,
    };
    let mut fpr = fpr?;

    let local_shared = fpr.shared(&local)?;
    let protected_shared = protected.as_ref().map(|c| fpr.shared(c)).transpose()?;
    let local_fps = fingerprints(&mut fpr, &local, &local_shared);
    let protected_fps = match (&protected, &protected_shared) {
        (Some(c), Some(s)) => Some(fingerprints(&mut fpr, c, s)),
        _ => None,
    };
    let (mut items, map) = build_items(
        &local,
        protected.as_ref(),
        &branch,
        &local_fps,
        protected_fps.as_ref(),
    );
    let tightening = if args.against.is_some() {
        tip.as_ref()
    } else {
        protected.as_ref()
    };
    if let Some(t) = tightening {
        tighten(&mut items, t);
    }
    let covers = covers_of(&items, &map);

    let record = Record::open(&repo.root)?;
    let loaded = record.read()?;
    let files: Vec<(String, hint::Change)> = args
        .files
        .iter()
        .map(|p| (p.to_string_lossy().into_owned(), hint::Change::Changed))
        .collect();
    let changes = match changed {
        Some(c) => Some(c),
        None if !files.is_empty() => Some(&files[..]),
        None => None,
    };
    let config_path = if args.staged {
        (!no_local).then(|| "vouch.toml".to_string())
    } else {
        repo.config
            .as_ref()
            .and_then(|c| {
                let canon = repo
                    .root
                    .canonicalize()
                    .unwrap_or_else(|_| repo.root.clone());
                c.strip_prefix(&repo.root)
                    .or_else(|_| c.strip_prefix(&canon))
                    .ok()
                    .or(Some(c.as_path()))
            })
            .map(|c| c.to_string_lossy().replace('\\', "/"))
    };
    let touch = match changes {
        Some(c) => Some(touches(
            &items,
            &local,
            protected.as_ref(),
            config_path.as_deref(),
            c,
        )?),
        None => None,
    };
    let sel = select(&items, &covers, args, &loaded, touch)?;
    let coverers = coverers_of(items.len(), &covers);
    Ok(Prepared {
        coverers,
        local,
        protected,
        fpr,
        local_shared,
        protected_shared,
        items,
        map,
        record,
        loaded,
        sel,
        export,
    })
}

pub fn run(repo: &Repo, args: &RunArgs, opts: &Options) -> Result<ExitCode, String> {
    let started = Instant::now();
    install_signal_handlers();
    // The fields are always filled; the text shows only where hooks were
    // installed once, so a plain runner stays quiet.
    let gate = crate::hooks::gate_state(&repo.root);
    if crate::hooks::vouch_branch_set(&repo.root) {
        gate.warn();
    }
    let Prepared {
        local,
        protected,
        fpr,
        local_shared,
        protected_shared,
        items,
        map,
        coverers: _,
        record,
        loaded: _,
        sel,
        export,
    } = prepare(repo, args, None)?;
    let matchers = Matchers::new(&local.run.fail_patterns, &local.run.warn_patterns)?;
    let n_selected = sel.selected.iter().filter(|s| **s).count();
    let n_cached = sel.cached.iter().filter(|c| **c).count();

    // The export removes every `GIT_*` variable, so a check would not see the
    // value its pass is recorded for.
    if export.is_some() {
        for (i, item) in items.iter().enumerate() {
            let cfg = match item.side {
                Side::Local => Some(&local),
                Side::Protected => protected.as_ref(),
            };
            let bad = cfg
                .filter(|_| sel.selected[i])
                .and_then(|c| c.env.keys().filter(|k| k.starts_with("GIT_")).min());
            if let Some(name) = bad {
                return Err(format!("[env] {name} of {} begins with GIT_", item.key));
            }
        }
    }
    // Where the checks run: the export of the index, else the work tree.
    let run_root: PathBuf = export
        .as_ref()
        .map_or_else(|| repo.root.clone(), |e| e.path().to_path_buf());

    // Preconditions of every entry that will run, in declaration order.
    for (i, item) in items.iter().enumerate() {
        if !sel.runs[i] || item.fp.is_err() {
            continue;
        }
        for cmd in &item.requires {
            let ran = if export.is_some() {
                process::run_sh_export(cmd, &run_root, REQUIRE_TIMEOUT)
            } else {
                process::run_sh(cmd, &run_root, REQUIRE_TIMEOUT, true)
            };
            let ok = matches!(ran, Ok(o) if o.status == Status::Exit(0));
            if SIGNALLED.load(Ordering::SeqCst) {
                eprintln!("vouch: interrupted");
                if opts.json {
                    let v = output::json(
                        None,
                        "fail",
                        1,
                        started.elapsed().as_secs_f64(),
                        &[],
                        &[],
                        &gate,
                    );
                    println!("{v}");
                }
                return Ok(ExitCode::from(1));
            }
            if !ok {
                return Err(format!("precondition for {} failed: {cmd}", item.key));
            }
        }
    }

    // In an export the fingerprints are computed again from its files, as for
    // a work tree: the checks run on that content, so it must be the content
    // their passes are recorded for, and the same computation decides after a
    // check ended.
    let (mut fpr, local_shared, protected_shared) = match &export {
        Some(e) if (0..items.len()).any(|i| sel.runs[i] && items[i].fp.is_ok()) => {
            let mut xf = Fingerprinter::new(e.path(), Source::Worktree)?
                .with_export(e.path())
                .with_export_git_dir(e.orig_git_dir())
                .with_versions_dir(&repo.root);
            let xl = xf.shared(&local)?;
            let xp = protected.as_ref().map(|c| xf.shared(c)).transpose()?;
            for (i, item) in items.iter().enumerate() {
                let (Some(fp), true) = (item.fp.as_ref().ok(), sel.runs[i]) else {
                    continue;
                };
                let shared = match item.side {
                    Side::Local => Some(&xl),
                    Side::Protected => xp.as_ref(),
                };
                let Some(shared) = shared else { continue };
                if xf.check(shared, &item.check).ok().as_ref() != Some(fp) {
                    return Err(format!("export differs from the index in {}", item.key));
                }
            }
            (xf, xl, xp)
        }
        _ => (fpr, local_shared, protected_shared),
    };

    let mut lines: Vec<Line> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut cancelled = false;
    let mut header = String::new();
    let mut shown_run: Option<String> = None;

    // Event writes fail like record writes: collected, the command exits 2.
    let event_errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let wt = worktree_id(&repo.root);
    let run_id = new_run_id(&repo.root);
    let cmd_line = std::iter::once("vouch".to_string())
        .chain(
            std::env::args_os()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>()
        .join(" ");
    let selected_names: Vec<String> = items
        .iter()
        .enumerate()
        .filter(|(i, _)| sel.selected[*i])
        .map(|(_, it)| it.key.clone())
        .collect();
    emit(
        &record,
        &event_errors,
        &Event::run_start(
            &wt,
            &run_id,
            &cmd_line,
            if args.staged { "index" } else { "worktree" },
            &selected_names,
        ),
    );
    let mut end_guard = RunEndGuard {
        record: &record,
        wt: &wt,
        run: &run_id,
        started,
        armed: true,
    };
    // Entries whose `check_end` was written when they ended.
    let ended: Mutex<Vec<bool>> = Mutex::new(vec![false; items.len()]);

    if n_selected > 0 {
        record.ensure_dir()?;
        let wt_dir = record.dir().join("logs").join(&wt);
        let run_dir = wt_dir.join(&run_id);
        std::fs::create_dir_all(&run_dir)
            .map_err(|e| format!("cannot create {}: {e}", run_dir.display()))?;
        // Marks the folder done on every way out, early returns included.
        let done_marker = DoneMarker(run_dir.clone());
        header = format!("vouch: run {run_id}: {n_selected} selected, {n_cached} cached");
        shown_run = Some(run_id.clone());
        if !opts.quiet && !opts.json {
            println!("{header}");
            let _ = std::io::stdout().flush();
        }
        let mut parts: Vec<Option<Parts>> = vec![None; items.len()];
        for (i, item) in items.iter().enumerate() {
            let shared = match item.side {
                Side::Local => Some(&local_shared),
                Side::Protected => protected_shared.as_ref(),
            };
            // Under `--against` the shown names of protected entries carry
            // the commit, and a hint per commit would pile up.
            // Nor does a run on an export write hint files.
            let hinted = !args.staged && (args.against.is_none() || item.side == Side::Local);
            if let (true, true, true, Some(shared)) =
                (sel.selected[i], item.fp.is_ok(), hinted, shared)
            {
                parts[i] = fpr.parts(shared, &item.check).ok();
            }
        }

        // The entries the scheduler sees, with their references resolved:
        // the ones that run and, behind their covering entry, the covered
        // ones (they end at once with what the covering entry made of them),
        // so that an `after` on a covered entry waits for it and follows it.
        let run_idx: Vec<usize> = (0..items.len())
            .filter(|&i| sel.runs[i] || (sel.selected[i] && sel.cover_by[i].is_some()))
            .collect();
        let pos: HashMap<usize, usize> = run_idx.iter().enumerate().map(|(p, &i)| (i, p)).collect();
        let mut entries = Vec::new();
        for &i in &run_idx {
            let item = &items[i];
            if !sel.runs[i] {
                let y = sel.cover_by[i].and_then(|y| pos.get(&y)).copied();
                entries.push(scheduler::Entry {
                    name: item.key.clone(),
                    after: y.into_iter().collect(),
                    not_with: Vec::new(),
                    exclusive: false,
                    weight: 1,
                });
                continue;
            }
            let me = pos[&i];
            let resolve = |n: &str, for_after: bool| match map.get(&(item.side, n.to_string())) {
                None => Resolved::Unknown,
                Some(&j) if !sel.selected[j] => Resolved::NotSelected,
                Some(&j) if sel.runs[j] => Resolved::Selected(pos[&j]),
                // A covered entry: `after` waits for it (unless this entry
                // is the one covering it), `not_with` means its coverer.
                Some(&j) => match sel.cover_by[j] {
                    Some(y) if for_after && y == i => Resolved::NotSelected,
                    Some(_) if for_after => Resolved::Selected(pos[&j]),
                    Some(y) => Resolved::Selected(pos[&y]),
                    None => Resolved::NotSelected,
                },
            };
            let after: Vec<usize> =
                scheduler::resolve_refs(&item.check.after, |n| resolve(n, true))
                    .map_err(|e| format!("check {}: {e}", item.key))?
                    .into_iter()
                    .filter(|&p| p != me)
                    .collect();
            let not_with = scheduler::resolve_refs(&item.check.not_with, |n| resolve(n, false))
                .map_err(|e| format!("check {}: {e}", item.key))?;
            entries.push(scheduler::Entry {
                name: item.key.clone(),
                after,
                not_with,
                exclusive: item.check.exclusive,
                weight: item.check.weight,
            });
        }
        let mut covers_run: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
        for (x, by) in sel.cover_by.iter().enumerate() {
            if let Some(y) = by {
                covers_run[*y].push(x);
            }
        }
        let key_to_item: HashMap<&str, usize> = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.key.as_str(), i))
            .collect();

        let ctx = Ctx {
            root: &run_root,
            in_export: export.is_some(),
            items: &items,
            cfgs: [Some(&local), protected.as_ref()],
            fp: Mutex::new(FpState {
                fpr,
                shared: [Some(local_shared), protected_shared],
                listed_at: None,
                shared_at: [None, None],
            }),
            record: &record,
            run_id: run_id.clone(),
            wt: wt.clone(),
            run_dir: run_dir.clone(),
            covers_run,
            parts,
            results: Mutex::new((0..items.len()).map(|_| None).collect()),
            errors: &event_errors,
            failed: Mutex::new(HashSet::new()),
        };
        let jobs = opts
            .jobs
            .map_or_else(|| scheduler::resolve_jobs(&local.run.jobs), |j| j.max(1));
        let fail_fast = opts.fail_fast.unwrap_or(local.run.fail_fast);
        let reports = scheduler::run(entries, jobs, fail_fast, &SIGNALLED, |e, stop| {
            let idx = key_to_item[e.name.as_str()];
            if !sel.runs[idx] {
                // Covered: its covering entry has decided already.
                return lock(&ctx.results)[idx]
                    .as_ref()
                    .map_or(Outcome::Fail, |d| d.outcome);
            }
            let done = run_item(&ctx, idx, stop);
            let outcome = done.outcome;
            let ev = end_event(
                &wt,
                &run_id,
                &items[idx],
                outcome,
                done.attempts.unwrap_or(0),
                done.secs,
                done.log.as_deref(),
            );
            emit(&record, &event_errors, &ev);
            lock(&ended)[idx] = true;
            lock(&ctx.results)[idx] = Some(done);
            outcome
        });
        cancelled = SIGNALLED.load(Ordering::SeqCst);
        errors.extend(lock(ctx.errors).drain(..));
        let mut results = std::mem::take(&mut *lock(&ctx.results));

        let report_of: HashMap<&str, &scheduler::Report> =
            reports.iter().map(|r| (r.name.as_str(), r)).collect();
        for (i, item) in items.iter().enumerate() {
            if !sel.selected[i] {
                if sel.cached[i] {
                    lines.push(Line::of(item, Outcome::Cached));
                    emit(
                        &record,
                        &event_errors,
                        &end_event(&wt, &run_id, item, Outcome::Cached, 0, 0.0, None),
                    );
                }
                continue;
            }
            let (outcome, secs, note, log, attempts) = match results[i].take() {
                Some(d) => (d.outcome, Some(d.secs), d.note, d.log, d.attempts),
                None => {
                    // Not started: `not_run`, behind a failed predecessor or
                    // the cancel; a covered entry behind its covering one.
                    let (o, n) = match (report_of.get(item.key.as_str()), sel.cover_by[i]) {
                        (Some(r), _) if r.outcome != Outcome::NotRun => {
                            (r.outcome, Some("internal error".to_string()))
                        }
                        (Some(r), _) => (Outcome::NotRun, r.note.clone()),
                        (None, Some(y)) => {
                            let ydone = match report_of.get(items[y].key.as_str()) {
                                Some(r) if r.outcome == Outcome::NotRun => None,
                                _ => Some(format!("after {} failed", items[y].key)),
                            };
                            (Outcome::NotRun, ydone)
                        }
                        (None, None) => (Outcome::NotRun, None),
                    };
                    (o, None, n, None, None)
                }
            };
            let secs = if outcome == Outcome::NotRun {
                None
            } else {
                secs
            };
            if !lock(&ended)[i] {
                let tries = attempts.unwrap_or(u32::from(outcome == Outcome::Covered));
                let ev = end_event(
                    &wt,
                    &run_id,
                    item,
                    outcome,
                    tries,
                    secs.unwrap_or(0.0),
                    log.as_deref(),
                );
                emit(&record, &event_errors, &ev);
            }
            lines.push(Line {
                secs,
                note,
                log,
                attempts,
                ..Line::of(item, outcome)
            });
        }

        drop(done_marker);
        prune_runs(&wt_dir, local.run.keep_runs as usize);
    } else {
        for (i, item) in items.iter().enumerate() {
            if sel.cached[i] {
                lines.push(Line::of(item, Outcome::Cached));
                emit(
                    &record,
                    &event_errors,
                    &end_event(&wt, &run_id, item, Outcome::Cached, 0, 0.0, None),
                );
            }
        }
    }

    let total = started.elapsed().as_secs_f64();
    let (verdict_line, failed) = verdict(&lines, n_selected, cancelled, total);
    let any_findings = lines.iter().any(|l| l.outcome == Outcome::Findings);
    let exit = u8::from(failed || any_findings);
    // A write that failed earlier (record or events) makes the run exit 2,
    // and the end event says so.
    errors.extend(lock(&event_errors).drain(..));
    let (end_word, end_exit) = if errors.is_empty() {
        (if failed { "fail" } else { "pass" }, exit)
    } else {
        ("fail", 2)
    };
    emit(
        &record,
        &event_errors,
        &Event::run_end(&wt, &run_id, end_word, end_exit, total),
    );
    end_guard.armed = false;
    errors.extend(lock(&event_errors).drain(..));
    if opts.json {
        if let Some(e) = errors.first() {
            return Err(e.clone());
        }
        let shown = lines.as_slice();
        let fixed = output::json(shown_run.as_deref(), "fail", exit, total, shown, &[], &gate)
            .to_string()
            .len();
        let ex = output::excerpts(shown, &matchers, fixed);
        let word = if failed { "fail" } else { "pass" };
        let v = output::json(shown_run.as_deref(), word, exit, total, shown, &ex, &gate);
        println!("{v}");
        return Ok(ExitCode::from(exit));
    }
    if opts.quiet || n_selected == 0 {
        println!("{verdict_line}");
    } else {
        let fixed = header.len() + 1 + output::text(None, &lines, &[], &verdict_line).len();
        let ex = output::excerpts(&lines, &matchers, fixed);
        print!("{}", output::text(None, &lines, &ex, &verdict_line));
    }
    if let Some(e) = errors.first() {
        eprintln!("vouch: {e}");
        return Ok(ExitCode::from(2));
    }
    Ok(ExitCode::from(exit))
}
