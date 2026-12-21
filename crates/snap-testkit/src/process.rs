//! Running a command under a hard deadline and observing owned processes.
//!
//! Every program the benchmark starts goes through [`run`], including the
//! helpers it uses to list and signal processes. [`run`] returns within the
//! deadline plus fixed grace periods whatever the child does.
//!
//! Ownership is proven, never assumed. A process is signalled only when its
//! [`Identity`], which is its process ID together with its start time, still
//! matches the one recorded when it was observed beneath a daemon the
//! benchmark started, or when its command line carries the run's private
//! scratch path. Anything ambiguous is left alone and reported.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long [`run`] waits for output pipes to close after the child exits.
pub const STDIO_GRACE: Duration = Duration::from_secs(2);
/// Most output kept per pipe. Bytes beyond it are counted and discarded.
pub const CAPTURE_CAP: usize = 4 * 1024 * 1024;
/// How long a killed child is given to be reaped.
const REAP_GRACE: Duration = Duration::from_secs(5);
/// Deadline for the `ps`, `kill`, and `taskkill` helpers.
const HELPER_DEADLINE: Duration = Duration::from_secs(10);
/// How often the child is polled when no pipe event is pending.
const POLL: Duration = Duration::from_micros(500);

/// What happened to one command.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Wall time from just before spawn until the exit was observed, or until
    /// the deadline when the child was killed.
    pub wall: Duration,
    /// Wall time from just before spawn until both output pipes closed. `None`
    /// when a descendant still held a pipe open at the end of the grace period.
    pub eof: Option<Duration>,
    /// Exit status. `None` when the child was killed or ended by a signal.
    pub exit: Option<i32>,
    /// The child was still running at the deadline and was killed.
    pub timed_out: bool,
    /// A descendant kept stdout or stderr open after the child exited. A caller
    /// that reads to end-of-file would have hung.
    pub stdio_held_open: bool,
    /// The child could not be reaped after it was killed.
    pub unreaped: bool,
    /// Captured stdout, lossily decoded and capped at [`CAPTURE_CAP`].
    pub stdout: String,
    pub stderr: String,
    /// Bytes the child wrote, including any beyond the cap.
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

impl Outcome {
    /// Exit status 0, inside the deadline, with both pipes closed.
    pub fn ok(&self) -> bool {
        self.exit == Some(0) && !self.timed_out && !self.stdio_held_open
    }

    /// Stdout followed by stderr, for searching tool messages.
    pub fn text(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Runs `command` to completion or kills it, with its process group, at
/// `deadline`. Stdin is the null device. Stdout and stderr are captured.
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

    // The deadline covers spawning, so the clock starts first.
    let started = Instant::now();
    let deadline_at = started + deadline;
    let mut child = command.spawn()?;
    let (eof_tx, eof_rx) = mpsc::channel();
    let stdout = Capture::start(child.stdout.take(), eof_tx.clone());
    let stderr = Capture::start(child.stderr.take(), eof_tx);

    // The child is polled and reaped on this thread only. Until it is reaped
    // its process ID, and so its process group ID, cannot be reused, which
    // makes the group kill below safe.
    let mut pipes_closed = 0;
    let mut last_eof = None;
    let (status, exit_at, timed_out, unreaped) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), Instant::now(), false, false);
        }
        let now = Instant::now();
        if now >= deadline_at {
            kill_group(&mut child);
            let status = reap(&mut child, REAP_GRACE);
            break (status, deadline_at, true, status.is_none());
        }
        match eof_rx.recv_timeout(POLL.min(deadline_at - now)) {
            Ok(at) => {
                pipes_closed += 1;
                last_eof = Some(at);
                // Pipes close as the process exits, a moment before it can be
                // reaped. Spin briefly so the exit is not rounded up to a poll.
                let spin_until = Instant::now() + Duration::from_millis(2);
                while pipes_closed == 2 && Instant::now() < spin_until {
                    if child.try_wait()?.is_some() {
                        break;
                    }
                    thread::yield_now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(POLL),
        }
    };

    // Give the pipes the grace period to reach end-of-file.
    let grace_ends = Instant::now() + stdio_grace;
    while pipes_closed < 2 {
        let remaining = grace_ends.saturating_duration_since(Instant::now());
        match eof_rx.recv_timeout(remaining) {
            Ok(at) => {
                pipes_closed += 1;
                last_eof = Some(at);
            }
            Err(_) => break,
        }
    }
    let held_open = pipes_closed < 2;
    let (stdout, stdout_bytes) = stdout.take();
    let (stderr, stderr_bytes) = stderr.take();
    Ok(Outcome {
        wall: exit_at.duration_since(started),
        eof: (!held_open).then(|| last_eof.map_or(Duration::ZERO, |at| at.duration_since(started))),
        exit: status.and_then(|status| status.code()),
        timed_out,
        stdio_held_open: held_open,
        unreaped,
        stdout,
        stderr,
        stdout_bytes,
        stderr_bytes,
    })
}

/// Polls for the child's exit for up to `grace`.
fn reap(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let until = Instant::now() + grace;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(POLL);
    }
}

/// Reads one pipe on its own thread into a capped, shared buffer, so partial
/// output survives when the pipe never reaches end-of-file.
struct Capture {
    state: Arc<Mutex<(Vec<u8>, u64)>>,
}

impl Capture {
    fn start<R: Read + Send + 'static>(pipe: Option<R>, eof: mpsc::Sender<Instant>) -> Self {
        let state = Arc::new(Mutex::new((Vec::new(), 0_u64)));
        let Some(mut pipe) = pipe else {
            let _ = eof.send(Instant::now());
            return Self { state };
        };
        let sink = Arc::clone(&state);
        let spawned = thread::Builder::new()
            .name("bench-capture".into())
            .spawn(move || {
                let mut chunk = [0_u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut sink) = sink.lock() {
                                sink.1 += n as u64;
                                let room = CAPTURE_CAP.saturating_sub(sink.0.len());
                                sink.0.extend_from_slice(&chunk[..n.min(room)]);
                            }
                        }
                    }
                }
                let _ = eof.send(Instant::now());
            });
        // If the thread cannot start, its sender is dropped and the pipe is
        // reported as held open, which is the safe reading.
        drop(spawned);
        Self { state }
    }

    /// The text captured so far and the total bytes written to the pipe.
    fn take(&self) -> (String, u64) {
        match self.state.lock() {
            Ok(state) => (String::from_utf8_lossy(&state.0).into_owned(), state.1),
            Err(_) => (String::new(), 0),
        }
    }
}

#[cfg(unix)]
fn own_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn own_process_group(_command: &mut Command) {}

/// Kills a child started by [`run`] together with its process group.
///
/// The caller still holds the unreaped child, so the group ID is its own.
fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    let helper =
        helper_status(Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]));
    #[cfg(windows)]
    let helper =
        helper_status(Command::new("taskkill").args(["/F", "/T", "/PID", &child.id().to_string()]));
    #[cfg(not(any(unix, windows)))]
    let helper: Option<ExitStatus> = None;
    if !helper.is_some_and(|status| status.success()) {
        // Fall back to the direct child. Its descendants may survive, and the
        // caller's ownership sweep is the backstop for them.
        let _ = child.kill();
    }
}

/// Runs a short helper program with its own bound, without recursing into
/// [`run`] and its group kill.
fn helper_status(command: &mut Command) -> Option<ExitStatus> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    match reap(&mut child, HELPER_DEADLINE) {
        Some(status) => Some(status),
        None => {
            let _ = child.kill();
            let _ = reap(&mut child, REAP_GRACE);
            None
        }
    }
}

/// A process ID together with its start time.
///
/// The operating system reuses process IDs. It does not reuse the pair, so an
/// identity recorded earlier can be checked before a signal is sent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Identity {
    pub pid: u32,
    /// The start time as `ps` prints it, to the second.
    pub started: String,
}

/// One row of a [`ProcessTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub parent: u32,
    /// Resident set size in kibibytes.
    pub rss_kb: u64,
    /// The process has exited and is waiting to be reaped.
    pub zombie: bool,
    pub started: String,
    /// The command line with its original spacing.
    pub command: String,
}

/// A point-in-time listing of the processes on this machine.
#[derive(Debug, Clone, Default)]
pub struct ProcessTable {
    rows: BTreeMap<u32, ProcessInfo>,
}

impl ProcessTable {
    /// Lists the current processes, under a deadline.
    ///
    /// Returns [`io::ErrorKind::Unsupported`] where no listing is implemented.
    #[cfg(unix)]
    pub fn capture() -> io::Result<Self> {
        let mut ps = Command::new("ps");
        ps.args(["-axo", "pid=,ppid=,rss=,stat=,lstart=,command="])
            .env("LC_ALL", "C");
        let listing = run(&mut ps, HELPER_DEADLINE)?;
        if !listing.ok() {
            return Err(io::Error::other("ps failed or timed out"));
        }
        Ok(Self::parse(&listing.stdout))
    }

    /// Lists the current processes, under a deadline.
    ///
    /// Returns [`io::ErrorKind::Unsupported`] where no listing is implemented.
    #[cfg(not(unix))]
    pub fn capture() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "process listing is implemented for Unix only",
        ))
    }

    /// Parses `ps -axo pid=,ppid=,rss=,stat=,lstart=,command=` output.
    ///
    /// `lstart` is five words, such as `Mon Dec 21 12:14:25 2026`.
    pub fn parse(listing: &str) -> Self {
        let mut rows = BTreeMap::new();
        for line in listing.lines() {
            let mut rest = line;
            let mut word = || {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let (word, tail) = rest.split_at(end);
                rest = tail;
                (!word.is_empty()).then_some(word)
            };
            let (Some(pid), Some(parent), Some(rss), Some(stat)) = (word(), word(), word(), word())
            else {
                continue;
            };
            let started: Vec<&str> = (0..5).filter_map(|_| word()).collect();
            let (Ok(pid), Ok(parent), Ok(rss_kb)) = (pid.parse(), parent.parse(), rss.parse())
            else {
                continue;
            };
            if started.len() != 5 {
                continue;
            }
            rows.insert(
                pid,
                ProcessInfo {
                    parent,
                    rss_kb,
                    zombie: stat.starts_with('Z'),
                    started: started.join(" "),
                    command: rest.trim().to_owned(),
                },
            );
        }
        Self { rows }
    }

    pub fn get(&self, pid: u32) -> Option<&ProcessInfo> {
        self.rows.get(&pid)
    }

    /// The identity of `pid` as of this listing.
    pub fn identity(&self, pid: u32) -> Option<Identity> {
        self.rows.get(&pid).map(|info| Identity {
            pid,
            started: info.started.clone(),
        })
    }

    /// The same process is still running: same ID, same start time, not a zombie.
    pub fn is_alive(&self, identity: &Identity) -> bool {
        self.rows
            .get(&identity.pid)
            .is_some_and(|info| info.started == identity.started && !info.zombie)
    }

    /// The identities of `root` and everything beneath it.
    pub fn tree(&self, root: u32) -> BTreeSet<Identity> {
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (pid, info) in &self.rows {
            children.entry(info.parent).or_default().push(*pid);
        }
        let mut seen = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if let Some(identity) = self.identity(pid) {
                if seen.insert(identity) {
                    stack.extend(children.get(&pid).into_iter().flatten().copied());
                }
            }
        }
        seen
    }

    /// The identities of live processes whose command line contains `marker`.
    pub fn with_marker(&self, marker: &str) -> BTreeSet<Identity> {
        if marker.is_empty() {
            return BTreeSet::new();
        }
        self.rows
            .iter()
            .filter(|(_, info)| !info.zombie && info.command.contains(marker))
            .filter_map(|(pid, _)| self.identity(*pid))
            .collect()
    }

    /// Summed resident set size in kibibytes of the listed live processes.
    ///
    /// Summing counts pages shared between processes more than once.
    pub fn rss_kb<'a>(&self, identities: impl IntoIterator<Item = &'a Identity>) -> u64 {
        identities
            .into_iter()
            .filter(|identity| self.is_alive(identity))
            .filter_map(|identity| self.rows.get(&identity.pid))
            .map(|info| info.rss_kb)
            .sum()
    }
}

/// Which of `owned` may be signalled according to `table`.
///
/// Returns the process IDs whose identity still matches, and how many recorded
/// identities no longer match a live process. A mismatch means the ID was
/// reused or the process has gone, and it is never signalled.
pub fn select_targets(owned: &BTreeSet<Identity>, table: &ProcessTable) -> (Vec<u32>, usize) {
    let targets: Vec<u32> = owned
        .iter()
        .filter(|identity| table.is_alive(identity))
        .map(|identity| identity.pid)
        .collect();
    (targets.clone(), owned.len() - targets.len())
}

/// The result of [`kill_owned`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KillReport {
    /// Processes that were signalled.
    pub signalled: usize,
    /// Recorded identities that no longer matched and were left alone.
    pub not_matching: usize,
    /// Signalled processes still alive when the confirmation wait ended.
    pub survivors: Vec<u32>,
    /// The signal helper ran and reported success.
    pub signal_ok: bool,
}

impl KillReport {
    /// Every targeted process is confirmed gone.
    pub fn confirmed(&self) -> bool {
        self.survivors.is_empty() && (self.signalled == 0 || self.signal_ok)
    }
}

/// Force-kills the members of `owned` that are still the same processes, then
/// confirms within `confirm` that they have gone.
///
/// Identities are re-checked against a fresh listing immediately before the
/// signal. Nothing is matched by name.
#[cfg(unix)]
pub fn kill_owned(owned: &BTreeSet<Identity>, confirm: Duration) -> io::Result<KillReport> {
    let table = ProcessTable::capture()?;
    let (targets, not_matching) = select_targets(owned, &table);
    let mut report = KillReport {
        signalled: targets.len(),
        not_matching,
        ..KillReport::default()
    };
    if targets.is_empty() {
        report.signal_ok = true;
        return Ok(report);
    }
    let ids: Vec<String> = targets.iter().map(u32::to_string).collect();
    // A process may exit between the listing and the signal, which makes
    // `kill` report failure. The confirmation below is what decides.
    report.signal_ok = helper_status(Command::new("kill").arg("-KILL").args(&ids))
        .is_some_and(|status| status.success());
    let until = Instant::now() + confirm;
    loop {
        let table = ProcessTable::capture()?;
        report.survivors = owned
            .iter()
            .filter(|identity| targets.contains(&identity.pid) && table.is_alive(identity))
            .map(|identity| identity.pid)
            .collect();
        if report.survivors.is_empty() {
            report.signal_ok = true;
            return Ok(report);
        }
        if Instant::now() >= until {
            return Ok(report);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Force-kills owned processes. Unsupported where no process listing exists,
/// because ownership cannot be verified there.
#[cfg(not(unix))]
pub fn kill_owned(_owned: &BTreeSet<Identity>, _confirm: Duration) -> io::Result<KillReport> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owned-process cleanup is implemented for Unix only",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "\
    1     0   1200 Ss   Sun Dec 20 23:25:54 2026     /sbin/launchd
  100     1   5000 S    Mon Dec 21 12:14:25 2026     /opt/my tools/agent browser
  101   100  90000 S    Mon Dec 21 12:14:26 2026     /Apps/Edge --type=root --user-data-dir=/tmp/sb-abc/a0/t/profile-1
  102   101  40000 S    Mon Dec 21 12:14:26 2026     /Apps/Edge Helper --type=renderer  --user-data-dir=/tmp/sb-abc/a0/t/profile-1
  103     1      0 Z    Mon Dec 21 12:14:27 2026     (Edge)
  200     1   3000 S    Mon Dec 21 12:14:25 2026     /opt/my tools/agent browser
broken line
";

    fn id(pid: u32, started: &str) -> Identity {
        Identity {
            pid,
            started: started.to_owned(),
        }
    }

    #[test]
    fn parses_rows_with_start_times_and_commands_that_contain_spaces() {
        let table = ProcessTable::parse(LISTING);
        let daemon = table.get(100).expect("row");
        assert_eq!(daemon.parent, 1);
        assert_eq!(daemon.started, "Mon Dec 21 12:14:25 2026");
        assert_eq!(daemon.command, "/opt/my tools/agent browser");
        assert!(!daemon.zombie);
        // Inner spacing of the command line is preserved.
        assert!(
            table
                .get(102)
                .expect("row")
                .command
                .contains("renderer  --user")
        );
        assert!(table.get(103).expect("row").zombie);
        assert_eq!(table.get(101).map(|p| p.rss_kb), Some(90_000));
        assert!(table.get(999).is_none());
    }

    #[test]
    fn tree_contains_descendants_with_their_identities() {
        let table = ProcessTable::parse(LISTING);
        let tree: Vec<u32> = table.tree(100).into_iter().map(|i| i.pid).collect();
        assert_eq!(tree, vec![100, 101, 102]);
        assert!(table.tree(999).is_empty());
        assert_eq!(table.rss_kb(&table.tree(101)), 130_000);
    }

    #[test]
    fn marker_finds_processes_by_scratch_path_and_skips_zombies() {
        let table = ProcessTable::parse(LISTING);
        let marked: Vec<u32> = table
            .with_marker("/tmp/sb-abc/a0/")
            .into_iter()
            .map(|i| i.pid)
            .collect();
        assert_eq!(marked, vec![101, 102]);
        assert!(table.with_marker("").is_empty());
        assert!(table.with_marker("/tmp/sb-other/").is_empty());
    }

    #[test]
    fn a_reused_process_id_is_not_selected() {
        let table = ProcessTable::parse(LISTING);
        let owned: BTreeSet<Identity> = [
            id(101, "Mon Dec 21 12:14:26 2026"),
            // Same ID, earlier start: the process we knew has gone and the
            // number now belongs to something else.
            id(200, "Mon Dec 21 09:00:00 2026"),
            // No longer listed at all.
            id(555, "Mon Dec 21 12:00:00 2026"),
            // A zombie cannot be signalled usefully and is not alive.
            id(103, "Mon Dec 21 12:14:27 2026"),
        ]
        .into();
        let (targets, not_matching) = select_targets(&owned, &table);
        assert_eq!(targets, vec![101]);
        assert_eq!(not_matching, 3);
    }

    #[test]
    fn a_bystander_running_the_same_executable_is_not_owned() {
        let table = ProcessTable::parse(LISTING);
        // 100 and 200 run the same binary. Only 100 was recorded as ours.
        let owned: BTreeSet<Identity> = table.tree(100);
        let (targets, _) = select_targets(&owned, &table);
        assert!(targets.contains(&100) && !targets.contains(&200));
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
        fn captures_output_exit_status_and_end_of_file() {
            let outcome = run(
                &mut sh("echo out; echo err >&2; exit 3"),
                Duration::from_secs(10),
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(3));
            assert!(!outcome.timed_out && !outcome.stdio_held_open && !outcome.ok());
            assert_eq!(
                (outcome.stdout.as_str(), outcome.stderr.as_str()),
                ("out\n", "err\n")
            );
            assert_eq!((outcome.stdout_bytes, outcome.stderr_bytes), (4, 4));
            assert!(outcome.eof.is_some());
        }

        #[test]
        fn kills_a_command_that_overruns_and_reaps_it() {
            let started = Instant::now();
            let outcome =
                run(&mut sh("echo begun; sleep 30"), Duration::from_millis(300)).expect("run");
            assert!(outcome.timed_out && !outcome.unreaped && !outcome.ok());
            assert_eq!(outcome.exit, None);
            assert_eq!(outcome.stdout, "begun\n");
            assert_eq!(outcome.wall, Duration::from_millis(300));
            assert!(started.elapsed() < Duration::from_secs(8));
        }

        #[test]
        fn the_deadline_kills_the_whole_process_group() {
            // The background sleep writes its own identity, so the check below
            // looks only at a process this test created.
            let outcome = run(
                &mut sh("sleep 30 & echo $!; wait"),
                Duration::from_millis(300),
            )
            .expect("run");
            assert!(outcome.timed_out);
            let member: u32 = outcome.stdout.trim().parse().expect("member pid");
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let table = ProcessTable::capture().expect("ps");
                let gone = table
                    .get(member)
                    .is_none_or(|info| info.zombie || !info.command.contains("sleep 30"));
                if gone {
                    break;
                }
                assert!(Instant::now() < until, "group member survived the deadline");
                thread::sleep(Duration::from_millis(50));
            }
        }

        #[test]
        fn pipes_held_open_by_a_descendant_are_reported_and_not_ok() {
            let started = Instant::now();
            let outcome = run_with_grace(
                &mut sh("sleep 3 & echo started"),
                Duration::from_secs(10),
                Duration::from_millis(300),
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(0));
            assert!(outcome.stdio_held_open && outcome.eof.is_none() && !outcome.ok());
            assert_eq!(outcome.stdout, "started\n");
            assert!(started.elapsed() < Duration::from_secs(3));
        }

        #[test]
        fn output_beyond_the_cap_is_counted_and_discarded() {
            let outcome = run(
                &mut sh("head -c 5000000 /dev/zero | tr '\\0' 'x'"),
                Duration::from_secs(20),
            )
            .expect("run");
            assert_eq!(outcome.stdout_bytes, 5_000_000);
            assert_eq!(outcome.stdout.len(), CAPTURE_CAP);
        }

        #[test]
        fn kill_owned_signals_only_matching_identities_and_confirms() {
            let mut victim = Command::new("sleep").arg("30").spawn().expect("spawn");
            let mut bystander = Command::new("sleep").arg("30").spawn().expect("spawn");
            let table = ProcessTable::capture().expect("ps");
            let real = table.identity(victim.id()).expect("victim listed");
            let owned: BTreeSet<Identity> = [
                real,
                // The bystander's ID with a start time that is not its own.
                Identity {
                    pid: bystander.id(),
                    started: "Thu Jan  1 00:00:00 1970".to_owned(),
                },
            ]
            .into();

            let report = kill_owned(&owned, Duration::from_secs(5)).expect("kill");
            assert_eq!((report.signalled, report.not_matching), (1, 1));
            assert!(report.confirmed(), "{report:?}");
            assert!(reap(&mut victim, Duration::from_secs(5)).is_some());
            assert!(
                bystander.try_wait().expect("try_wait").is_none(),
                "bystander was signalled"
            );

            bystander.kill().expect("kill bystander");
            assert!(reap(&mut bystander, Duration::from_secs(5)).is_some());
        }

        #[test]
        fn kill_owned_with_nothing_alive_signals_nothing() {
            let owned: BTreeSet<Identity> = [Identity {
                pid: std::process::id(),
                started: "Thu Jan  1 00:00:00 1970".to_owned(),
            }]
            .into();
            let report = kill_owned(&owned, Duration::from_secs(1)).expect("kill");
            assert_eq!(report.signalled, 0);
            assert_eq!(report.not_matching, 1);
            assert!(report.confirmed());
        }

        #[test]
        fn lists_this_process_with_a_start_time() {
            let table = ProcessTable::capture().expect("ps");
            let me = table.identity(std::process::id()).expect("listed");
            assert_eq!(me.started.split_whitespace().count(), 5);
            assert!(table.is_alive(&me));
        }
    }
}
