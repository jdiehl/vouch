//! Short excerpts of a check's output: the lines that name a failure or a
//! warning, and the tail. The log is read once, in bounded memory.

use regex::Regex;
use std::collections::VecDeque;
use std::io::BufRead;

/// Lines of a failure excerpt, markers included.
pub const MAX_LINES: usize = 60;
/// Pattern lines shown first in a failure excerpt.
const FAIL_FIRST: usize = 30;
/// Warning lines shown for a passing check.
const WARN_MAX: usize = 20;
/// Characters of one line.
pub const LINE_CHARS: usize = 200;
/// What the whole stdout of one command may hold.
pub const OUTPUT_BYTES: usize = 12_000;
/// The prefix of an excerpt line in the text output.
pub const PREFIX: &str = "    | ";

/// The compiled `fail_patterns` and `warn_patterns`.
pub struct Matchers {
    fail: Vec<Regex>,
    warn: Vec<Regex>,
}

impl Matchers {
    pub fn new(fail: &[String], warn: &[String]) -> Result<Matchers, String> {
        let compile = |list: &[String]| -> Result<Vec<Regex>, String> {
            list.iter()
                .map(|p| Regex::new(p).map_err(|e| format!("invalid pattern {p:?}: {e}")))
                .collect()
        };
        Ok(Matchers {
            fail: compile(fail)?,
            warn: compile(warn)?,
        })
    }
}

/// Bytes kept of one input line. Matching and the excerpt use only this
/// prefix; the rest of a longer line is read and dropped, so a log with one
/// enormous line costs no memory.
const LINE_KEEP: usize = 4 * LINE_CHARS;

/// Drop ANSI escape sequences, replace the other control characters (but not
/// the tab) with U+FFFD. The result needs no escaping beyond `"` and `\`.
fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                // CSI: parameters, then a final byte 0x40..=0x7e.
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                // Charset selection: ESC ( B, ESC ) 0 and the like.
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                    chars.next();
                }
                _ => {
                    chars.next();
                }
            }
        } else if c.is_control() && c != '\t' {
            out.push('\u{fffd}');
        } else {
            out.push(c);
        }
    }
    out
}

/// A line cut to `LINE_CHARS` characters, the last one `…` when it was cut.
fn cut(line: &str) -> String {
    let line = clean(line);
    if line.chars().count() <= LINE_CHARS {
        return line;
    }
    let mut s: String = line.chars().take(LINE_CHARS - 1).collect();
    s.push('…');
    s
}

/// Text for one line of output: control characters (newlines included)
/// replaced, at most `max` characters.
pub fn one_line(s: &str, max: usize) -> String {
    let cleaned: String = clean(s).replace('\t', " ");
    if cleaned.chars().count() <= max {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The first non-empty line of `bytes` (git's stderr), cut to `max`
/// characters; empty when there is none.
pub fn first_line(bytes: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    line.map_or_else(String::new, |l| one_line(l, max))
}

/// Read one line into `buf`, keeping at most `keep` bytes of it and dropping
/// the rest up to the newline. False at the end of the input.
fn read_line_bounded(
    r: &mut impl BufRead,
    buf: &mut Vec<u8>,
    keep: usize,
) -> std::io::Result<bool> {
    buf.clear();
    let mut any = false;
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            return Ok(any);
        }
        any = true;
        let (used, done) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        let room = keep.saturating_sub(buf.len());
        let take = room.min(used - usize::from(done));
        buf.extend_from_slice(&chunk[..take]);
        r.consume(used);
        if done {
            return Ok(true);
        }
    }
}

/// What one pass over the output keeps.
pub struct Scan {
    /// Lines of the output (the `# vouch:` header line is not one).
    total: usize,
    /// The first `FAIL_FIRST` lines that match `fail_patterns`, with index.
    fail_first: Vec<(usize, String)>,
    fail_total: usize,
    /// The last `MAX_LINES` lines, with index and whether they match.
    tail: VecDeque<(usize, String, bool)>,
    warn_first: Vec<String>,
    warn_total: usize,
}

impl Scan {
    pub fn of_reader(mut r: impl BufRead, m: &Matchers) -> Scan {
        let mut s = Scan {
            total: 0,
            fail_first: Vec::new(),
            fail_total: 0,
            tail: VecDeque::new(),
            warn_first: Vec::new(),
            warn_total: 0,
        };
        let mut buf = Vec::new();
        let mut first = true;
        while let Ok(true) = read_line_bounded(&mut r, &mut buf, LINE_KEEP) {
            let text = String::from_utf8_lossy(&buf);
            let line = text.trim_end_matches(['\n', '\r']);
            if first {
                first = false;
                if line.starts_with("# vouch: ") {
                    continue;
                }
            }
            let idx = s.total;
            s.total += 1;
            let is_fail = m.fail.iter().any(|re| re.is_match(line));
            let is_warn = m.warn.iter().any(|re| re.is_match(line));
            let shown = cut(line);
            if is_fail {
                s.fail_total += 1;
                if s.fail_first.len() < FAIL_FIRST {
                    s.fail_first.push((idx, shown.clone()));
                }
            }
            if is_warn {
                s.warn_total += 1;
                if s.warn_first.len() < WARN_MAX {
                    s.warn_first.push(shown.clone());
                }
            }
            if s.tail.len() == MAX_LINES {
                s.tail.pop_front();
            }
            s.tail.push_back((idx, shown, is_fail));
        }
        s
    }

    pub fn of_text(text: &str, m: &Matchers) -> Scan {
        Scan::of_reader(text.as_bytes(), m)
    }

    pub fn of_file(path: &std::path::Path, m: &Matchers) -> Scan {
        match std::fs::File::open(path) {
            Ok(f) => Scan::of_reader(std::io::BufReader::new(f), m),
            Err(_) => Scan::of_text("", m),
        }
    }

    /// The failure excerpt in at most `max_lines` lines (at most `MAX_LINES`):
    /// all lines when they fit, else the first lines that name a failure and
    /// the tail, with a marker for each skipped part.
    pub fn failure(&self, max_lines: usize) -> Vec<String> {
        let max = max_lines.clamp(3, MAX_LINES);
        let n = self.total;
        if n <= max {
            return self.tail.iter().map(|(_, l, _)| l.clone()).collect();
        }
        let first = &self.fail_first[..self.fail_first.len().min(FAIL_FIRST.min(max / 2))];
        // The tail takes what the pattern lines and the markers leave.
        let plan = |k: usize| {
            let limit = n - k;
            let kept = first.iter().filter(|(i, _)| *i < limit).count();
            let in_tail = self
                .tail
                .iter()
                .filter(|(i, _, f)| *i >= limit && *f)
                .count();
            let gap = self.fail_total - in_tail - kept;
            (kept, gap)
        };
        let mut k = max - first.len() - 1;
        let (mut kept, mut gap) = plan(k);
        if gap > 0 {
            k -= 1;
            (kept, gap) = plan(k);
        }
        let mut out: Vec<String> = first[..kept].iter().map(|(_, l)| l.clone()).collect();
        if gap > 0 {
            out.push(format!("... {gap} more lines that name a failure"));
        }
        out.push(format!("... the last {k} of {n} lines:"));
        out.extend(
            self.tail
                .iter()
                .skip(self.tail.len() - k)
                .map(|(_, l, _)| l.clone()),
        );
        out
    }

    /// The lines of a passing check that name a warning.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = self.warn_first.clone();
        if self.warn_total > out.len() {
            out.push(format!(
                "... {} more lines that name a warning",
                self.warn_total - out.len()
            ));
        }
        out
    }
}

/// The bytes the stdout of one command may still use for excerpts.
pub struct Budget {
    left: usize,
}

impl Budget {
    pub fn new(left: usize) -> Budget {
        Budget { left }
    }

    fn cost(lines: &[String]) -> usize {
        // The larger of the text and the JSON form of the line, so one budget
        // holds for both outputs.
        lines
            .iter()
            .map(|l| {
                let json = serde_json::to_string(l).map_or(l.len() + 2, |s| s.len());
                PREFIX.len() + l.len().max(json) + 1
            })
            .sum()
    }

    fn take(&mut self, lines: &[String]) -> bool {
        let c = Budget::cost(lines);
        if c > self.left {
            return false;
        }
        self.left -= c;
        true
    }

    /// The failure excerpt of `scan`, shortened until it fits; the line that
    /// sends to the log when nothing fits or the budget is used up.
    pub fn failure(&mut self, scan: &Scan, check: &str) -> Vec<String> {
        let mut max = MAX_LINES;
        loop {
            let lines = scan.failure(max);
            // An excerpt with no tail line left says nothing: send to the log.
            if lines.iter().any(|l| l.starts_with("... the last 0 of ")) {
                return self.more(check);
            }
            if self.take(&lines) {
                return lines;
            }
            if max <= 6 {
                return self.more(check);
            }
            max /= 2;
        }
    }

    /// The warning lines of `scan`, or the line that sends to the log.
    pub fn warnings(&mut self, scan: &Scan, check: &str) -> Vec<String> {
        let lines = scan.warnings();
        if lines.is_empty() || self.take(&lines) {
            return lines;
        }
        self.more(check)
    }

    fn more(&mut self, check: &str) -> Vec<String> {
        let line = vec![format!("... more: vouch log {check}")];
        // The caller reserved room for this line; nothing else fits after it.
        self.left = 0;
        line
    }
}

/// The bytes of the fallback line of `check`.
pub fn more_cost(check: &str) -> usize {
    Budget::cost(&[format!("... more: vouch log {check}")])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line_takes_the_first_non_empty_line_and_cuts_it() {
        assert_eq!(first_line(b"", 50), "");
        assert_eq!(first_line(b"\n  \n", 50), "");
        assert_eq!(first_line(b"\n fatal: x \nmore\n", 50), "fatal: x");
        let long = "é".repeat(300);
        assert!(first_line(long.as_bytes(), 20).chars().count() <= 20);
        assert_eq!(first_line(b"\xff bad\nnext", 50).lines().count(), 1);
    }

    fn m() -> Matchers {
        Matchers::new(&["FAIL".to_string()], &["warn".to_string()]).unwrap()
    }

    fn numbered(n: usize, every: usize) -> String {
        (0..n)
            .map(|i| {
                if i % every == 0 {
                    format!("FAIL {i}\n")
                } else {
                    format!("line {i}\n")
                }
            })
            .collect()
    }

    #[test]
    fn short_output_is_complete() {
        let s = Scan::of_text("# vouch: x\na\nFAIL b\nc\n", &m());
        assert_eq!(s.failure(60), vec!["a", "FAIL b", "c"]);
    }

    #[test]
    fn long_output_keeps_pattern_lines_and_tail() {
        let s = Scan::of_text(&numbered(10_000, 100), &m());
        let e = s.failure(60);
        assert!(e.len() <= 60, "{}", e.len());
        assert_eq!(e[0], "FAIL 0");
        assert_eq!(e.last().unwrap(), "line 9999");
        assert!(e
            .iter()
            .any(|l| l.contains("more lines that name a failure")));
        assert!(e.iter().any(|l| l.starts_with("... the last ")));
    }

    #[test]
    fn a_huge_line_keeps_a_bounded_prefix() {
        use std::io::Read;
        let mut r = std::io::BufReader::new(std::io::repeat(b'x').take(50 * 1024 * 1024));
        let mut buf = Vec::new();
        assert!(read_line_bounded(&mut r, &mut buf, LINE_KEEP).unwrap());
        assert_eq!(buf.len(), LINE_KEEP);
        assert!(!read_line_bounded(&mut r, &mut buf, LINE_KEEP).unwrap());
        let s = Scan::of_reader(
            std::io::BufReader::new(std::io::repeat(b'y').take(5 * 1024 * 1024)),
            &m(),
        );
        let e = s.failure(60);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].chars().count(), 200);
    }

    #[test]
    fn lines_after_a_cut_line_are_read_whole() {
        let long = "z".repeat(5000);
        let s = Scan::of_text(&format!("{long}\nnext\n"), &m());
        assert_eq!(s.failure(60)[1], "next");
    }

    #[test]
    fn control_bytes_and_ansi_are_cleaned() {
        assert_eq!(
            clean("\u{1b}[31mred\u{1b}[0m \u{1}x\ty"),
            "red \u{fffd}x\ty"
        );
        assert_eq!(one_line("a\nb\u{1b}[2K", 10), "a\u{fffd}b");
        assert_eq!(clean("\u{1b}(Bx\u{1b})0y"), "xy");
        let ctl = format!("error {}", "\u{1}".repeat(190));
        let s = Scan::of_text(&format!("{ctl}\n"), &m());
        let line = &s.failure(60)[0];
        assert!(serde_json::to_string(line).unwrap().len() < 700);
    }

    #[test]
    fn the_budget_charges_the_json_size() {
        let lines = vec!["\"".repeat(100)];
        assert!(Budget::cost(&lines) >= PREFIX.len() + 202);
    }

    #[test]
    fn long_lines_are_cut() {
        let long = "x".repeat(500);
        let s = Scan::of_text(&format!("{long}\n"), &m());
        let e = s.failure(60);
        assert_eq!(e[0].chars().count(), 200);
        assert!(e[0].ends_with('…'));
    }

    #[test]
    fn the_budget_shortens_then_refers_to_the_log() {
        let s = Scan::of_text(&numbered(1000, 3), &m());
        let e = Budget::new(400).failure(&s, "c");
        assert!(Budget::cost(&e) <= 400);
        assert!(e.len() > 1);
        let mut b = Budget::new(10);
        assert_eq!(b.failure(&s, "c"), vec!["... more: vouch log c"]);
        assert_eq!(b.failure(&s, "c"), vec!["... more: vouch log c"]);
    }
}
