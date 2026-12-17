//! Run a shell command in its own process group with a timeout.

use crate::repo::{clear_all_git_env, clear_git_env};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Time between SIGTERM and SIGKILL of a timed-out group.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
/// How long to wait for the pipes to close once the group is dead.
const PIPE_DRAIN: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Exit(i32),
    /// Killed by this signal.
    Signal(i32),
    Timeout,
}

#[derive(Debug)]
pub struct Output {
    pub status: Status,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// `sh -c script` in `cwd`: stdin is `/dev/null`, the git environment is
/// cleared, the group is killed when the leader ends, so no background
/// process outlives the call. With `merge_stderr`, stderr joins stdout.
pub fn run_sh(
    script: &str,
    cwd: &Path,
    timeout: Duration,
    merge_stderr: bool,
) -> Result<Output, String> {
    run_sh_in(&LIVE, script, cwd, timeout, merge_stderr, None)
}

/// Like [`run_sh`] with stderr merged, but keeps at most about `cap` bytes of
/// output: the first and the last half, with a gap between them.
pub fn run_sh_capped(
    script: &str,
    cwd: &Path,
    timeout: Duration,
    cap: usize,
) -> Result<Output, String> {
    run_sh_in(&LIVE, script, cwd, timeout, true, Some(cap))
}

/// The process groups of the commands that are running now.
/// Once the registry was told to terminate or kill, a group that is added
/// later gets the same signal at once: a command that starts in the moment of
/// a Ctrl-C does not outlive it.
pub struct Registry(Mutex<Vec<libc::pid_t>>, AtomicU8);

static LIVE: Registry = Registry::new();

impl Registry {
    const fn new() -> Registry {
        Registry(Mutex::new(Vec::new()), AtomicU8::new(0))
    }

    fn add(&self, pgid: libc::pid_t) {
        if let Ok(mut s) = self.0.lock() {
            s.push(pgid);
            match self.1.load(Ordering::SeqCst) {
                0 => {}
                1 => signal_group(pgid, libc::SIGTERM),
                _ => signal_group(pgid, libc::SIGKILL),
            }
        }
    }

    fn remove(&self, pgid: libc::pid_t) {
        if let Ok(mut s) = self.0.lock() {
            s.retain(|p| *p != pgid);
        }
    }

    /// SIGTERM to every live group.
    pub fn terminate_all(&self) {
        if let Ok(s) = self.0.lock() {
            self.1.store(1, Ordering::SeqCst);
            for pgid in s.iter() {
                signal_group(*pgid, libc::SIGTERM);
            }
        }
    }

    /// SIGKILL to every live group.
    pub fn kill_all(&self) {
        if let Ok(s) = self.0.lock() {
            self.1.store(2, Ordering::SeqCst);
            for pgid in s.iter() {
                signal_group(*pgid, libc::SIGKILL);
            }
        }
    }
}

/// SIGTERM to every group of a command that `run_sh` is running (for Ctrl-C;
/// the caller waits the grace period and calls `kill_all`).
pub fn terminate_all() {
    LIVE.terminate_all();
}

/// SIGKILL to every group of a command that `run_sh` is running.
pub fn kill_all() {
    LIVE.kill_all();
}

/// Like [`run_sh`] for a command that runs in an export (a repository of its
/// own): every variable that begins with `GIT_` is removed, so git in the
/// command finds the export and no other repository.
pub fn run_sh_export(script: &str, cwd: &Path, timeout: Duration) -> Result<Output, String> {
    run_sh_with(&LIVE, script, cwd, timeout, false, None, true)
}

fn run_sh_in(
    registry: &Registry,
    script: &str,
    cwd: &Path,
    timeout: Duration,
    merge_stderr: bool,
    cap: Option<usize>,
) -> Result<Output, String> {
    run_sh_with(registry, script, cwd, timeout, merge_stderr, cap, false)
}

fn run_sh_with(
    registry: &Registry,
    script: &str,
    cwd: &Path,
    timeout: Duration,
    merge_stderr: bool,
    cap: Option<usize>,
    all_git: bool,
) -> Result<Output, String> {
    let script = if merge_stderr {
        format!("exec 2>&1\n{script}")
    } else {
        script.to_string()
    };
    let mut cmd = Command::new("sh");
    if all_git {
        clear_all_git_env(&mut cmd);
    } else {
        clear_git_env(&mut cmd);
    }
    cmd.arg("-c")
        .arg(&script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("cannot run sh: {e}"))?;
    let pgid = child.id() as libc::pid_t;
    registry.add(pgid);
    let out = child.stdout.take().map(|p| Capture::start(p, cap));
    let err = child.stderr.take().map(|p| Capture::start(p, cap));

    let status = wait_leader(&mut child, pgid, timeout, None);
    registry.remove(pgid);
    let (status, _) = status?;
    // The leader is gone; nothing it started may stay.
    signal_group(pgid, libc::SIGKILL);
    Ok(Output {
        status,
        stdout: out.map(Capture::finish).unwrap_or_default(),
        stderr: err.map(Capture::finish).unwrap_or_default(),
    })
}

fn signal_group(pgid: libc::pid_t, sig: libc::c_int) {
    // SAFETY: killpg only sends a signal; an error (the group is gone) is fine.
    unsafe {
        libc::killpg(pgid, sig);
    }
}

/// Kills the group when dropped, also when the caller unwinds, and takes it
/// off the registry.
struct GroupGuard {
    pgid: libc::pid_t,
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        LIVE.remove(self.pgid);
        signal_group(self.pgid, libc::SIGKILL);
    }
}

/// `sh -c script` in `cwd` with stdin `/dev/null` and stdout and stderr both
/// written to `log` (the caller's environment, minus git's redirections).
/// Returns how it ended and whether `stop` made it end: once `stop` is true
/// the group gets SIGTERM, SIGKILL after [`KILL_GRACE`]. The group is dead
/// when this returns, also when the caller unwinds. In an export
/// (`in_export`) every variable that begins with `GIT_` is removed.
pub fn run_logged(
    script: &str,
    cwd: &Path,
    log: std::fs::File,
    timeout: Duration,
    stop: &AtomicBool,
    in_export: bool,
) -> Result<(Status, bool), String> {
    let log2 = log
        .try_clone()
        .map_err(|e| format!("cannot use the log file: {e}"))?;
    let mut cmd = Command::new("sh");
    if in_export {
        clear_all_git_env(&mut cmd);
    } else {
        clear_git_env(&mut cmd);
    }
    cmd.arg("-c")
        .arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("cannot run sh: {e}"))?;
    let pgid = child.id() as libc::pid_t;
    LIVE.add(pgid);
    let _guard = GroupGuard { pgid };
    wait_leader(&mut child, pgid, timeout, Some(stop))
}

fn wait_leader(
    child: &mut Child,
    pgid: libc::pid_t,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> Result<(Status, bool), String> {
    let start = Instant::now();
    let mut term_at: Option<Instant> = None;
    let mut stopped = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let status = if term_at.is_some() && !stopped {
                    Status::Timeout
                } else if let Some(c) = st.code() {
                    Status::Exit(c)
                } else {
                    Status::Signal(st.signal().unwrap_or(0))
                };
                return Ok((status, stopped));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for sh: {e}")),
        }
        if term_at.is_none() && stop.is_some_and(|s| s.load(Ordering::SeqCst)) {
            signal_group(pgid, libc::SIGTERM);
            term_at = Some(Instant::now());
            stopped = true;
        }
        match term_at {
            None if start.elapsed() > timeout => {
                signal_group(pgid, libc::SIGTERM);
                term_at = Some(Instant::now());
            }
            Some(t) if t.elapsed() > KILL_GRACE => {
                signal_group(pgid, libc::SIGKILL);
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Collects a pipe on a thread; `finish` does not wait for a pipe that a
/// process outside the group keeps open.
struct Capture {
    buf: Arc<Mutex<Buf>>,
    done: std::sync::mpsc::Receiver<()>,
}

/// What a pipe delivered. With a cap, `head` keeps the first half of it and
/// `tail` the last half; what lies between is dropped.
#[derive(Default)]
struct Buf {
    cap: Option<usize>,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

impl Buf {
    fn push(&mut self, mut data: &[u8]) {
        let Some(cap) = self.cap else {
            self.head.extend_from_slice(data);
            return;
        };
        let half = cap / 2;
        if self.head.len() < half {
            let n = (half - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        self.tail.extend(data);
        while self.tail.len() > half {
            self.tail.pop_front();
            self.dropped += 1;
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        let mut v = self.head;
        if self.dropped > 0 {
            v.extend_from_slice(format!("\n... {} bytes not kept\n", self.dropped).as_bytes());
        }
        v.extend(self.tail);
        v
    }
}

impl Capture {
    fn start<R: Read + Send + 'static>(mut pipe: R, cap: Option<usize>) -> Capture {
        let buf = Arc::new(Mutex::new(Buf {
            cap,
            ..Buf::default()
        }));
        let (tx, done) = std::sync::mpsc::channel();
        let b = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut v) = b.lock() {
                    v.push(&chunk[..n]);
                }
            }
            let _ = tx.send(());
        });
        Capture { buf, done }
    }

    fn finish(self) -> Vec<u8> {
        let _ = self.done.recv_timeout(PIPE_DRAIN);
        self.buf
            .lock()
            .map(|mut v| std::mem::take(&mut *v).into_bytes())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(script: &str, timeout: Duration) -> Output {
        run_sh(script, Path::new("."), timeout, false).unwrap()
    }

    #[test]
    fn captures_output_and_status() {
        let o = run("echo out; echo err >&2; exit 3", Duration::from_secs(10));
        assert_eq!(o.status, Status::Exit(3));
        assert_eq!(o.stdout, b"out\n");
        assert_eq!(o.stderr, b"err\n");
        let m = run_sh(
            "echo out; echo err >&2",
            Path::new("."),
            Duration::from_secs(10),
            true,
        )
        .unwrap();
        assert_eq!(m.stdout, b"out\nerr\n");
        let s = run("kill -9 $$", Duration::from_secs(10));
        assert_eq!(s.status, Status::Signal(9));
    }

    #[test]
    fn capped_output_keeps_head_and_tail() {
        let o = run_sh_capped(
            "i=0; while [ $i -lt 20000 ]; do echo line$i; i=$((i+1)); done",
            Path::new("."),
            Duration::from_secs(30),
            1000,
        )
        .unwrap();
        let text = String::from_utf8(o.stdout).unwrap();
        assert!(text.len() <= 1040, "{}", text.len());
        assert!(text.starts_with("line0\n"));
        let total: usize = (0..20000).map(|i| format!("line{i}\n").len()).sum();
        let kept = text.len() - text.lines().find(|l| l.starts_with("... ")).unwrap().len() - 2;
        let n: usize = text
            .lines()
            .find_map(|l| l.strip_prefix("... ")?.strip_suffix(" bytes not kept"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(n + kept, total);
        assert!(text.ends_with("line19999\n"));
    }

    #[test]
    fn background_process_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let t = Instant::now();
        let script = format!("sleep 900 & echo $! > {}; echo 1", pidfile.display());
        let o = run(&script, Duration::from_secs(30));
        assert_eq!(o.status, Status::Exit(0));
        assert_eq!(o.stdout, b"1\n");
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        // The background process is dead once run_sh has returned.
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_dead(pid);
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// A killed child can stay a zombie for a moment until init reaps it.
    fn wait_dead(pid: i32) {
        let start = Instant::now();
        while alive(pid) && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "background process still running");
    }

    #[test]
    fn terminate_all_kills_registered_groups() {
        static REG: Registry = Registry::new();
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 900 & echo $! > {}; sleep 900", pidfile.display());
        let t = std::thread::spawn(move || {
            run_sh_in(
                &REG,
                &script,
                Path::new("."),
                Duration::from_secs(60),
                false,
                None,
            )
            .unwrap()
        });
        let start = Instant::now();
        while REG.0.lock().unwrap().is_empty() || !pidfile.exists() {
            assert!(start.elapsed() < Duration::from_secs(5), "never started");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Give the shell time to write the pid.
        std::thread::sleep(Duration::from_millis(100));
        REG.terminate_all();
        let o = t.join().unwrap();
        assert_eq!(o.status, Status::Signal(15));
        assert!(REG.0.lock().unwrap().is_empty());
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_dead(pid);
    }

    #[test]
    fn timeout_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 900 & echo $! > {}; sleep 900", pidfile.display());
        let o = run(&script, Duration::from_millis(300));
        assert_eq!(o.status, Status::Timeout);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let start = Instant::now();
        while alive(pid) && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "grandchild still running");
    }
}
