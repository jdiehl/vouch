//! The event log: `events.jsonl` next to the record, same write rule.

use crate::record::{now_ts, Record, FORMAT_VERSION, MAX_LINE};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const EVENTS_FILE: &str = "events.jsonl";

/// The first 12 hex characters of the SHA-256 of the worktree top directory.
pub fn worktree_id(top: &Path) -> String {
    let digest = Sha256::digest(top.as_os_str().as_bytes());
    let mut out = String::with_capacity(12);
    for b in digest.iter().take(6) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// One event: an ordered list of fields, `v`, `ts`, `kind`, `wt` first.
#[derive(Debug, Clone)]
pub struct Event {
    fields: Vec<(&'static str, Value)>,
}

impl Event {
    fn new(kind: &str, wt: &str, more: Vec<(&'static str, Value)>) -> Event {
        let mut fields = vec![
            ("v", Value::from(FORMAT_VERSION)),
            ("ts", Value::from(now_ts())),
            ("kind", Value::from(kind)),
            ("wt", Value::from(wt)),
        ];
        fields.extend(more);
        Event { fields }
    }

    pub fn run_start(wt: &str, run: &str, cmd: &str, source: &str, checks: &[String]) -> Event {
        Event::new(
            "run_start",
            wt,
            vec![
                ("run", run.into()),
                ("cmd", cmd.into()),
                ("source", source.into()),
                ("checks", checks.into()),
            ],
        )
    }

    pub fn check_start(wt: &str, run: &str, check: &str, fp: &str, attempt: u32) -> Event {
        Event::new(
            "check_start",
            wt,
            vec![
                ("run", run.into()),
                ("check", check.into()),
                ("fp", fp.into()),
                ("attempt", attempt.into()),
            ],
        )
    }

    /// `log` is `None` for a `cached` result.
    #[allow(clippy::too_many_arguments)]
    pub fn check_end(
        wt: &str,
        run: &str,
        check: &str,
        fp: &str,
        outcome: &str,
        attempts: u32,
        secs: f64,
        log: Option<&str>,
    ) -> Event {
        let mut more = vec![
            ("run", run.into()),
            ("check", check.into()),
            ("fp", fp.into()),
            ("outcome", outcome.into()),
            ("attempts", attempts.into()),
            ("secs", secs.into()),
        ];
        if let Some(log) = log {
            more.push(("log", log.into()));
        }
        Event::new("check_end", wt, more)
    }

    pub fn run_end(wt: &str, run: &str, verdict: &str, exit: u8, secs: f64) -> Event {
        Event::new(
            "run_end",
            wt,
            vec![
                ("run", run.into()),
                ("verdict", verdict.into()),
                ("exit", exit.into()),
                ("secs", secs.into()),
            ],
        )
    }

    /// `new` is `None` for `pre-commit` (JSON null); `reason` is empty when allowed.
    pub fn gate(
        wt: &str,
        hook: &str,
        git_ref: &str,
        old: &str,
        new: Option<&str>,
        decision: &str,
        reason: &str,
    ) -> Event {
        Event::new(
            "gate",
            wt,
            vec![
                ("hook", hook.into()),
                ("ref", git_ref.into()),
                ("old", old.into()),
                ("new", new.map_or(Value::Null, Value::from)),
                ("decision", decision.into()),
                ("reason", reason.into()),
            ],
        )
    }

    fn render(&self, truncated: bool) -> String {
        let mut s = String::from("{");
        for (i, (k, v)) in self.fields.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&Value::from(*k).to_string());
            s.push(':');
            s.push_str(&v.to_string());
        }
        if truncated {
            s.push_str(",\"truncated\":true");
        }
        s.push_str("}\n");
        s
    }

    /// The line to write, at most [`MAX_LINE`] bytes including the newline and
    /// the byte that may repair a missing newline before it. Too long: the
    /// longest string is cut again and again, and `"truncated":true` is added.
    pub fn to_line(&self) -> Result<Vec<u8>, String> {
        let limit = MAX_LINE - 1;
        let line = self.render(false);
        if line.len() <= limit {
            return Ok(line.into_bytes());
        }
        let mut cut = self.clone();
        loop {
            let line = cut.render(true);
            if line.len() <= limit {
                return Ok(line.into_bytes());
            }
            if !cut.shrink(line.len() - limit) {
                return Err("an event line cannot be cut to fit".to_string());
            }
        }
    }

    /// Cut the longest string by about `excess` bytes; when every string is
    /// empty, drop the last element of an array. False when nothing is left.
    fn shrink(&mut self, excess: usize) -> bool {
        // Trailing array elements go first, keeping at least one.
        for (_, v) in self.fields.iter_mut() {
            if let Value::Array(a) = v {
                if a.len() > 1 {
                    // Drop about as many elements as the excess needs.
                    let each = a.last().map_or(1, |e| e.to_string().len() + 1);
                    let n = excess.div_ceil(each).clamp(1, a.len() - 1);
                    a.truncate(a.len() - n);
                    return true;
                }
            }
        }
        // Then the longest free-text field is cut by what is needed.
        let longest = self
            .fields
            .iter_mut()
            .filter(|(k, _)| FREE_TEXT.contains(k))
            .filter_map(|(_, v)| match v {
                Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .max_by_key(|s| s.len());
        if let Some(s) = longest {
            let mut to = s.len().saturating_sub(excess.max(1));
            while !s.is_char_boundary(to) {
                to -= 1;
            }
            s.truncate(to);
            return true;
        }
        false
    }
}

/// The fields that may be cut; every other field identifies the event.
const FREE_TEXT: [&str; 3] = ["cmd", "reason", "log"];

/// Append one event under the record lock.
pub fn append(rec: &Record, event: &Event) -> Result<(), String> {
    rec.append_line(EVENTS_FILE, &event.to_line()?)
}

/// Append and report whether the line was written. Never fails the caller.
pub fn append_best_effort(rec: &Record, event: &Event) -> bool {
    let Ok(line) = event.to_line() else {
        return false;
    };
    rec.try_append_line(EVENTS_FILE, &line, std::time::Duration::from_millis(500))
        .unwrap_or(false)
}

// ---- reader ----

/// Seconds since the epoch of an RFC 3339 time (`2026-12-08T10:15:00[.123]Z`
/// or with `+HH:MM`), as milliseconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = s.get(from..to)?;
        if part.bytes().all(|c| c.is_ascii_digit()) && !part.is_empty() {
            part.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut millis = 0;
    if b[i] == b'.' {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &s[start..i];
        let first3: String = digits.chars().chain("00".chars()).take(3).collect();
        millis = first3.parse::<i64>().ok()?;
    }
    let offset = match s.get(i..)? {
        "Z" | "z" => 0,
        rest if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') => {
            if rest.as_bytes()[3] != b':' {
                return None;
            }
            let oh = rest.get(1..3)?.parse::<i64>().ok()?;
            let om = rest.get(4..6)?.parse::<i64>().ok()?;
            let o = oh * 3600 + om * 60;
            if rest.starts_with('-') {
                -o
            } else {
                o
            }
        }
        _ => return None,
    };
    // Days since 1970-01-01 of a civil date.
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + sec - offset) * 1000 + millis)
}

/// `30m`, `2h`, `3d` (also `s`, `w`) as milliseconds.
pub fn parse_duration(s: &str) -> Option<i64> {
    let unit = s.chars().last()?;
    let n: i64 = s[..s.len() - unit.len_utf8()].parse().ok()?;
    let secs = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return None,
    };
    if n < 0 {
        return None;
    }
    n.checked_mul(secs)?.checked_mul(1000)
}

/// The cut-off in epoch milliseconds for a `--since` value.
pub fn since_cutoff(value: &str, now_ms: i64) -> Result<i64, String> {
    if let Some(ms) = parse_rfc3339(value) {
        return Ok(ms);
    }
    if let Some(d) = parse_duration(value) {
        return Ok(now_ms - d);
    }
    Err(format!(
        "--since: {value}: not an RFC 3339 time or a duration like 2h, 3d, 30m"
    ))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The usable lines of the event log, unchanged, with their parsed value:
/// unparsable, unknown-`v` and an unterminated last line are skipped. A
/// missing file is an empty list.
pub fn read_lines(rec: &Record) -> Result<Vec<(String, Value)>, String> {
    if rec.dir().exists() {
        rec.verify_trust()?;
    }
    let path = rec.dir().join(EVENTS_FILE);
    let mut bytes = Vec::new();
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
    {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    }
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut out = Vec::new();
    for raw in bytes[..end].split(|b| *b == b'\n') {
        let Ok(text) = std::str::from_utf8(raw) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        if value.get("v").and_then(Value::as_u64) != Some(FORMAT_VERSION)
            || !value.get("kind").is_some_and(Value::is_string)
        {
            continue;
        }
        out.push((text.to_string(), value));
    }
    Ok(out)
}

fn human_value(v: &Value) -> String {
    match v {
        Value::String(s) => {
            if !s.is_empty()
                && !s
                    .chars()
                    .any(|c| c.is_whitespace() || c == '"' || c == '\\')
            {
                s.clone()
            } else {
                v.to_string()
            }
        }
        Value::Array(a) => a.iter().map(human_value).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

/// `<ts> <kind> <key=value ...>`.
pub fn human_line(v: &Value) -> String {
    let mut s = format!(
        "{} {}",
        v.get("ts").and_then(Value::as_str).unwrap_or("-"),
        v.get("kind").and_then(Value::as_str).unwrap_or("-")
    );
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if matches!(k.as_str(), "v" | "ts" | "kind") {
                continue;
            }
            s.push_str(&format!(" {k}={}", human_value(val)));
        }
    }
    s
}

/// `vouch events`: the text to print, one line per event.
pub fn render(rec: &Record, since: Option<&str>, json: bool) -> Result<String, String> {
    let cutoff = since.map(|s| since_cutoff(s, now_ms())).transpose()?;
    let mut out = String::new();
    for (raw, value) in read_lines(rec)? {
        if let Some(cutoff) = cutoff {
            let ts = value
                .get("ts")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);
            if !ts.is_some_and(|t| t >= cutoff) {
                continue;
            }
        }
        out.push_str(&if json { raw } else { human_line(&value) });
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_id_is_12_hex() {
        let id = worktree_id(Path::new("/tmp/x"));
        assert_eq!(id.len(), 12);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(id, worktree_id(Path::new("/tmp/y")));
    }

    #[test]
    fn gate_event_has_common_fields() {
        let e = Event::gate("abc", "pre-commit", "main", "1234", None, "allowed", "");
        let line = String::from_utf8(e.to_line().unwrap()).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["kind"], "gate");
        assert_eq!(v["wt"], "abc");
        assert!(v["new"].is_null());
        assert!(line.starts_with("{\"v\":1,\"ts\":"));
    }

    #[test]
    fn long_reason_is_cut() {
        let reason = "x".repeat(10 * 1024);
        let e = Event::gate(
            "abc",
            "reference-transaction",
            "refs/heads/main",
            "a",
            Some("b"),
            "refused",
            &reason,
        );
        let line = e.to_line().unwrap();
        assert!(line.len() < MAX_LINE, "{}", line.len());
        let v: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["decision"], "refused");
        assert!(v["reason"].as_str().unwrap().len() > 3000);
    }

    #[test]
    fn multibyte_and_escapes_are_cut_safely() {
        let reason = "é\"\n".repeat(5000);
        let e = Event::gate("abc", "h", "r", "a", None, "refused", &reason);
        let line = e.to_line().unwrap();
        assert!(line.len() < MAX_LINE);
        serde_json::from_slice::<Value>(&line).unwrap();
    }

    #[test]
    fn long_check_list_is_cut() {
        let checks: Vec<String> = (0..2000).map(|i| format!("check-number-{i}")).collect();
        let wide: Vec<String> = (0..20)
            .map(|i| format!("{i:03}{}", "w".repeat(197)))
            .collect();
        for checks in [checks, wide] {
            let e = Event::run_start("abc", "r-1", "vouch", "worktree", &checks);
            let line = e.to_line().unwrap();
            assert!(line.len() < MAX_LINE);
            let v: Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(v["truncated"], true);
            for (k, want) in [
                ("kind", "run_start"),
                ("run", "r-1"),
                ("wt", "abc"),
                ("cmd", "vouch"),
                ("source", "worktree"),
            ] {
                assert_eq!(v[k], want);
            }
            assert!(v["ts"].as_str().unwrap().ends_with('Z'));
            assert_eq!(v["v"], 1);
            let kept: Vec<String> = v["checks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap().to_string())
                .collect();
            assert!(!kept.is_empty() && kept.len() < checks.len());
            assert_eq!(kept[..], checks[..kept.len()]);
        }
    }

    #[test]
    fn short_event_is_not_marked() {
        let e = Event::run_end("abc", "r-1", "pass", 0, 1.5);
        let v: Value = serde_json::from_slice(&e.to_line().unwrap()).unwrap();
        assert!(v.get("truncated").is_none());
    }

    #[test]
    fn truncated_event_after_unterminated_line_fits_one_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vouch");
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join(EVENTS_FILE);
        let first = Event::run_end("abc", "r-1", "pass", 0, 1.0)
            .to_line()
            .unwrap();
        // The first line lost its newline (a crashed writer).
        std::fs::write(&file, &first[..first.len() - 1]).unwrap();
        let before = std::fs::metadata(&file).unwrap().len();
        let reason = "z".repeat(10 * 1024);
        let e = Event::gate("abc", "h", "r", "a", None, "refused", &reason);
        append(&Record::at(path.clone()), &e).unwrap();
        let written = std::fs::metadata(&file).unwrap().len() - before;
        assert!(written <= MAX_LINE as u64, "{written}");
        let lines = read_lines(&Record::at(path)).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].1["truncated"], true);
    }

    #[test]
    fn best_effort_does_not_wait_on_a_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vouch");
        let rec = Record::at(path.clone());
        let e = Event::run_end("abc", "r-1", "pass", 0, 1.0);
        assert!(append_best_effort(&rec, &e));
        let held = std::fs::File::open(path.join("lock")).unwrap();
        held.lock().unwrap();
        let start = std::time::Instant::now();
        assert!(!append_best_effort(&rec, &e));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        held.unlock().unwrap();
        assert!(append_best_effort(&rec, &e));
        assert_eq!(read_lines(&rec).unwrap().len(), 2);
    }

    #[test]
    fn best_effort_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        // The record dir lies below a regular file: it cannot be created.
        let rec = Record::at(file.join("vouch"));
        let e = Event::run_end("abc", "r-1", "pass", 0, 1.5);
        assert!(!append_best_effort(&rec, &e));
    }

    #[test]
    fn rfc3339_and_durations() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_rfc3339("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(
            parse_rfc3339("2026-12-08T10:15:00.123Z"),
            Some(1_796_724_900_123)
        );
        assert_eq!(parse_rfc3339("garbage"), None);
        assert_eq!(parse_duration("2h"), Some(7_200_000));
        assert_eq!(parse_duration("30m"), Some(1_800_000));
        assert_eq!(parse_duration("3d"), Some(259_200_000));
        assert_eq!(parse_duration("h"), None);
        assert_eq!(parse_duration("5x"), None);
    }

    #[test]
    fn human_form() {
        let v: Value = serde_json::from_str(
            r#"{"v":1,"ts":"2026-12-08T10:15:00.123Z","kind":"gate","wt":"a","reason":"two words","new":null,"checks":["a","b"]}"#,
        )
        .unwrap();
        assert_eq!(
            human_line(&v),
            "2026-12-08T10:15:00.123Z gate checks=a,b new=null reason=\"two words\" wt=a"
        );
    }
}
