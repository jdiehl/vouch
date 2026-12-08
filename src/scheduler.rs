//! The scheduler: decides which check starts when. It knows nothing about
//! processes; the executor is a closure that runs one entry and returns its
//! outcome.
//!
//! The entries given are the ones selected in this run, in declaration order.
//! Dependencies are indices into that list, resolved by the caller (see
//! `resolve_refs`): the scheduler never looks names up and never drops a
//! reference silently.

use crate::config::{Check, Jobs};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Flaky,
    Findings,
    Fail,
    Timeout,
    Discarded,
    NotRun,
    Killed,
    Covered,
    Cached,
}

impl Outcome {
    /// The name used in the record, the events and the text output.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Flaky => "flaky",
            Outcome::Findings => "findings",
            Outcome::Fail => "fail",
            Outcome::Timeout => "timeout",
            Outcome::Discarded => "discarded",
            Outcome::NotRun => "not_run",
            Outcome::Killed => "killed",
            Outcome::Covered => "covered",
            Outcome::Cached => "cached",
        }
    }

    /// A predecessor with this outcome makes its `after` dependents `not_run`.
    /// `findings` does not.
    pub fn blocks_dependents(self) -> bool {
        matches!(
            self,
            Outcome::Fail
                | Outcome::Timeout
                | Outcome::Discarded
                | Outcome::Killed
                | Outcome::NotRun
        )
    }

    /// An outcome that triggers `fail_fast`.
    pub fn is_failure(self) -> bool {
        matches!(self, Outcome::Fail | Outcome::Timeout | Outcome::Discarded)
    }
}

/// One selected check. `after` and `not_with` are indices into the list of
/// entries given to the scheduler.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub after: Vec<usize>,
    pub not_with: Vec<usize>,
    pub exclusive: bool,
    pub weight: u32,
}

impl Entry {
    /// The scheduling keys of `c`; the caller resolved the references.
    pub fn from_check(c: &Check, after: Vec<usize>, not_with: Vec<usize>) -> Entry {
        Entry {
            name: c.name.clone(),
            after,
            not_with,
            exclusive: c.exclusive,
            weight: c.weight,
        }
    }
}

/// What a name in `after` or `not_with` stands for, as the caller sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// A selected entry (for a check covered by a selected one: the covering
    /// entry).
    Selected(usize),
    /// A known check that is not selected in this run (cached, manual not
    /// named): it does not wait and does not conflict.
    NotSelected,
    /// Not a check at all.
    Unknown,
}

/// Resolve names to indices with the caller's resolver. `NotSelected` names
/// are left out on purpose; an `Unknown` name is an error.
pub fn resolve_refs<R>(names: &[String], resolve: R) -> Result<Vec<usize>, String>
where
    R: Fn(&str) -> Resolved,
{
    let mut out = Vec::new();
    for n in names {
        match resolve(n) {
            Resolved::Selected(i) => out.push(i),
            Resolved::NotSelected => {}
            Resolved::Unknown => return Err(format!("unknown name {n}")),
        }
    }
    Ok(out)
}

/// The number of slots: an integer, or `auto` = available CPU cores.
pub fn resolve_jobs(jobs: &Jobs) -> usize {
    match jobs {
        Jobs::Count(n) => usize::try_from(*n).unwrap_or(usize::MAX).max(1),
        Jobs::Name(_) => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    }
}

#[derive(Debug, Clone)]
pub struct Report {
    pub name: String,
    pub outcome: Outcome,
    /// Set for `not_run` behind a predecessor: `after <name> failed`.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Running,
    Done(Outcome),
}

/// The scheduling state machine. Time-free: callers `poll` for entries to
/// start and report each `finish`.
pub struct Scheduler {
    entries: Vec<Entry>,
    conflicts: Vec<Vec<usize>>,
    state: Vec<State>,
    notes: Vec<Option<String>>,
    jobs: usize,
    fail_fast: bool,
    stopped: bool,
}

impl Scheduler {
    /// Panics if an index in `after` or `not_with` is out of range.
    pub fn new(entries: Vec<Entry>, jobs: usize, fail_fast: bool) -> Scheduler {
        let n = entries.len();
        let mut conflicts: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, e) in entries.iter().enumerate() {
            assert!(e.after.iter().all(|&j| j < n), "after index out of range");
            for &j in &e.not_with {
                assert!(j < n, "not_with index out of range");
                if j == i {
                    continue;
                }
                // A link in either direction holds both ways.
                if !conflicts[i].contains(&j) {
                    conflicts[i].push(j);
                }
                if !conflicts[j].contains(&i) {
                    conflicts[j].push(i);
                }
            }
        }
        Scheduler {
            entries,
            conflicts,
            state: vec![State::Waiting; n],
            notes: vec![None; n],
            jobs: jobs.max(1),
            fail_fast,
            stopped: false,
        }
    }

    /// Entries that may start now, in declaration order. Marks them running.
    /// Also settles entries that can no longer run (`not_run`).
    pub fn poll(&mut self) -> Vec<usize> {
        self.settle();
        let mut started = Vec::new();
        if self.stopped {
            return started;
        }
        for i in 0..self.entries.len() {
            if self.state[i] == State::Waiting && self.ready(i) && self.fits(i) {
                self.state[i] = State::Running;
                started.push(i);
            }
        }
        started
    }

    /// Report the outcome of a running entry.
    pub fn finish(&mut self, i: usize, outcome: Outcome) {
        self.state[i] = State::Done(outcome);
        if self.fail_fast && outcome.is_failure() {
            self.stopped = true;
        }
    }

    /// Stop starting entries (external cancel). Unstarted entries become
    /// `not_run` once nothing runs any more.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// `fail_fast` fired or `stop` was called: the caller cancels the running
    /// entries.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn running(&self) -> Vec<usize> {
        (0..self.state.len())
            .filter(|&i| self.state[i] == State::Running)
            .collect()
    }

    pub fn is_done(&self) -> bool {
        self.state.iter().all(|s| matches!(s, State::Done(_)))
    }

    /// Nothing runs and entries still wait although nothing could start: only
    /// possible with an `after` cycle, which the config rejects. Gives up on
    /// them as `not_run` so a caller never hangs.
    pub fn abandon_waiting(&mut self) {
        for i in 0..self.state.len() {
            if self.state[i] == State::Waiting {
                self.state[i] = State::Done(Outcome::NotRun);
            }
        }
    }

    pub fn reports(&self) -> Vec<Report> {
        self.entries
            .iter()
            .enumerate()
            .map(|(i, e)| Report {
                name: e.name.clone(),
                outcome: match self.state[i] {
                    State::Done(o) => o,
                    _ => Outcome::NotRun,
                },
                note: self.notes[i].clone(),
            })
            .collect()
    }

    fn settle(&mut self) {
        // Declaration order need not be topological: repeat until stable.
        loop {
            let mut changed = false;
            for i in 0..self.state.len() {
                if self.state[i] != State::Waiting {
                    continue;
                }
                let blocker = self.entries[i]
                    .after
                    .iter()
                    .find(|&&d| match self.state[d] {
                        State::Done(o) => o.blocks_dependents(),
                        _ => false,
                    });
                if let Some(&d) = blocker {
                    self.mark_not_run(i, Some(d));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if self.stopped && self.running().is_empty() {
            // Everything still waiting ends `not_run`. One that waits behind
            // another waiting entry (which ends `not_run` too) gets the note.
            let marks: Vec<(usize, Option<usize>)> = (0..self.state.len())
                .filter(|&i| self.state[i] == State::Waiting)
                .map(|i| {
                    let b = self.entries[i]
                        .after
                        .iter()
                        .copied()
                        .find(|&d| match self.state[d] {
                            State::Done(o) => o.blocks_dependents(),
                            State::Waiting => true,
                            State::Running => false,
                        });
                    (i, b)
                })
                .collect();
            for (i, b) in marks {
                self.mark_not_run(i, b);
            }
        }
    }

    fn mark_not_run(&mut self, i: usize, because: Option<usize>) {
        self.state[i] = State::Done(Outcome::NotRun);
        self.notes[i] = because.map(|d| format!("after {} failed", self.entries[d].name));
    }

    fn ready(&self, i: usize) -> bool {
        self.entries[i]
            .after
            .iter()
            .all(|&d| matches!(self.state[d], State::Done(_)))
    }

    fn slots(&self, i: usize) -> usize {
        (self.entries[i].weight.max(1) as usize).min(self.jobs)
    }

    fn fits(&self, i: usize) -> bool {
        let running = self.running();
        if self.entries[i].exclusive {
            return running.is_empty();
        }
        if running.iter().any(|&r| self.entries[r].exclusive) {
            return false;
        }
        let used: usize = running.iter().map(|&r| self.slots(r)).sum();
        if used + self.slots(i) > self.jobs {
            return false;
        }
        !running.iter().any(|r| self.conflicts[i].contains(r))
    }
}

/// Run all entries on threads and return their reports in declaration order.
///
/// `cancel` is owned by the caller (the signal handler sets it). Once it is
/// set, or once `fail_fast` fires, nothing new starts, the running entries
/// are told to stop through the flag passed to `exec`, and unstarted entries
/// end `not_run`. The driver checks `cancel` at least every 50 ms.
///
/// Contract of `exec(entry, stop)`: it runs the entry and returns its
/// outcome. When `stop` turns true it kills the entry's process group and
/// returns `Killed`. It must have killed that group before it returns, also
/// when it panics (use a drop guard); a panic is reported as `fail`.
pub fn run<F>(
    entries: Vec<Entry>,
    jobs: usize,
    fail_fast: bool,
    cancel: &AtomicBool,
    exec: F,
) -> Vec<Report>
where
    F: Fn(&Entry, &AtomicBool) -> Outcome + Sync,
{
    let mut sched = Scheduler::new(entries.clone(), jobs, fail_fast);
    let stop = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel::<(usize, Outcome)>();
    std::thread::scope(|scope| {
        let mut running = 0usize;
        loop {
            if cancel.load(Ordering::SeqCst) {
                sched.stop();
            }
            if sched.is_stopped() {
                stop.store(true, Ordering::SeqCst);
            }
            for i in sched.poll() {
                running += 1;
                let tx = tx.clone();
                let entry = &entries[i];
                let (exec, stop) = (&exec, &stop);
                scope.spawn(move || {
                    let o = catch_unwind(AssertUnwindSafe(|| exec(entry, stop)))
                        .unwrap_or(Outcome::Fail);
                    let _ = tx.send((i, o));
                });
            }
            if running == 0 {
                sched.abandon_waiting();
                break;
            }
            // A timeout just goes round again to look at `cancel`.
            if let Ok((i, o)) = rx.recv_timeout(Duration::from_millis(50)) {
                running -= 1;
                sched.finish(i, o);
            }
        }
    });
    sched.reports()
}

#[cfg(test)]
mod tests {
    use super::Outcome::*;
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    use std::time::Instant;

    fn e(name: &str) -> Entry {
        Entry {
            name: name.into(),
            after: vec![],
            not_with: vec![],
            exclusive: false,
            weight: 1,
        }
    }
    fn after(mut x: Entry, a: &[usize]) -> Entry {
        x.after = a.to_vec();
        x
    }
    fn not_with(mut x: Entry, a: &[usize]) -> Entry {
        x.not_with = a.to_vec();
        x
    }
    fn weight(mut x: Entry, w: u32) -> Entry {
        x.weight = w;
        x
    }
    fn excl(mut x: Entry) -> Entry {
        x.exclusive = true;
        x
    }

    /// Simulated clock. `spec[i]` = (duration, outcome). Returns reports and
    /// (start, end) per entry (None if never started). Running entries are
    /// killed at the moment the scheduler stops.
    fn simulate(
        entries: Vec<Entry>,
        jobs: usize,
        fail_fast: bool,
        spec: &[(u64, Outcome)],
    ) -> (Vec<Report>, Vec<Option<(u64, u64)>>) {
        let mut s = Scheduler::new(entries.clone(), jobs, fail_fast);
        let mut times: Vec<Option<(u64, u64)>> = vec![None; entries.len()];
        let mut running: Vec<(u64, usize)> = vec![]; // (end, index)
        let mut now = 0;
        loop {
            for i in s.poll() {
                times[i] = Some((now, now + spec[i].0));
                running.push((now + spec[i].0, i));
            }
            if running.is_empty() {
                s.abandon_waiting();
                break;
            }
            running.sort();
            let (end, i) = running.remove(0);
            now = end;
            s.finish(i, spec[i].1);
            if s.is_stopped() {
                for (_, k) in running.drain(..) {
                    times[k].as_mut().unwrap().1 = now;
                    s.finish(k, Killed);
                }
            }
        }
        (s.reports(), times)
    }

    fn outcomes(r: &[Report]) -> Vec<Outcome> {
        r.iter().map(|x| x.outcome).collect()
    }
    fn overlap(a: (u64, u64), b: (u64, u64)) -> bool {
        a.0 < b.1 && b.0 < a.1
    }

    #[test]
    fn jobs_limits_parallelism() {
        let es = vec![e("a"), e("b"), e("c")];
        let (_, t) = simulate(es, 2, false, &[(10, Pass); 3]);
        assert_eq!(t[0], Some((0, 10)));
        assert_eq!(t[1], Some((0, 10)));
        assert_eq!(t[2], Some((10, 20)));
    }

    #[test]
    fn weight_counts_and_is_capped_at_jobs() {
        let es = vec![weight(e("a"), 2), e("b"), weight(e("c"), 9)];
        let (r, t) = simulate(es, 3, false, &[(10, Pass); 3]);
        // a (2) + b (1) fill 3 slots; c is capped to 3 and waits for both.
        assert_eq!(t[0].unwrap().0, 0);
        assert_eq!(t[1].unwrap().0, 0);
        assert_eq!(t[2].unwrap().0, 10);
        assert_eq!(outcomes(&r), vec![Pass; 3]);
    }

    #[test]
    fn weight_above_jobs_runs_alone_with_jobs_one() {
        let es = vec![weight(e("a"), 5), e("b")];
        let (_, t) = simulate(es, 1, false, &[(10, Pass); 2]);
        assert_eq!(t[0], Some((0, 10)));
        assert_eq!(t[1], Some((10, 20)));
    }

    #[test]
    fn blocked_entry_does_not_hold_up_later_ones() {
        // b (weight 2) cannot start next to a; c (weight 1) goes ahead.
        let es = vec![e("a"), weight(e("b"), 2), e("c")];
        let (_, t) = simulate(es, 2, false, &[(10, Pass); 3]);
        assert_eq!(t[2].unwrap().0, 0);
        assert_eq!(t[1].unwrap().0, 10);
    }

    #[test]
    fn not_with_declared_by_the_later_entry_holds() {
        let es = vec![e("a"), not_with(e("b"), &[0]), e("c")];
        let (_, t) = simulate(es, 8, false, &[(10, Pass); 3]);
        assert!(!overlap(t[0].unwrap(), t[1].unwrap()));
        assert_eq!(t[2].unwrap().0, 0);
        assert_eq!(t[1].unwrap().0, 10);
    }

    #[test]
    fn not_with_declared_by_the_earlier_entry_holds() {
        // a starts first and names b; b must still wait (the reverse edge).
        let es = vec![not_with(e("a"), &[1]), e("b")];
        let (_, t) = simulate(es, 8, false, &[(10, Pass); 2]);
        assert_eq!(t[0], Some((0, 10)));
        assert_eq!(t[1], Some((10, 20)));
    }

    #[test]
    fn exclusive_runs_alone() {
        let es = vec![e("a"), excl(e("x")), e("b"), e("c")];
        let (_, t) = simulate(es, 8, false, &[(10, Pass); 4]);
        // a, b and c start (x cannot), x waits for them, then runs alone.
        let x = t[1].unwrap();
        for i in [0, 2, 3] {
            assert!(!overlap(x, t[i].unwrap()), "x overlaps {i}");
        }
        assert_eq!(x, (10, 20));
    }

    #[test]
    fn after_orders() {
        let es = vec![after(e("a"), &[1]), e("b"), after(e("c"), &[0])];
        let (r, t) = simulate(es, 8, false, &[(10, Pass); 3]);
        assert_eq!(t[1], Some((0, 10)));
        assert_eq!(t[0], Some((10, 20)));
        assert_eq!(t[2], Some((20, 30)));
        assert_eq!(outcomes(&r), vec![Pass; 3]);
    }

    #[test]
    fn resolve_refs_separates_unselected_from_unknown() {
        let r = |n: &str| match n {
            "a" => Resolved::Selected(3),
            "cached" => Resolved::NotSelected,
            _ => Resolved::Unknown,
        };
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(resolve_refs(&names(&["a", "cached"]), r), Ok(vec![3]));
        assert_eq!(
            resolve_refs(&names(&["a", "nope"]), r),
            Err("unknown name nope".to_string())
        );
    }

    #[test]
    fn failed_predecessor_makes_dependents_not_run_transitively() {
        for bad in [Fail, Timeout, Discarded, Killed, NotRun] {
            let es = vec![after(e("a"), &[1]), e("b"), after(e("c"), &[0]), e("d")];
            let (r, t) = simulate(es, 8, false, &[(1, Pass), (1, bad), (1, Pass), (1, Pass)]);
            assert_eq!(outcomes(&r), vec![NotRun, bad, NotRun, Pass], "{bad:?}");
            assert_eq!(r[0].note.as_deref(), Some("after b failed"));
            assert_eq!(r[2].note.as_deref(), Some("after a failed"));
            assert!(t[0].is_none() && t[2].is_none());
        }
    }

    #[test]
    fn findings_and_flaky_do_not_block() {
        for ok in [Findings, Flaky, Pass] {
            let es = vec![after(e("a"), &[1]), e("b")];
            let (r, _) = simulate(es, 8, false, &[(1, Pass), (1, ok)]);
            assert_eq!(outcomes(&r), vec![Pass, ok]);
        }
    }

    #[test]
    fn independent_checks_continue_after_a_failure() {
        let es = vec![e("a"), e("b"), e("c")];
        let (r, _) = simulate(es, 1, false, &[(1, Fail), (1, Pass), (1, Pass)]);
        assert_eq!(outcomes(&r), vec![Fail, Pass, Pass]);
    }

    #[test]
    fn fail_fast_kills_running_and_skips_unstarted() {
        for bad in [Fail, Timeout, Discarded] {
            let es = vec![e("a"), e("b"), e("c")];
            let (r, t) = simulate(es, 2, true, &[(5, bad), (50, Pass), (1, Pass)]);
            assert_eq!(outcomes(&r), vec![bad, Killed, NotRun], "{bad:?}");
            assert_eq!(t[1], Some((0, 5)));
            assert!(t[2].is_none());
            assert_eq!(r[2].note, None);
        }
    }

    #[test]
    fn fail_fast_ignores_findings() {
        let es = vec![e("a"), e("b")];
        let (r, _) = simulate(es, 1, true, &[(1, Findings), (1, Pass)]);
        assert_eq!(outcomes(&r), vec![Findings, Pass]);
    }

    #[test]
    fn after_stop_notes_follow_blocking_predecessors_only() {
        // jobs 2: x (long) and a (fails at 5) run. x is killed. b waits for a,
        // c for x, e for d; d depends on nothing and never starts.
        let es = vec![
            e("x"),
            e("a"),
            after(e("b"), &[1]),
            after(e("c"), &[0]),
            e("d"),
            after(e("e"), &[4]),
        ];
        let spec = [
            (50, Pass),
            (5, Fail),
            (1, Pass),
            (1, Pass),
            (1, Pass),
            (1, Pass),
        ];
        let (r, _) = simulate(es, 2, true, &spec);
        assert_eq!(
            outcomes(&r),
            vec![Killed, Fail, NotRun, NotRun, NotRun, NotRun]
        );
        assert_eq!(r[2].note.as_deref(), Some("after a failed"));
        assert_eq!(r[3].note.as_deref(), Some("after x failed"));
        assert_eq!(r[4].note, None);
        assert_eq!(r[5].note.as_deref(), Some("after d failed"));
    }

    #[test]
    fn start_order_is_declaration_order() {
        let es = vec![e("a"), e("b"), e("c"), e("d")];
        let mut s = Scheduler::new(es, 3, false);
        assert_eq!(s.poll(), vec![0, 1, 2]);
        s.finish(1, Pass);
        assert_eq!(s.poll(), vec![3]);
    }

    #[test]
    fn after_cycle_gives_up_instead_of_hanging() {
        let es = vec![after(e("a"), &[1]), after(e("b"), &[0])];
        let (r, _) = simulate(es, 8, false, &[(1, Pass); 2]);
        assert_eq!(outcomes(&r), vec![NotRun, NotRun]);
    }

    #[test]
    fn declaration_order_need_not_be_topological() {
        let es = vec![after(e("a"), &[1]), e("b")];
        let (_, t) = simulate(es, 8, false, &[(3, Pass), (4, Pass)]);
        assert_eq!(t[0], Some((4, 7)));
    }

    #[test]
    fn resolve_jobs_values() {
        assert_eq!(resolve_jobs(&Jobs::Count(8)), 8);
        assert!(resolve_jobs(&Jobs::Name("auto".into())) >= 1);
    }

    /// Mixed graph with jobs = 8: invariants hold for every pair.
    #[test]
    fn simulated_invariants_with_eight_jobs() {
        // 0 fmt, 1 lint, 2 go-test, 3 ts-test, 4 e2e, 5 build, 6 heavy, 7 bench
        let es = vec![
            e("fmt"),
            after(e("lint"), &[0]),
            after(not_with(e("go-test"), &[3]), &[0]),
            e("ts-test"),
            not_with(e("e2e"), &[2, 3]),
            after(e("build"), &[1, 2]),
            weight(e("heavy"), 4),
            excl(e("bench")),
        ];
        let spec: Vec<(u64, Outcome)> = (0..es.len()).map(|i| (3 + 2 * i as u64, Pass)).collect();
        let (r, t) = simulate(es.clone(), 8, false, &spec);
        assert_eq!(outcomes(&r), vec![Pass; es.len()]);
        let t: Vec<(u64, u64)> = t.into_iter().map(|x| x.unwrap()).collect();
        for (i, a) in es.iter().enumerate() {
            for &j in &a.after {
                assert!(t[i].0 >= t[j].1, "{} before {} ended", a.name, es[j].name);
            }
            for (j, b) in es.iter().enumerate() {
                if i == j {
                    continue;
                }
                let linked = a.not_with.contains(&j) || b.not_with.contains(&i);
                if linked || a.exclusive || b.exclusive {
                    assert!(!overlap(t[i], t[j]), "{} overlaps {}", a.name, b.name);
                }
            }
        }
    }

    /// The threaded driver with real sleeps; start and end are taken inside
    /// the job, so any overlap the scheduler allowed would show.
    #[test]
    fn threaded_driver_respects_not_with_and_after() {
        // 0 a, 1 b, 2 c, 3 d, 4 e, 5 f
        let es = vec![
            e("a"),
            not_with(e("b"), &[0]),
            after(e("c"), &[0]),
            not_with(e("d"), &[2]),
            after(e("e"), &[1, 3]),
            e("f"),
        ];
        let log: Mutex<HashMap<String, (Instant, Instant)>> = Mutex::new(HashMap::new());
        let cancel = AtomicBool::new(false);
        let reports = run(es.clone(), 8, false, &cancel, |en, _| {
            let s = Instant::now();
            std::thread::sleep(Duration::from_millis(30));
            log.lock()
                .unwrap()
                .insert(en.name.clone(), (s, Instant::now()));
            Pass
        });
        assert!(reports.iter().all(|r| r.outcome == Pass));
        let log = log.into_inner().unwrap();
        let ov = |x: &str, y: &str| log[x].0 < log[y].1 && log[y].0 < log[x].1;
        assert!(!ov("a", "b"));
        assert!(!ov("c", "d"));
        assert!(log["c"].0 >= log["a"].1);
        assert!(log["e"].0 >= log["b"].1 && log["e"].0 >= log["d"].1);
    }

    #[test]
    fn threaded_driver_fail_fast_cancels_running() {
        let es = vec![e("a"), e("b"), e("c")];
        let cancel = AtomicBool::new(false);
        let reports = run(es, 2, true, &cancel, |en, stop| {
            if en.name == "a" {
                std::thread::sleep(Duration::from_millis(20));
                return Fail;
            }
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Killed
        });
        assert_eq!(outcomes(&reports), vec![Fail, Killed, NotRun]);
    }

    #[test]
    fn external_cancel_kills_running_and_skips_waiting() {
        // jobs 2: a and b run until told to stop; c and d wait behind them.
        let es = vec![e("a"), e("b"), e("c"), after(e("d"), &[0])];
        let cancel = AtomicBool::new(false);
        let started = AtomicUsize::new(0);
        let reports = std::thread::scope(|s| {
            s.spawn(|| {
                while started.load(Ordering::SeqCst) < 2 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                cancel.store(true, Ordering::SeqCst);
            });
            run(es, 2, false, &cancel, |en, stop| {
                started.fetch_add(1, Ordering::SeqCst);
                if en.name == "c" || en.name == "d" {
                    return Pass;
                }
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Killed
            })
        });
        assert_eq!(outcomes(&reports), vec![Killed, Killed, NotRun, NotRun]);
        assert_eq!(reports[3].note.as_deref(), Some("after a failed"));
        assert_eq!(started.load(Ordering::SeqCst), 2, "nothing started after");
    }

    #[test]
    fn threaded_driver_panic_counts_as_fail() {
        let cancel = AtomicBool::new(false);
        let reports = run(vec![e("a")], 1, false, &cancel, |_, _| panic!("boom"));
        assert_eq!(outcomes(&reports), vec![Fail]);
    }
}
