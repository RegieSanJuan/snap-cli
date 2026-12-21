//! Running a command under a hard deadline and observing process trees.
//!
//! Every command the benchmark starts goes through [`run`]. It returns within
//! the deadline plus a short grace period whatever the child does: a child that
//! overruns is killed with its process group, and output pipes that a detached
//! descendant keeps open are abandoned and reported.
//!
//! [`ProcessTable`] is a point-in-time listing used to find a tool's daemon and
//! the browser processes beneath it. Cleanup is scoped: the benchmark only
//! signals process IDs it recorded as descendants of a daemon it started.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long [`run`] waits for output pipes to close after the child exits.
pub const STDIO_GRACE: Duration = Duration::from_secs(2);
/// How long [`run`] waits for a killed child to be reaped.
const REAP_GRACE: Duration = Duration::from_secs(5);

/// What happened to one command.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Wall time from just before spawn to process exit, or to the deadline.
    pub wall: Duration,
    /// Exit status. `None` when the child was killed or ended by a signal.
    pub exit: Option<i32>,
    /// The child was still running at the deadline and was killed.
    pub timed_out: bool,
    /// A descendant kept stdout or stderr open after the child exited.
    pub stdio_held_open: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    /// Exit status 0 without a timeout.
    pub fn ok(&self) -> bool {
        self.exit == Some(0) && !self.timed_out
    }

    /// Stdout followed by stderr, for searching tool messages.
    pub fn text(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Runs `command` to completion or kills it at `deadline`.
///
/// Stdin is the null device. Stdout and stderr are captured.
pub fn run(command: &mut Command, deadline: Duration) -> io::Result<Outcome> {
    run_with_grace(command, deadline, STDIO_GRACE)
}

/// [`run`] with an explicit wait for the output pipes to close.
pub fn run_with_grace(
    command: &mut Command,
    deadline: Duration,
    stdio_grace: Duration,
) -> io::Result<Outcome> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_process_group(command);

    let started = Instant::now();
    let mut child = command.spawn()?;
    let pid = child.id();
    let stdout = Capture::start(child.stdout.take());
    let stderr = Capture::start(child.stderr.take());

    // A dedicated thread blocks in `wait` so the exit time is not quantized by
    // a polling interval.
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("bench-wait".into())
        .spawn(move || {
            let status = child.wait();
            let _ = tx.send((status, Instant::now()));
        })?;

    let (exit, wall, timed_out) = match rx.recv_timeout(deadline) {
        Ok((status, at)) => (status?.code(), at.duration_since(started), false),
        Err(RecvTimeoutError::Timeout) => {
            kill_group(pid);
            let wall = started.elapsed();
            let _ = rx.recv_timeout(REAP_GRACE);
            (None, wall, true)
        }
        Err(RecvTimeoutError::Disconnected) => {
            return Err(io::Error::other("wait thread ended without a status"));
        }
    };

    let grace_ends = Instant::now() + stdio_grace;
    let (stdout, out_open) = stdout.finish(grace_ends);
    let (stderr, err_open) = stderr.finish(grace_ends);
    Ok(Outcome {
        wall,
        exit,
        timed_out,
        stdio_held_open: out_open || err_open,
        stdout,
        stderr,
    })
}

/// Reads one pipe on its own thread into a shared buffer, so partial output
/// survives when the pipe never reaches end-of-file.
struct Capture {
    buffer: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

impl Capture {
    fn start<R: Read + Send + 'static>(pipe: Option<R>) -> Self {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let (tx, done) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            let sink = Arc::clone(&buffer);
            let _ = thread::Builder::new()
                .name("bench-capture".into())
                .spawn(move || {
                    let mut chunk = [0_u8; 8192];
                    loop {
                        match pipe.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if let Ok(mut sink) = sink.lock() {
                                    sink.extend_from_slice(&chunk[..n]);
                                }
                            }
                        }
                    }
                    let _ = tx.send(());
                });
        }
        Self { buffer, done }
    }

    /// Returns the captured text and whether the pipe was still open at `until`.
    fn finish(self, until: Instant) -> (String, bool) {
        let remaining = until.saturating_duration_since(Instant::now());
        // A disconnected channel means the reader thread ended, which is also
        // end-of-file. Only a timeout means the pipe is still held open.
        let held_open = matches!(
            self.done.recv_timeout(remaining),
            Err(RecvTimeoutError::Timeout)
        );
        let bytes = self
            .buffer
            .lock()
            .map(|buffer| buffer.clone())
            .unwrap_or_default();
        (String::from_utf8_lossy(&bytes).into_owned(), held_open)
    }
}

#[cfg(unix)]
fn own_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn own_process_group(_command: &mut Command) {}

/// Kills the child started by [`run`] together with its process group.
#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(windows)]
fn kill_group(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// One row of a [`ProcessTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub parent: u32,
    /// Resident set size in kibibytes.
    pub rss_kb: u64,
    pub command: String,
}

/// A point-in-time listing of the processes on this machine.
#[derive(Debug, Clone, Default)]
pub struct ProcessTable {
    rows: BTreeMap<u32, ProcessInfo>,
}

impl ProcessTable {
    /// Lists the current processes.
    ///
    /// Returns [`io::ErrorKind::Unsupported`] where no listing is implemented.
    #[cfg(unix)]
    pub fn capture() -> io::Result<Self> {
        let output = Command::new("ps")
            .args(["-axo", "pid=,ppid=,rss=,command="])
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other("ps exited with an error"));
        }
        Ok(Self::parse(&String::from_utf8_lossy(&output.stdout)))
    }

    /// Lists the current processes.
    ///
    /// Returns [`io::ErrorKind::Unsupported`] where no listing is implemented.
    #[cfg(not(unix))]
    pub fn capture() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "process listing is implemented for Unix only",
        ))
    }

    /// Parses `ps -axo pid=,ppid=,rss=,command=` output.
    pub fn parse(listing: &str) -> Self {
        let mut rows = BTreeMap::new();
        for line in listing.lines() {
            let mut fields = line.split_whitespace();
            let (Some(pid), Some(parent), Some(rss)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let (Ok(pid), Ok(parent), Ok(rss_kb)) = (pid.parse(), parent.parse(), rss.parse())
            else {
                continue;
            };
            let command = fields.collect::<Vec<_>>().join(" ");
            rows.insert(
                pid,
                ProcessInfo {
                    parent,
                    rss_kb,
                    command,
                },
            );
        }
        Self { rows }
    }

    pub fn get(&self, pid: u32) -> Option<&ProcessInfo> {
        self.rows.get(&pid)
    }

    pub fn contains(&self, pid: u32) -> bool {
        self.rows.contains_key(&pid)
    }

    /// Process IDs and rows whose command satisfies `predicate`.
    pub fn find<'a>(
        &'a self,
        predicate: impl Fn(&ProcessInfo) -> bool + 'a,
    ) -> impl Iterator<Item = (u32, &'a ProcessInfo)> + 'a {
        self.rows
            .iter()
            .filter(move |(_, info)| predicate(info))
            .map(|(pid, info)| (*pid, info))
    }

    /// `root` and everything beneath it, in no particular order.
    pub fn tree(&self, root: u32) -> Vec<u32> {
        if !self.rows.contains_key(&root) {
            return Vec::new();
        }
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (pid, info) in &self.rows {
            children.entry(info.parent).or_default().push(*pid);
        }
        let mut seen = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if seen.insert(pid) {
                stack.extend(children.get(&pid).into_iter().flatten().copied());
            }
        }
        seen.into_iter().collect()
    }

    /// The members of `pids` that are running and are not zombies.
    pub fn alive(&self, pids: &[u32]) -> Vec<u32> {
        pids.iter()
            .copied()
            .filter(|pid| {
                self.rows
                    .get(pid)
                    .is_some_and(|info| !info.command.contains("<defunct>"))
            })
            .collect()
    }

    /// Summed resident set size of `pids` in kibibytes.
    ///
    /// Summing counts pages shared between processes more than once.
    pub fn rss_kb(&self, pids: &[u32]) -> u64 {
        pids.iter()
            .filter_map(|pid| self.rows.get(pid))
            .map(|info| info.rss_kb)
            .sum()
    }
}

/// Force-kills exactly the listed process IDs.
///
/// Callers pass only IDs they recorded as descendants of a process they
/// started. Nothing is matched by name.
pub fn kill_processes(pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        let ids: Vec<String> = pids.iter().map(u32::to_string).collect();
        let _ = Command::new("kill")
            .arg("-KILL")
            .args(&ids)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    for pid in pids {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_process_rows_and_walks_a_tree() {
        let table = ProcessTable::parse(
            "    1     0   1200 /sbin/launchd\n  100     1   5000 daemon --session a\n  101   100  90000 browser --type=root\n  102   101  40000 browser --type=renderer\n  103     1      0 <defunct>\n  200     1   3000 unrelated\nbroken line\n",
        );
        assert_eq!(table.get(100).map(|p| p.parent), Some(1));
        assert_eq!(table.get(101).map(|p| p.rss_kb), Some(90_000));
        assert_eq!(
            table.get(102).map(|p| p.command.as_str()),
            Some("browser --type=renderer")
        );
        assert_eq!(table.tree(100), vec![100, 101, 102]);
        assert!(table.tree(999).is_empty());
        assert_eq!(table.alive(&[101, 103, 999]), vec![101]);
        assert_eq!(table.rss_kb(&[101, 102]), 130_000);
        let daemons: Vec<u32> = table
            .find(|p| p.command.starts_with("daemon"))
            .map(|(pid, _)| pid)
            .collect();
        assert_eq!(daemons, vec![100]);
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;

        fn sh(script: &str) -> Command {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        }

        #[test]
        fn captures_output_and_exit_status() {
            let outcome = run(
                &mut sh("echo out; echo err >&2; exit 3"),
                Duration::from_secs(10),
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(3));
            assert!(!outcome.timed_out && !outcome.stdio_held_open && !outcome.ok());
            assert_eq!(outcome.stdout, "out\n");
            assert_eq!(outcome.stderr, "err\n");
            assert_eq!(outcome.text(), "out\nerr\n");
        }

        #[test]
        fn kills_a_command_that_overruns_its_deadline() {
            let started = Instant::now();
            let outcome =
                run(&mut sh("echo begun; sleep 30"), Duration::from_millis(300)).expect("run");
            assert!(outcome.timed_out);
            assert_eq!(outcome.exit, None);
            assert_eq!(outcome.stdout, "begun\n");
            assert!(outcome.wall >= Duration::from_millis(300));
            assert!(started.elapsed() < Duration::from_secs(8));
        }

        #[test]
        fn kills_the_whole_process_group_at_the_deadline() {
            let outcome = run(
                &mut sh("sleep 30 & echo $!; wait"),
                Duration::from_millis(300),
            )
            .expect("run");
            assert!(outcome.timed_out);
            let child: u32 = outcome.stdout.trim().parse().expect("child pid");
            thread::sleep(Duration::from_millis(200));
            let table = ProcessTable::capture().expect("ps");
            assert!(table.alive(&[child]).is_empty(), "group member survived");
        }

        #[test]
        fn reports_pipes_held_open_by_a_background_descendant() {
            // The background sleep inherits stdout and outlives the shell.
            let started = Instant::now();
            let outcome = run_with_grace(
                &mut sh("sleep 5 & echo $!"),
                Duration::from_secs(10),
                Duration::from_millis(300),
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(0));
            assert!(outcome.stdio_held_open);
            assert!(started.elapsed() < Duration::from_secs(4));
            let holder: u32 = outcome.stdout.trim().parse().expect("holder pid");
            kill_processes(&[holder]);
        }

        #[test]
        fn lists_this_process_and_kills_only_listed_ids() {
            let table = ProcessTable::capture().expect("ps");
            assert!(table.contains(std::process::id()));

            let mut victim = Command::new("sleep").arg("30").spawn().expect("spawn");
            let mut bystander = Command::new("sleep").arg("30").spawn().expect("spawn");
            kill_processes(&[victim.id()]);
            assert!(!victim.wait().expect("wait").success());
            assert!(bystander.try_wait().expect("try_wait").is_none());
            bystander.kill().expect("kill");
            bystander.wait().expect("wait");
        }
    }
}
