//! Running a command under a hard deadline and observing processes.
//!
//! Every program the benchmark starts goes through [`run`], including the
//! helpers it uses to list and signal processes. [`run`] returns within the
//! deadline plus fixed grace periods whatever the child does.
//!
//! By default the benchmark only observes. The one process it ever stops on
//! its own authority is a command it started itself and still holds, when that
//! command overruns. Stopping anything else needs a [`KillPermit`], which the
//! caller creates only on a machine that exists for the run and is thrown
//! away after it. Even then a process is signalled only when a fresh and
//! complete process listing shows the recorded [`Identity`] and the caller's
//! proof of ownership both still hold. Anything ambiguous is left alone.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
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
/// Deadline for the `ps` and `kill` helpers.
#[cfg(unix)]
const HELPER_DEADLINE: Duration = Duration::from_secs(10);
/// How often the child is polled when no pipe event is pending.
const POLL: Duration = Duration::from_micros(500);
/// Most output readers that may still be blocked on pipes that descendants of
/// earlier commands hold open. Past this, [`run`] refuses to start a command.
pub const BLOCKED_READER_LIMIT: usize = 64;

/// Output readers that have not reached end-of-file yet.
static LIVE_READERS: AtomicUsize = AtomicUsize::new(0);

/// Permission to signal processes other than a command still held by [`run`].
///
/// Create one only on a machine that exists for the benchmark and is thrown
/// away afterwards. Without it the benchmark observes and never signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KillPermit(());

impl KillPermit {
    /// States that this machine is disposable and dedicated to the run.
    pub fn for_disposable_runner() -> Self {
        Self(())
    }
}

/// What happened to one command.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// When the clock started, just before spawn.
    pub started: Instant,
    /// When the exit was observed, or the deadline when the child was killed.
    pub ended: Instant,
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
    /// Reading an output pipe failed. The captured output is not evidence.
    pub read_failed: bool,
    /// Captured stdout, lossily decoded and capped at [`CAPTURE_CAP`].
    pub stdout: String,
    pub stderr: String,
    /// Bytes the child wrote, including any beyond the cap.
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

impl Outcome {
    /// Exit status 0, inside the deadline, with both pipes closed and read.
    pub fn ok(&self) -> bool {
        self.exit == Some(0) && !self.timed_out && !self.stdio_held_open && !self.read_failed
    }

    /// Wall time until a caller reading the output to its end could go on:
    /// the later of the exit and end-of-file. `None` when a pipe stayed open.
    pub fn caller_complete(&self) -> Option<Duration> {
        self.eof.map(|eof| eof.max(self.wall))
    }

    /// Stdout followed by stderr, for searching tool messages.
    pub fn text(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Runs `command` to completion or kills it at `deadline`. Stdin is the null
/// device. Stdout and stderr are captured.
///
/// Only the command itself is killed. Processes it started are not the
/// caller's to stop. See [`run_contained`].
pub fn run(command: &mut Command, deadline: Duration) -> io::Result<Outcome> {
    run_contained(command, deadline, STDIO_GRACE, None)
}

/// [`run`] with an explicit wait for the output pipes to close, and with the
/// choice of what a kill at the deadline covers.
///
/// With a `permit` the command's whole process group is killed. Without one
/// only the command is, through the handle this function holds.
pub fn run_contained(
    command: &mut Command,
    deadline: Duration,
    stdio_grace: Duration,
    permit: Option<&KillPermit>,
) -> io::Result<Outcome> {
    run_interruptible(command, deadline, stdio_grace, permit, &|| false).map(|(outcome, _)| outcome)
}

/// Interrupt only the unreaped client through its held child handle when the
/// witness sees its request in flight. Never signal the daemon or the group
/// for this intervention. The normal ceiling remains in force.
pub(crate) fn run_interruptible(
    command: &mut Command,
    deadline: Duration,
    stdio_grace: Duration,
    permit: Option<&KillPermit>,
    pending: &dyn Fn() -> bool,
) -> io::Result<(Outcome, bool)> {
    if LIVE_READERS.load(Ordering::SeqCst) > BLOCKED_READER_LIMIT {
        return Err(io::Error::other(
            "too many earlier commands left their output pipes open",
        ));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_process_group(command);

    // The deadline covers spawning, so the clock starts first.
    let started = Instant::now();
    let deadline_at = started + deadline;
    let mut child = command.spawn()?;
    let (eof_tx, eof_rx) = mpsc::channel::<(Instant, bool)>();
    let stdout = Capture::start(child.stdout.take(), eof_tx.clone());
    let stderr = Capture::start(child.stderr.take(), eof_tx);

    // The child is polled and reaped on this thread only. Until it is reaped
    // its process ID, and so its process group ID, cannot be reused, which
    // makes the group kill below safe.
    let mut pipes_closed = 0;
    let mut last_eof = None;
    let mut read_failed = false;
    #[cfg(unix)]
    let mut interrupted = false;
    #[cfg(not(unix))]
    let interrupted = false;
    let (status, exit_at, timed_out, unreaped) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), Instant::now(), false, false);
        }
        let now = Instant::now();
        if now >= deadline_at {
            match permit {
                Some(permit) => kill_group(&mut child, permit),
                None => drop(child.kill()),
            }
            let status = reap(&mut child, REAP_GRACE);
            break (status, deadline_at, true, status.is_none());
        }
        // An unreaped handle prevents PID reuse. Also require a fresh
        // complete listing with a live PID, start time and direct parent.
        if permit.is_some()
            && pending()
            && ProcessTable::capture().is_ok_and(|table| {
                table.identity(child.id()).is_some_and(|id| {
                    table.is_alive(&id)
                        && table
                            .get(id.pid)
                            .is_some_and(|info| info.parent == std::process::id())
                })
            })
            && Instant::now() < deadline_at
            && pending()
            && child.kill().is_ok()
        {
            let status = reap(&mut child, REAP_GRACE);
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                interrupted = status.is_some_and(|s| s.signal() == Some(9));
            }
            break (status, Instant::now(), false, status.is_none());
        }
        match eof_rx.recv_timeout(POLL.min(deadline_at - now)) {
            Ok((at, failed)) => {
                pipes_closed += 1;
                last_eof = Some(at);
                read_failed |= failed;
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
            Ok((at, failed)) => {
                pipes_closed += 1;
                last_eof = Some(at);
                read_failed |= failed;
            }
            Err(_) => break,
        }
    }
    let held_open = pipes_closed < 2;
    let (stdout, stdout_bytes) = stdout.take();
    let (stderr, stderr_bytes) = stderr.take();
    Ok((
        Outcome {
            started,
            ended: exit_at,
            wall: exit_at.duration_since(started),
            eof: (!held_open)
                .then(|| last_eof.map_or(Duration::ZERO, |at| at.duration_since(started))),
            exit: status.and_then(|status| status.code()),
            timed_out,
            stdio_held_open: held_open,
            unreaped,
            read_failed,
            stdout,
            stderr,
            stdout_bytes,
            stderr_bytes,
        },
        interrupted,
    ))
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
    fn start<R: Read + Send + 'static>(
        pipe: Option<R>,
        eof: mpsc::Sender<(Instant, bool)>,
    ) -> Self {
        let state = Arc::new(Mutex::new((Vec::new(), 0_u64)));
        let Some(mut pipe) = pipe else {
            let _ = eof.send((Instant::now(), false));
            return Self { state };
        };
        LIVE_READERS.fetch_add(1, Ordering::SeqCst);
        let sink = Arc::clone(&state);
        let spawned = thread::Builder::new()
            .name("bench-capture".into())
            .spawn(move || {
                let mut chunk = [0_u8; 8192];
                let failed = loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break false,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        // A failed read is not end-of-file. The caller must
                        // not take the partial output as what the tool said.
                        Err(_) => break true,
                        Ok(n) => {
                            if let Ok(mut sink) = sink.lock() {
                                sink.1 += n as u64;
                                let room = CAPTURE_CAP.saturating_sub(sink.0.len());
                                sink.0.extend_from_slice(&chunk[..n.min(room)]);
                            }
                        }
                    }
                };
                LIVE_READERS.fetch_sub(1, Ordering::SeqCst);
                let _ = eof.send((Instant::now(), failed));
            });
        // If the thread cannot start, its sender is dropped and the pipe is
        // reported as held open, which is the safe reading.
        if spawned.is_err() {
            LIVE_READERS.fetch_sub(1, Ordering::SeqCst);
        }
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

/// Where a system helper lives. Helpers are run by absolute path with an
/// empty environment, so the caller's `PATH` cannot substitute another program.
#[cfg(unix)]
fn helper(name: &str) -> io::Result<Command> {
    let path = ["/bin", "/usr/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no system `{name}`")))?;
    let mut command = Command::new(path);
    command.env_clear().env("LC_ALL", "C");
    Ok(command)
}

/// Kills a child started by [`run_contained`] together with its process group.
///
/// The caller still holds the unreaped child, so the group ID is its own. The
/// group can contain anything the command started, which is why a permit is
/// required.
fn kill_group(child: &mut Child, _permit: &KillPermit) {
    #[cfg(unix)]
    let signalled = helper("kill")
        .ok()
        .and_then(|mut kill| helper_status(kill.args(["-KILL", "--", &format!("-{}", child.id())])))
        .is_some_and(|status| status.success());
    #[cfg(not(unix))]
    let signalled = false;
    if !signalled {
        let _ = child.kill();
    }
}

/// Runs a short helper program with its own bound, without recursing into
/// [`run`].
#[cfg(unix)]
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
/// The operating system reuses process IDs, and the start time is known only
/// to the second. A process can also start running another program without
/// either changing. An identity therefore says which process was observed. It
/// does not prove what that process is now, and is never enough for a signal
/// on its own. See [`select_targets`].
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

/// A complete point-in-time listing of the processes on this machine.
///
/// A listing that is cut short, malformed in any row, or missing the process
/// that asked for it is an error and never a table. A missing row would read
/// as a process that has exited.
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
        let mut ps = helper("ps")?;
        ps.args(["-axww", "-o", "pid=,ppid=,rss=,stat=,lstart=,command="]);
        let listing = run(&mut ps, HELPER_DEADLINE)?;
        if !listing.ok() {
            return Err(io::Error::other("ps failed or timed out"));
        }
        if listing.stdout_bytes > CAPTURE_CAP as u64 {
            return Err(io::Error::other("the process listing was cut short"));
        }
        let table = Self::parse(&listing.stdout).map_err(io::Error::other)?;
        // The listing must at least contain the process that asked for it.
        if table.get(std::process::id()).is_none() {
            return Err(io::Error::other("the process listing is incomplete"));
        }
        Ok(table)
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

    /// Parses `ps -axww -o pid=,ppid=,rss=,stat=,lstart=,command=` output.
    ///
    /// `lstart` is five words, such as `Mon Dec 21 12:14:25 2026`. A row that
    /// does not parse makes the whole listing an error.
    pub fn parse(listing: &str) -> Result<Self, String> {
        let mut rows = BTreeMap::new();
        for (index, line) in listing.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let bad = || format!("process listing row {} is malformed", index + 1);
            let mut rest = line;
            let mut word = || {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let (word, tail) = rest.split_at(end);
                rest = tail;
                (!word.is_empty()).then_some(word)
            };
            let pid: u32 = word().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
            let parent: u32 = word().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
            let rss_kb: u64 = word().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
            let stat = word().ok_or_else(bad)?;
            let started: Vec<&str> = (0..5).filter_map(|_| word()).collect();
            let year_ok = started
                .last()
                .is_some_and(|year| year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()));
            if started.len() != 5 || !year_ok || !started[3].contains(':') {
                return Err(bad());
            }
            let row = ProcessInfo {
                parent,
                rss_kb,
                zombie: stat.starts_with('Z'),
                started: started.join(" "),
                command: rest.trim().to_owned(),
            };
            if rows.insert(pid, row).is_some() {
                return Err(format!("process {pid} is listed twice"));
            }
        }
        if rows.is_empty() {
            return Err("the process listing is empty".to_owned());
        }
        Ok(Self { rows })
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

    /// The process with this ID and start time is still listed and is not a
    /// zombie. This does not say what it is running now.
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

    /// Whether any live process runs an executable whose path ends with
    /// `suffix`. For observation only: the answer never selects a process.
    pub fn any_executable_ends_with(&self, suffix: &str) -> bool {
        !suffix.is_empty()
            && self.rows.values().any(|info| {
                !info.zombie
                    && info
                        .command
                        .split_whitespace()
                        .next()
                        .is_some_and(|program| program.ends_with(suffix))
            })
    }

    /// Negative evidence for a rejected open. A match prevents a clean
    /// verdict and is never used to claim ownership or select a signal.
    pub(crate) fn new_matching(
        &self,
        before: &Self,
        matches: impl Fn(&ProcessInfo) -> bool,
    ) -> bool {
        self.rows.iter().any(|(&pid, info)| {
            !info.zombie
                && matches(info)
                && self.identity(pid).is_some_and(|id| !before.is_alive(&id))
        })
    }

    /// The IDs of live processes that run with a browser profile inside
    /// `private`. For observation only: a process is never signalled on this
    /// evidence alone, because anyone can start a program with such an
    /// argument.
    pub fn using_profiles_inside(&self, private: &Path) -> Vec<u32> {
        self.rows
            .iter()
            .filter(|(_, info)| !info.zombie && profile_argument(&info.command, private).is_some())
            .map(|(pid, _)| *pid)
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

/// Whether `argument` is one whole argument of `command`.
///
/// A process listing joins arguments with spaces, so an argument that itself
/// contains a space cannot be matched and is never claimed.
pub fn has_argument(command: &str, argument: &str) -> bool {
    !argument.is_empty()
        && !argument.contains(char::is_whitespace)
        && command.split_whitespace().any(|word| word == argument)
}

/// The `--user-data-dir=<path>` argument of `command` whose path lies strictly
/// inside `private`, a directory the run created for itself.
///
/// The path is compared component by component, so `/x/t2` is not inside
/// `/x/t`, and a path with `.` or `..` in it is refused outright. A path that
/// only mentions the directory, as a file being viewed would, is not an
/// argument of this form and does not match.
pub fn profile_argument<'a>(command: &'a str, private: &Path) -> Option<&'a str> {
    if !private.is_absolute() || private.parent().is_none() {
        return None;
    }
    command.split_whitespace().find(|word| {
        word.strip_prefix("--user-data-dir=").is_some_and(|value| {
            // Judged on the text as written. Path parsing would quietly drop
            // a `.` segment, and nothing here resolves a `..` one.
            let plain = value.strip_prefix('/').is_some_and(|rest| {
                rest.split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")
            });
            let path = Path::new(value);
            plain && path != private && path.starts_with(private)
        })
    })
}

/// The directory named by an argument [`profile_argument`] returned.
pub fn profile_path(argument: &str) -> Option<PathBuf> {
    argument.strip_prefix("--user-data-dir=").map(PathBuf::from)
}

/// The file names of the executables that `pids` are running, for a report.
///
/// Only the name is returned: no directory and no arguments, because the
/// processes asked about are not the benchmark's and their command lines are
/// not its to record. Characters outside letters, digits, `.`, `_`, and `-`
/// are replaced.
#[cfg(unix)]
pub fn executable_names(pids: &[u32]) -> io::Result<BTreeMap<u32, String>> {
    if pids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let list: Vec<String> = pids.iter().map(u32::to_string).collect();
    let mut ps = helper("ps")?;
    ps.args(["-ww", "-o", "pid=,comm=", "-p", &list.join(",")]);
    let listing = run(&mut ps, HELPER_DEADLINE)?;
    // `ps -p` exits non-zero when a listed process has already gone.
    if listing.timed_out || listing.stdio_held_open || listing.read_failed {
        return Err(io::Error::other("ps failed or timed out"));
    }
    Ok(listing.stdout.lines().filter_map(executable_name).collect())
}

/// The file names of the executables that `pids` are running, for a report.
#[cfg(not(unix))]
pub fn executable_names(_pids: &[u32]) -> io::Result<BTreeMap<u32, String>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process listing is implemented for Unix only",
    ))
}

/// Parses one `pid comm` row into a process ID and a sanitized file name.
#[cfg(any(unix, test))]
fn executable_name(row: &str) -> Option<(u32, String)> {
    let row = row.trim();
    let (pid, path) = row.split_once(char::is_whitespace)?;
    let name = path.trim().rsplit('/').next()?;
    let safe: String = name
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some((pid.parse().ok()?, safe)).filter(|(_, name)| !name.is_empty())
}

/// Which of `owned` may be signalled according to `table`.
///
/// A process is selected only when its identity still matches a live row and
/// `still_ours` accepts what that row shows it running now. Returns the
/// process IDs selected and how many recorded identities were left alone.
pub fn select_targets(
    table: &ProcessTable,
    owned: &BTreeSet<Identity>,
    still_ours: &dyn Fn(&Identity, &ProcessInfo) -> bool,
) -> (Vec<u32>, usize) {
    let targets: Vec<u32> = owned
        .iter()
        .filter(|identity| {
            table.is_alive(identity)
                && table
                    .get(identity.pid)
                    .is_some_and(|info| still_ours(identity, info))
        })
        .map(|identity| identity.pid)
        .collect();
    let left_alone = owned.len() - targets.len();
    (targets, left_alone)
}

/// The result of [`kill_verified`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KillReport {
    /// Processes that were signalled.
    pub signalled: usize,
    /// Recorded identities that no longer matched, or whose proof of ownership
    /// no longer held, and were left alone.
    pub left_alone: usize,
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

/// Force-kills the members of `owned` that a fresh and complete process
/// listing shows to be the same processes still running what made them the
/// benchmark's own, then confirms within `confirm` that they have gone.
///
/// Needs a [`KillPermit`]. Fails without signalling anything when the
/// listing cannot be read in full. Between the listing and the signal there
/// is a short window that no check from outside the kernel can close.
#[cfg(unix)]
pub fn kill_verified(
    _permit: &KillPermit,
    owned: &BTreeSet<Identity>,
    still_ours: &dyn Fn(&Identity, &ProcessInfo) -> bool,
    confirm: Duration,
) -> io::Result<KillReport> {
    let table = ProcessTable::capture()?;
    let (targets, left_alone) = select_targets(&table, owned, still_ours);
    let mut report = KillReport {
        signalled: targets.len(),
        left_alone,
        ..KillReport::default()
    };
    if targets.is_empty() {
        report.signal_ok = true;
        return Ok(report);
    }
    let ids: Vec<String> = targets.iter().map(u32::to_string).collect();
    // A process may exit between the listing and the signal, which makes
    // `kill` report failure. The confirmation below is what decides.
    report.signal_ok = helper_status(helper("kill")?.arg("-KILL").args(&ids))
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

/// Force-kills verified processes. Unsupported where no process listing
/// exists, because ownership cannot be verified there.
#[cfg(not(unix))]
pub fn kill_verified(
    _permit: &KillPermit,
    _owned: &BTreeSet<Identity>,
    _still_ours: &dyn Fn(&Identity, &ProcessInfo) -> bool,
    _confirm: Duration,
) -> io::Result<KillReport> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "verified cleanup is implemented for Unix only",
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
";

    /// What a person might run beside a benchmark: programs that mention the
    /// run's private paths without being part of the run.
    const BYSTANDERS: &str = "\
    1     0   1200 Ss   Sun Dec 20 23:25:54 2026     /sbin/launchd
   10     1    900 S    Mon Dec 21 12:20:00 2026     /usr/bin/tail -f /tmp/sb-run/a0/w/log
   11     1   2100 S    Mon Dec 21 12:20:01 2026     /usr/bin/vi /tmp/sb-run/a0/t/profile-1/Preferences
   12     1   2100 S    Mon Dec 21 12:20:02 2026     /usr/bin/grep -r --user-data-dir=/tmp/sb-run/a0/t/profile-1 notes
   13     1  80000 S    Mon Dec 21 12:20:03 2026     /Apps/Browser --user-data-dir=/tmp/sb-run/a0/t/profile-1
";

    fn id(pid: u32, started: &str) -> Identity {
        Identity {
            pid,
            started: started.to_owned(),
        }
    }

    fn table(listing: &str) -> ProcessTable {
        ProcessTable::parse(listing).expect("listing")
    }

    /// The ownership test the scenario layer uses for a browser process.
    fn runs_profile(_: &Identity, info: &ProcessInfo) -> bool {
        profile_argument(&info.command, Path::new("/tmp/sb-run/a0")).is_some()
    }

    #[test]
    fn parses_rows_with_start_times_and_commands_that_contain_spaces() {
        let table = table(LISTING);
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
    fn a_listing_with_a_bad_row_is_not_a_table() {
        // A missing row would read as a process that has gone, so one row
        // that does not parse spoils the whole observation.
        for damaged in [
            format!("{LISTING}broken line\n"),
            format!("{LISTING}  300     1   10 S    Mon Dec 21 12:14:25\n"),
            format!("{LISTING}  300     1   10 S    Mon Dec 21 12:14:25 20\n"),
            format!("{LISTING}  300     x   10 S    Mon Dec 21 12:14:25 2026 /bin/x\n"),
            // The same process twice.
            format!("{LISTING}  100     1   10 S    Mon Dec 21 12:14:25 2026 /bin/x\n"),
            String::new(),
            "\n\n".to_owned(),
        ] {
            assert!(ProcessTable::parse(&damaged).is_err(), "{damaged:?}");
        }
        // Blank lines between rows are not rows.
        assert!(ProcessTable::parse(&format!("\n{LISTING}\n")).is_ok());
    }

    #[test]
    fn tree_contains_descendants_with_their_identities() {
        let table = table(LISTING);
        let tree: Vec<u32> = table.tree(100).into_iter().map(|i| i.pid).collect();
        assert_eq!(tree, vec![100, 101, 102]);
        assert!(table.tree(999).is_empty());
        assert_eq!(table.rss_kb(&table.tree(101)), 130_000);
    }

    #[test]
    fn an_argument_is_matched_whole_or_not_at_all() {
        let command = "/Apps/Browser --type=gpu --user-data-dir=/tmp/sb-run/a0/t/p1 --x";
        assert!(has_argument(command, "--user-data-dir=/tmp/sb-run/a0/t/p1"));
        assert!(!has_argument(command, "--user-data-dir=/tmp/sb-run/a0/t/p"));
        assert!(!has_argument(command, "/tmp/sb-run/a0/t/p1"));
        assert!(!has_argument(command, ""));
        assert!(!has_argument(
            command,
            "--type=gpu --user-data-dir=/tmp/sb-run/a0/t/p1"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_argument_must_lie_strictly_inside_the_private_directory() {
        fn found(command: &str) -> Option<&str> {
            profile_argument(command, Path::new("/tmp/sb-run/a0"))
        }
        assert_eq!(
            found("/b --user-data-dir=/tmp/sb-run/a0/t/p1 --headless"),
            Some("--user-data-dir=/tmp/sb-run/a0/t/p1")
        );
        assert_eq!(
            profile_path("--user-data-dir=/tmp/sb-run/a0/t/p1"),
            Some(PathBuf::from("/tmp/sb-run/a0/t/p1"))
        );
        // A sibling whose name only starts the same way.
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a01/t/p1"), None);
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a0-old/p"), None);
        // The private directory itself, another run, and a relative path.
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a0"), None);
        assert_eq!(found("/b --user-data-dir=/tmp/sb-other/a0/t/p1"), None);
        assert_eq!(found("/b --user-data-dir=tmp/sb-run/a0/t/p1"), None);
        // Climbing back out of the private directory.
        assert_eq!(
            found("/b --user-data-dir=/tmp/sb-run/a0/../../../etc"),
            None
        );
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a0/./t/p1"), None);
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a0//t/p1"), None);
        assert_eq!(found("/b --user-data-dir=/tmp/sb-run/a0/t/p1/"), None);
        // A path that is mentioned but is not this argument.
        assert_eq!(found("/usr/bin/vi /tmp/sb-run/a0/t/p1/Preferences"), None);
        assert_eq!(found("/b --profile=/tmp/sb-run/a0/t/p1"), None);
        // No usable private directory: claim nothing.
        assert_eq!(
            profile_argument("/b --user-data-dir=/x/p", Path::new("/")),
            None
        );
        assert_eq!(
            profile_argument("/b --user-data-dir=/x/p", Path::new("x")),
            None
        );
    }

    #[test]
    fn programs_that_only_mention_the_runs_paths_are_never_selected() {
        // None of these was ever observed beneath a daemon of the run, so
        // none is in the owned set, whatever its command line says.
        let table = table(BYSTANDERS);
        let owned = BTreeSet::new();
        assert_eq!(select_targets(&table, &owned, &runs_profile), (vec![], 0));
        // Only Unix listings have supported absolute profile paths.
        let carrying: Vec<u32> = [10, 11, 12, 13]
            .into_iter()
            .filter(|pid| runs_profile(&id(*pid, ""), table.get(*pid).expect("row")))
            .collect();
        #[cfg(unix)]
        assert_eq!(carrying, vec![12, 13]);
        #[cfg(not(unix))]
        assert!(carrying.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn processes_using_a_directory_are_found_for_observation() {
        let table = table(BYSTANDERS);
        assert_eq!(
            table.using_profiles_inside(Path::new("/tmp/sb-run")),
            vec![12, 13]
        );
        assert!(
            table
                .using_profiles_inside(Path::new("/tmp/sb-ru"))
                .is_empty()
        );
        assert!(
            table
                .using_profiles_inside(Path::new("/tmp/sb-other"))
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_now_runs_another_program_is_left_alone() {
        // Process 13 was owned. It has since started another program without
        // its ID or start time changing.
        let owned: BTreeSet<Identity> = [id(13, "Mon Dec 21 12:20:03 2026")].into();
        assert_eq!(
            select_targets(&table(BYSTANDERS), &owned, &runs_profile),
            (vec![13], 0)
        );
        let after_exec = BYSTANDERS.replace(
            "/Apps/Browser --user-data-dir=/tmp/sb-run/a0/t/profile-1",
            "/Applications/Mail.app/Contents/MacOS/Mail",
        );
        assert_eq!(
            select_targets(&table(&after_exec), &owned, &runs_profile),
            (vec![], 1)
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn unsupported_process_observation_grants_no_authority() {
        let private = Path::new(r"C:\scratch\a0");
        assert_eq!(
            profile_argument(r"browser --user-data-dir=C:\scratch\a0\p", private),
            None
        );
        let owned = [id(13, "Mon Dec 21 12:20:03 2026")].into();
        assert_eq!(
            select_targets(&table(BYSTANDERS), &owned, &runs_profile),
            (vec![], 1)
        );
        assert_eq!(
            ProcessTable::capture().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let result = kill_verified(
            &KillPermit::for_disposable_runner(),
            &BTreeSet::new(),
            &runs_profile,
            Duration::ZERO,
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn a_reused_or_missing_process_id_is_not_selected() {
        let table = table(LISTING);
        let always = |_: &Identity, _: &ProcessInfo| true;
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
        assert_eq!(select_targets(&table, &owned, &always), (vec![101], 3));
    }

    #[test]
    fn a_bystander_running_the_same_executable_is_not_owned() {
        let table = table(LISTING);
        let always = |_: &Identity, _: &ProcessInfo| true;
        // 100 and 200 run the same binary. Only 100 was recorded as ours.
        let owned: BTreeSet<Identity> = table.tree(100);
        let (targets, _) = select_targets(&table, &owned, &always);
        assert!(targets.contains(&100) && !targets.contains(&200));
    }

    #[test]
    fn executable_names_carry_no_directory_and_no_arguments() {
        assert_eq!(
            executable_name(
                "  412 /Users/someone/Library/Application Support/Vendor/Updater.app/Contents/MacOS/Vendor Updater"
            ),
            Some((412, "Vendor_Updater".to_owned()))
        );
        assert_eq!(executable_name("7 sleep"), Some((7, "sleep".to_owned())));
        assert_eq!(executable_name("x sleep"), None);
        assert_eq!(executable_name("7"), None);
    }

    #[test]
    fn the_credential_prompt_check_looks_at_executables_only() {
        let listing = format!(
            "{LISTING}  300     1   10 S    Mon Dec 21 12:14:25 2026 /System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent\n"
        );
        assert!(table(&listing).any_executable_ends_with("/SecurityAgent"));
        assert!(!table(LISTING).any_executable_ends_with("/SecurityAgent"));
        let mention = format!(
            "{LISTING}  300     1   10 S    Mon Dec 21 12:14:25 2026 /usr/bin/man /x/SecurityAgent\n"
        );
        assert!(!table(&mention).any_executable_ends_with("/SecurityAgent"));
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;

        fn sh(script: &str) -> Command {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        }

        const PERMIT: KillPermit = KillPermit(());

        #[test]
        fn captures_output_exit_status_and_end_of_file() {
            let outcome = run(
                &mut sh("echo out; echo err >&2; exit 3"),
                Duration::from_secs(10),
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(3));
            assert!(!outcome.timed_out && !outcome.stdio_held_open && !outcome.ok());
            assert!(!outcome.read_failed);
            assert_eq!(
                (outcome.stdout.as_str(), outcome.stderr.as_str()),
                ("out\n", "err\n")
            );
            assert_eq!((outcome.stdout_bytes, outcome.stderr_bytes), (4, 4));
            assert!(outcome.eof.is_some());
            assert!(outcome.caller_complete().expect("complete") >= outcome.wall);
            assert_eq!(outcome.ended.duration_since(outcome.started), outcome.wall);
        }

        #[test]
        fn kills_a_command_that_overruns_and_reaps_it() {
            let started = Instant::now();
            let outcome = run(
                &mut sh("echo begun; exec sleep 30"),
                Duration::from_millis(300),
            )
            .expect("run");
            assert!(outcome.timed_out && !outcome.unreaped && !outcome.ok());
            assert_eq!(outcome.exit, None);
            assert_eq!(outcome.stdout, "begun\n");
            assert_eq!(outcome.wall, Duration::from_millis(300));
            assert!(started.elapsed() < Duration::from_secs(8));
        }

        /// Runs a command that starts a background member of its group and
        /// overruns. Returns whether that member outlived the deadline. The
        /// member ends by itself after a few seconds either way.
        fn member_survives(permit: Option<&KillPermit>) -> bool {
            let dir = std::env::temp_dir().join(format!(
                "snap-group-{}-{}",
                std::process::id(),
                permit.is_some()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");
            let done = dir.join("done");
            // The member writes a file when it finishes on its own. A killed
            // member never writes it. No process ID is used to find out.
            let script = format!(
                "(sleep 2; : > '{}') >/dev/null 2>&1 & exec sleep 30",
                done.display()
            );
            let outcome = run_contained(
                &mut sh(&script),
                Duration::from_millis(300),
                Duration::from_millis(300),
                permit,
            )
            .expect("run");
            assert!(outcome.timed_out);
            thread::sleep(Duration::from_millis(3200));
            let survived = done.exists();
            let _ = std::fs::remove_dir_all(&dir);
            survived
        }

        #[test]
        fn without_a_permit_only_the_command_itself_is_killed() {
            assert!(
                member_survives(None),
                "a process the command started was signalled"
            );
        }

        #[test]
        fn with_a_permit_the_deadline_kills_the_whole_process_group() {
            assert!(
                !member_survives(Some(&PERMIT)),
                "a group member outlived the kill"
            );
        }

        #[test]
        fn pipes_held_open_by_a_descendant_are_reported_and_not_ok() {
            let started = Instant::now();
            let outcome = run_contained(
                &mut sh("sleep 3 & echo started"),
                Duration::from_secs(10),
                Duration::from_millis(300),
                None,
            )
            .expect("run");
            assert_eq!(outcome.exit, Some(0));
            assert!(outcome.stdio_held_open && outcome.eof.is_none() && !outcome.ok());
            assert_eq!(outcome.caller_complete(), None);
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
        fn kill_verified_signals_only_what_is_still_proven_and_confirms() {
            // Three processes this test starts and holds. Handles, not process
            // IDs, end the two that must survive.
            let spawn = |tag: &str| {
                Command::new("/bin/sh")
                    .args(["-c", "exec sleep 30", tag])
                    .spawn()
                    .expect("spawn")
            };
            let (mut victim, mut unproven, mut bystander) =
                (spawn("victim"), spawn("unproven"), spawn("bystander"));
            let table = ProcessTable::capture().expect("ps");
            let owned: BTreeSet<Identity> = [
                table.identity(victim.id()).expect("victim listed"),
                table.identity(unproven.id()).expect("unproven listed"),
                // The bystander's ID with a start time that is not its own.
                Identity {
                    pid: bystander.id(),
                    started: "Thu Jan  1 00:00:00 1970".to_owned(),
                },
            ]
            .into();
            let victim_id = victim.id();
            let proven = move |identity: &Identity, _: &ProcessInfo| identity.pid == victim_id;

            let report =
                kill_verified(&PERMIT, &owned, &proven, Duration::from_secs(5)).expect("kill");
            assert_eq!((report.signalled, report.left_alone), (1, 2));
            assert!(report.confirmed(), "{report:?}");
            assert!(reap(&mut victim, Duration::from_secs(5)).is_some());
            for child in [&mut unproven, &mut bystander] {
                assert!(
                    child.try_wait().expect("try_wait").is_none(),
                    "a process without proof was signalled"
                );
                child.kill().expect("end own child");
                assert!(reap(child, Duration::from_secs(5)).is_some());
            }
        }

        #[test]
        fn kill_verified_with_nothing_alive_signals_nothing() {
            let always = |_: &Identity, _: &ProcessInfo| true;
            let owned: BTreeSet<Identity> = [Identity {
                pid: std::process::id(),
                started: "Thu Jan  1 00:00:00 1970".to_owned(),
            }]
            .into();
            let report =
                kill_verified(&PERMIT, &owned, &always, Duration::from_secs(1)).expect("kill");
            assert_eq!((report.signalled, report.left_alone), (0, 1));
            assert!(report.confirmed());
        }

        #[test]
        fn lists_this_process_with_a_start_time_and_names_its_executable() {
            let table = ProcessTable::capture().expect("ps");
            let me = table.identity(std::process::id()).expect("listed");
            assert_eq!(me.started.split_whitespace().count(), 5);
            assert!(table.is_alive(&me));
            let names = executable_names(&[std::process::id()]).expect("names");
            let name = names.get(&std::process::id()).expect("own name");
            assert!(!name.contains('/') && !name.contains(' '), "{name}");
        }
    }
}
