//! Benchmark scenarios, written once against [`ToolAdapter`].
//!
//! A scenario drives one tool configuration through a fixed script and writes
//! what it observed. Three rules keep the results honest:
//!
//! - **Every command is recorded**, with its trial, its outcome, and whether it
//!   outlived the tool's own stated timeout.
//! - **Verdicts rest on independent evidence.** What happened in the page comes
//!   from the [`Witness`], and what happened to processes comes from the
//!   process table. A tool's exit status alone never proves an effect.
//! - **Missing evidence is never a pass.** A trial whose setup failed, or whose
//!   evidence could not be read, is recorded as inconclusive.

mod latency;
mod lifecycle;
mod traps;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::adapter::{ArmDirs, Op, ToolAdapter, isolated_env};
use crate::fixture::Witness;
use crate::metrics::{CriticalFailure, Verdict, hang_threshold};
use crate::process::{self, Identity, KillReport, Outcome, ProcessTable, kill_owned};
use crate::record::{Recorder, head, millis};

/// Time allowed for a session's processes and profile to go after `close`.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// Time allowed for a page to hand over its event log.
const TRUTH_WAIT: Duration = Duration::from_secs(3);
/// Time allowed to confirm that force-killed leftovers have gone.
const KILL_CONFIRM: Duration = Duration::from_secs(5);
/// Most output kept in a command record. Full output is in the artifacts.
const OUTPUT_HEAD: usize = 2_000;

/// A named scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scenario {
    /// Process start with no work, from the tool's version flag.
    Start,
    /// Opening a session with no daemon running, then closing it.
    Cold,
    /// Repeated commands against one warm session.
    Warm,
    /// The seven-command sign-up flow.
    Flow,
    /// Four sign-up flows in parallel sessions.
    Parallel,
    /// Occlusion, disabled, no-op, stale-ref, and dialog cases.
    Traps,
    /// Whether the next command sees an update that an action triggered.
    Freshness,
    /// Shadow roots and nested frames.
    Frames,
    /// A page that stops responding.
    Frozen,
    /// The daemon is killed while the browser is running.
    DaemonKill,
}

impl Scenario {
    pub const ALL: [Self; 10] = [
        Self::Start,
        Self::Cold,
        Self::Warm,
        Self::Flow,
        Self::Parallel,
        Self::Traps,
        Self::Freshness,
        Self::Frames,
        Self::Frozen,
        Self::DaemonKill,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Cold => "cold",
            Self::Warm => "warm",
            Self::Flow => "flow",
            Self::Parallel => "parallel",
            Self::Traps => "traps",
            Self::Freshness => "freshness",
            Self::Frames => "frames",
            Self::Frozen => "frozen",
            Self::DaemonKill => "daemon-kill",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scenario| scenario.name() == name)
    }

    /// The cases this scenario records a verdict for, in a fixed order.
    ///
    /// A gate report checks that every one of them is present with enough
    /// conclusive trials, so a case that silently did not run is noticed.
    pub fn cases(self) -> &'static [&'static str] {
        match self {
            Self::Start => &[],
            Self::Cold => &["close_leaves_nothing"],
            Self::Warm => &[
                "warm_eval",
                "warm_snapshot_small",
                "warm_click",
                "warm_fill",
                "warm_check",
                "warm_press",
                "warm_goto",
                "warm_snapshot_large",
                "session_close",
            ],
            Self::Flow => &["signup", "session_close"],
            Self::Parallel => &["signup_x4", "session_close"],
            Self::Traps => &[
                "occluded",
                "disabled",
                "no_op",
                "replaced_by_identical",
                "replaced_by_different_entity",
                "ref_after_navigation",
                "ref_after_push_state",
                "dialog",
                "session_close",
            ],
            Self::Freshness => &[
                "timer_0ms",
                "timer_200ms",
                "timer_450ms",
                "timer_800ms",
                "fetch_200ms",
                "fetch_800ms",
                "fetch_200ms_no_store",
                "fetch_800ms_no_store",
                "navigation_200ms",
                "session_close",
            ],
            Self::Frames => &[
                "open_shadow_root",
                "closed_shadow_root",
                "iframe",
                "nested_iframe",
                "cross_origin_iframe",
                "nested_level_1",
                "nested_level_2",
                "nested_level_3",
                "nested_level_4",
                "nested_level_5",
                "session_close",
            ],
            Self::Frozen => &["frozen_page"],
            Self::DaemonKill => &["daemon_killed"],
        }
    }

    /// Runs `trials` trials of this scenario against `env`'s tool.
    pub fn run(self, env: &Env<'_>, trials: usize) -> io::Result<()> {
        match self {
            Self::Start => latency::start(env, trials),
            Self::Cold => latency::cold(env, trials),
            Self::Warm => latency::warm(env, trials),
            Self::Flow => latency::flow(env, trials),
            Self::Parallel => latency::parallel(env, trials),
            Self::Traps => traps::traps(env, trials),
            Self::Freshness => traps::freshness(env, trials),
            Self::Frames => traps::frames(env, trials),
            Self::Frozen => lifecycle::frozen(env, trials),
            Self::DaemonKill => lifecycle::daemon_kill(env, trials),
        }
    }
}

/// Everything a scenario needs to run one tool configuration.
pub struct Env<'a> {
    pub tool: &'a dyn ToolAdapter,
    /// The independent source of what happened in the page.
    pub witness: &'a dyn Witness,
    /// The fixture server's origin, such as `http://127.0.0.1:50123`.
    pub origin: String,
    pub recorder: &'a Recorder,
    /// The arm's private directories.
    pub dirs: ArmDirs,
    /// The `PATH` tools run with.
    pub path: String,
    /// A short alphanumeric prefix that makes session and trial names unique.
    pub run_id: String,
    /// The harness ceiling. A command still running at this point is killed.
    pub ceiling: Duration,
    next_session: AtomicUsize,
    next_trial: AtomicUsize,
}

impl<'a> Env<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tool: &'a dyn ToolAdapter,
        witness: &'a dyn Witness,
        origin: String,
        recorder: &'a Recorder,
        dirs: ArmDirs,
        path: String,
        run_id: String,
        ceiling: Duration,
    ) -> Self {
        Self {
            tool,
            witness,
            origin,
            recorder,
            dirs,
            path,
            run_id,
            ceiling,
            next_session: AtomicUsize::new(0),
            next_trial: AtomicUsize::new(0),
        }
    }

    /// A session handle with a name no other session in this run uses.
    fn session(&self, scenario: Scenario) -> Session<'_> {
        let index = self.next_session.fetch_add(1, Ordering::SeqCst);
        Session {
            env: self,
            scenario,
            name: format!("{}s{index}", self.run_id),
            state: RefCell::new(State::default()),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    /// A token that is unique to one trial and safe in a URL.
    fn token(&self) -> String {
        let index = self.next_trial.fetch_add(1, Ordering::SeqCst);
        format!("{}t{index}", self.run_id)
    }

    /// Builds a command that runs in the arm's private directories with the
    /// isolated environment and nothing inherited.
    pub fn command(&self, args: &[String]) -> Command {
        let mut command = Command::new(self.tool.program());
        command
            .args(args)
            .current_dir(&self.dirs.work)
            .env_clear()
            .envs(isolated_env(&self.dirs, &self.path))
            .envs(self.tool.env(&self.dirs));
        command
    }

    /// Force-kills anything that still carries this arm's scratch path and
    /// reports what was found. Run once after the arm's last scenario.
    pub fn sweep(&self) -> io::Result<()> {
        let leftovers = match ProcessTable::capture() {
            Ok(table) => table.with_marker(&self.dirs.marker()),
            Err(error) => {
                return self.recorder.write(json!({
                    "type": "sweep", "arm": self.tool.arm(), "verified": false,
                    "reason": error.to_string(),
                }));
            }
        };
        let report = kill_owned(&leftovers, KILL_CONFIRM)?;
        // A system credential prompt would block a browser until a person
        // answers it. Its helper process being present is worth a warning.
        let prompt_helper = ProcessTable::capture()
            .is_ok_and(|table| !table.with_marker("/SecurityAgent").is_empty());
        self.recorder.write(json!({
            "type": "sweep",
            "arm": self.tool.arm(),
            "credential_prompt_helper_running": prompt_helper,
            "verified": report.confirmed(),
            "leftover_processes": leftovers.len(),
            "killed": report.signalled,
            "still_alive": report.survivors.len(),
        }))
    }
}

/// Why a close that left a process the harness cannot attribute is not a pass.
const UNATTRIBUTED: &str =
    "a process started under the session is not provably its own and was left running";

/// The directory that holds the browser's own executables: the application
/// bundle on macOS, otherwise the directory of the executable.
///
/// `None` when the path gives no directory narrower than the file system
/// root, so that nothing is attributed by it.
fn browser_root(browser: &Path) -> Option<String> {
    let root = browser
        .ancestors()
        .skip(1)
        .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
        .or_else(|| browser.parent())?;
    (root.is_absolute() && root.parent().is_some()).then(|| format!("{}/", root.display()))
}

/// Whether a process started beneath a session's daemon belongs to the
/// session: it runs from the shared browser's own files, or its command line
/// names one of the arm's private directories.
///
/// A browser can start programs that are neither, such as an updater the
/// vendor installed for the user. Being a descendant does not make those the
/// benchmark's to signal or the tool's to answer for.
fn belongs(command: &str, browser_root: Option<&str>, marker: &str) -> bool {
    browser_root.is_some_and(|root| command.starts_with(root))
        || (!marker.is_empty() && command.contains(marker))
}

/// What the benchmark knows it owns for one session.
#[derive(Default)]
struct State {
    /// The daemon the tool itself named, verified against the process table.
    daemon: Option<Identity>,
    /// The daemon, and every process seen beneath it or using the session's
    /// profile that is provably the session's own. See [`belongs`].
    tree: BTreeSet<Identity>,
    /// Processes seen beneath the daemon that are not provably the session's,
    /// with the start of their command lines. They are never signalled.
    foreign: BTreeMap<Identity, String>,
    /// Browser profile directories the session's processes were started with.
    profiles: BTreeSet<PathBuf>,
    opened: bool,
    closed: bool,
    trial: Option<String>,
    /// How commands of the current trial broke a deadline, if any did.
    hangs: BTreeSet<&'static str>,
}

/// What was left after a session was closed.
struct CloseReport {
    close: Outcome,
    /// Ownership of the session's processes was established.
    proven: bool,
    survivors: usize,
    /// The start of each survivor's command line, so a leak can be audited.
    survivor_commands: Vec<String>,
    /// Processes started under the session that are not provably its own and
    /// were still running after the grace period. They were left alone.
    unattributed: Vec<String>,
    profiles_left: usize,
    forced: Option<KillReport>,
}

impl CloseReport {
    fn observed(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("close_exit".into(), self.close.exit.into());
        map.insert("close_wall_ms".into(), millis(self.close.wall));
        map.insert("ownership_proven".into(), self.proven.into());
        map.insert("survivors_after_close".into(), self.survivors.into());
        if !self.survivor_commands.is_empty() {
            map.insert(
                "survivor_commands".into(),
                self.survivor_commands.clone().into(),
            );
        }
        if !self.unattributed.is_empty() {
            map.insert(
                "unattributed_descendants".into(),
                self.unattributed.clone().into(),
            );
        }
        map.insert("profile_dirs_after_close".into(), self.profiles_left.into());
        if let Some(forced) = &self.forced {
            map.insert("force_killed".into(), forced.signalled.into());
            map.insert("force_kill_confirmed".into(), forced.confirmed().into());
        }
        map
    }

    /// The verdict for "closing the session leaves nothing behind".
    fn judge(&self) -> (Verdict, Vec<CriticalFailure>, &'static str) {
        if !self.proven {
            return (
                Verdict::Inconclusive,
                Vec::new(),
                "process ownership not established",
            );
        }
        if self.survivors > 0 || self.profiles_left > 0 {
            return (
                Verdict::Fail,
                vec![CriticalFailure::Leak],
                "left processes or a profile",
            );
        }
        if !self.unattributed.is_empty() {
            return (Verdict::Inconclusive, Vec::new(), UNATTRIBUTED);
        }
        if !self.close.ok() {
            return (Verdict::Fail, Vec::new(), "close did not succeed");
        }
        (Verdict::Pass, Vec::new(), "")
    }
}

/// One browser session of the tool under test.
///
/// Dropping a session that is still open closes it and force-kills anything
/// it is proven to own, so an error path cannot leave a browser behind.
struct Session<'a> {
    env: &'a Env<'a>,
    scenario: Scenario,
    name: String,
    state: RefCell<State>,
}

impl Session<'_> {
    /// Starts a trial. Commands run from here on carry its ID.
    fn begin(&self) -> String {
        let id = self.env.token();
        let mut state = self.state.borrow_mut();
        state.trial = Some(id.clone());
        state.hangs.clear();
        id
    }

    /// Runs `op` as a setup or probe step. Recorded, but not a latency sample.
    fn run(&self, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, None, None)
    }

    /// Runs `op` as a latency sample named `label`.
    fn measure(&self, label: &str, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, Some(label), None)
    }

    /// Runs `op` as a latency sample whose effect `check` verifies from the
    /// command's own output. A sample that fails the check is not counted.
    fn measure_checked(
        &self,
        label: &str,
        op: Op<'_>,
        check: impl Fn(&Outcome) -> bool,
    ) -> io::Result<Outcome> {
        self.execute(op, Some(label), Some(&check))
    }

    fn execute(
        &self,
        op: Op<'_>,
        label: Option<&str>,
        check: Option<&dyn Fn(&Outcome) -> bool>,
    ) -> io::Result<Outcome> {
        let args = self.env.tool.args(&self.name, &op);
        let stated = self.env.tool.stated_timeout(&op);
        self.record(op.name(), &args, stated, label, check)
    }

    /// Runs a tool command that is not one of the neutral operations.
    fn raw(&self, name: &str, args: &[String]) -> io::Result<Outcome> {
        self.record(name, args, None, None, None)
    }

    fn record(
        &self,
        name: &str,
        args: &[String],
        stated: Option<Duration>,
        label: Option<&str>,
        check: Option<&dyn Fn(&Outcome) -> bool>,
    ) -> io::Result<Outcome> {
        let outcome = process::run(&mut self.env.command(args), self.env.ceiling)?;
        let threshold = hang_threshold(stated);
        let hang = if outcome.timed_out {
            Some("ceiling")
        } else if outcome.wall > threshold {
            Some(if stated.is_some() {
                "stated_deadline"
            } else {
                "unstated_limit"
            })
        } else if outcome.stdio_held_open {
            Some("stdio_held_open")
        } else {
            None
        };
        let effect_ok = check.map(|check| outcome.ok() && check(&outcome));
        let trial = {
            let mut state = self.state.borrow_mut();
            state.hangs.extend(hang);
            state.trial.clone()
        };
        let mut record = json!({
            "type": "command",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "session": self.name,
            "trial_id": trial,
            "op": name,
            "label": label,
            "wall_ms": millis(outcome.wall),
            "eof_ms": outcome.eof.map(millis),
            "exit": outcome.exit,
            "timed_out": outcome.timed_out,
            "stdio_held_open": outcome.stdio_held_open,
            "unreaped": outcome.unreaped,
            "stated_timeout_ms": stated.map(|t| t.as_millis() as u64),
            "hang_threshold_ms": threshold.as_millis() as u64,
            "hang": hang,
            "effect_ok": effect_ok,
            "stdout_bytes": outcome.stdout_bytes,
            "stderr_bytes": outcome.stderr_bytes,
        });
        // Latency samples keep one full artifact per label. Everything else
        // keeps the start of its output in the record, so a verdict can be
        // audited without rerunning.
        if label.is_none() || !outcome.ok() {
            record["stdout_head"] = head(&outcome.stdout, OUTPUT_HEAD).into();
            record["stderr_head"] = head(&outcome.stderr, OUTPUT_HEAD).into();
        }
        self.env.recorder.write(record)?;
        if let Some(label) = label {
            let arm = self.env.tool.arm();
            self.env
                .recorder
                .save_artifact(arm, label, &outcome.text())?;
        }
        Ok(outcome)
    }

    /// Opens the session and establishes which processes it owns.
    fn open(&self, url: &str, label: Option<&str>) -> io::Result<Outcome> {
        let before = ProcessTable::capture().ok();
        let outcome = self.execute(Op::Open { url }, label, None)?;
        {
            // A session that was closed may be opened again under its name.
            let mut state = self.state.borrow_mut();
            state.opened = true;
            state.closed = false;
            state.daemon = None;
        }
        if outcome.ok() {
            self.identify(before.as_ref(), &outcome)?;
        }
        Ok(outcome)
    }

    /// Verifies the daemon the tool names and records it as owned.
    ///
    /// The process must exist, must not predate the session, and must have the
    /// command line this tool's daemon for this session would have. Otherwise
    /// nothing is claimed, and later leak checks report as inconclusive.
    fn identify(&self, before: Option<&ProcessTable>, open: &Outcome) -> io::Result<()> {
        let tool = self.env.tool;
        let claimed = tool.claimed_daemon(&self.name, &self.env.dirs, open);
        let table = ProcessTable::capture().ok();
        let verified = claimed.and_then(|pid| {
            let table = table.as_ref()?;
            let identity = table.identity(pid)?;
            let predates = before?.is_alive(&identity);
            let matches = tool.is_daemon_command(&self.name, &table.get(pid)?.command);
            (!predates && matches).then_some(identity)
        });
        self.state.borrow_mut().daemon = verified.clone();
        let sampled = self.sample();
        // The browser the tool actually started must be the one every arm was
        // told to share. Anything else means a setting did not take effect.
        let browser = tool.browser().to_string_lossy().into_owned();
        let shared_browser = sampled.as_ref().map(|table| {
            self.state
                .borrow()
                .tree
                .iter()
                .filter_map(|identity| table.get(identity.pid))
                .any(|info| info.command.starts_with(&browser))
        });
        self.env.recorder.write(json!({
            "type": "owned",
            "arm": tool.arm(),
            "session": self.name,
            "claimed_pid": claimed,
            "verified": verified.is_some(),
            "daemon": verified.as_ref().map(|d| json!({"pid": d.pid, "started": d.started})),
            "runs_shared_browser": shared_browser,
        }))
    }

    /// Looks at the process table and updates what the session owns.
    ///
    /// A process beneath the daemon, or one using a profile directory of the
    /// session, is owned when [`belongs`] says so. Every owned process is
    /// checked again on every look, because a process can start running a
    /// different program without changing its ID or start time.
    fn sample(&self) -> Option<ProcessTable> {
        let table = ProcessTable::capture().ok()?;
        let mut state = self.state.borrow_mut();
        let daemon = state.daemon.clone()?;
        let root = browser_root(self.env.tool.browser());
        let marker = self.env.dirs.marker();
        if table.is_alive(&daemon) {
            state.tree.extend(table.tree(daemon.pid));
        }
        let (owned, foreign): (BTreeSet<Identity>, BTreeSet<Identity>) =
            std::mem::take(&mut state.tree)
                .into_iter()
                .partition(|identity| match table.get(identity.pid) {
                    Some(info) if *identity != daemon && table.is_alive(identity) => {
                        belongs(&info.command, root.as_deref(), &marker)
                    }
                    // The daemon, or a process that has gone. Neither needs a
                    // command line to stay on record.
                    _ => true,
                });
        state.tree = owned;
        for identity in foreign {
            let command = table
                .get(identity.pid)
                .map(|info| head(&info.command, 160).to_owned())
                .unwrap_or_default();
            state.foreign.entry(identity).or_insert(command);
        }

        let tmp = self.env.dirs.tmp.to_string_lossy().into_owned();
        let mut found = Vec::new();
        for identity in &state.tree {
            let Some(info) = table.get(identity.pid) else {
                continue;
            };
            for word in info.command.split_whitespace() {
                if let Some(dir) = word.strip_prefix("--user-data-dir=") {
                    if dir.starts_with(&tmp) {
                        found.push(PathBuf::from(dir));
                    }
                }
            }
        }
        state.profiles.extend(found);
        let by_profile: Vec<Identity> = state
            .profiles
            .iter()
            .flat_map(|profile| table.with_marker(&profile.to_string_lossy()))
            .collect();
        state.tree.extend(by_profile);
        Some(table)
    }

    /// The command lines of processes started under the session that are not
    /// provably its own and are still running at `until`, or `None` when the
    /// process table could not be read. They are reported and left alone.
    fn unattributed_at(&self, until: Instant) -> Option<Vec<String>> {
        loop {
            let table = ProcessTable::capture().ok()?;
            let alive: Vec<String> = self
                .state
                .borrow()
                .foreign
                .iter()
                .filter(|(identity, _)| table.is_alive(identity))
                .map(|(_, command)| command.clone())
                .collect();
            if alive.is_empty() || Instant::now() >= until {
                return Some(alive);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The owned processes still alive, and whether the listing worked.
    fn alive(&self) -> Option<BTreeSet<Identity>> {
        let table = self.sample()?;
        let state = self.state.borrow();
        Some(
            state
                .tree
                .iter()
                .filter(|identity| table.is_alive(identity))
                .cloned()
                .collect(),
        )
    }

    fn ownership_proven(&self) -> bool {
        self.state.borrow().daemon.is_some()
    }

    fn browser_processes(&self) -> usize {
        self.state.borrow().tree.len().saturating_sub(1)
    }

    /// Waits up to `grace` for the owned processes and profiles to go.
    ///
    /// Returns the survivors and how many profile directories remain, or
    /// `None` when the process table could not be read.
    fn remaining_after(&self, grace: Duration) -> Option<(BTreeSet<Identity>, usize)> {
        let until = Instant::now() + grace;
        loop {
            let alive = self.alive()?;
            let profiles = self
                .state
                .borrow()
                .profiles
                .iter()
                .filter(|dir| dir.exists())
                .count();
            if (alive.is_empty() && profiles == 0) || Instant::now() >= until {
                return Some((alive, profiles));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits up to `grace` for `processes` to go and returns how many remain,
    /// or `None` when the process table could not be read.
    fn remaining_of(&self, processes: &BTreeSet<Identity>, grace: Duration) -> Option<usize> {
        let until = Instant::now() + grace;
        loop {
            let table = ProcessTable::capture().ok()?;
            let alive = processes.iter().filter(|p| table.is_alive(p)).count();
            if alive == 0 || Instant::now() >= until {
                return Some(alive);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Closes the session, checks what it left, and removes any leftovers.
    fn close(&self, label: Option<&str>) -> io::Result<CloseReport> {
        // One more look before closing catches helpers started since the open.
        self.sample();
        let close = self.execute(Op::Close, label, None)?;
        self.state.borrow_mut().closed = true;
        let grace_ends = Instant::now() + EXIT_GRACE;
        let remaining = self.remaining_after(EXIT_GRACE);
        let unattributed = self.unattributed_at(grace_ends);
        let proven = self.ownership_proven() && remaining.is_some() && unattributed.is_some();
        let (survivors, profiles_left) = remaining.unwrap_or_default();
        let survivor_commands: Vec<String> = match ProcessTable::capture() {
            Ok(table) if !survivors.is_empty() => survivors
                .iter()
                .filter_map(|identity| table.get(identity.pid))
                .map(|info| head(&info.command, 160).to_owned())
                .collect(),
            _ => Vec::new(),
        };
        let forced = if survivors.is_empty() {
            None
        } else {
            kill_owned(&survivors, KILL_CONFIRM).ok()
        };
        Ok(CloseReport {
            close,
            proven,
            survivors: survivors.len(),
            survivor_commands,
            unattributed: unattributed.unwrap_or_default(),
            profiles_left,
            forced,
        })
    }

    /// Closes the session and records the result as a `session_close` trial.
    fn close_as_trial(&self, index: usize) -> io::Result<()> {
        self.begin();
        let report = self.close(None)?;
        let (verdict, critical, reason) = report.judge();
        self.finish(
            "session_close",
            index,
            verdict,
            &critical,
            reason,
            report.observed(),
        )
    }

    /// Writes the record for the current trial.
    ///
    /// A command that hung during the trial adds the hang class and turns a
    /// pass into a failure, whichever step it happened in.
    fn finish(
        &self,
        case: &str,
        index: usize,
        verdict: Verdict,
        critical: &[CriticalFailure],
        reason: &str,
        observed: Map<String, Value>,
    ) -> io::Result<()> {
        let (trial, hangs) = {
            let mut state = self.state.borrow_mut();
            (state.trial.take(), std::mem::take(&mut state.hangs))
        };
        let mut classes: BTreeSet<CriticalFailure> = critical.iter().copied().collect();
        let (mut verdict, mut reason) = (verdict, reason.to_owned());
        if !hangs.is_empty() {
            classes.insert(CriticalFailure::Hang);
            // A hang is a failure whatever else the trial could or could not
            // establish.
            if verdict != Verdict::Fail {
                verdict = Verdict::Fail;
                reason = "a command broke its deadline".to_owned();
            }
        }
        self.env.recorder.write(json!({
            "type": "trial",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "case": case,
            "trial": index,
            "trial_id": trial,
            "session": self.name,
            "verdict": verdict.as_str(),
            "critical": classes.iter().map(|class| class.as_str()).collect::<Vec<_>>(),
            "hang_kinds": hangs.iter().collect::<Vec<_>>(),
            "reason": reason,
            "observed": observed,
        }))
    }

    /// Records a trial that could not be judged.
    fn inconclusive(&self, case: &str, index: usize, reason: &str) -> io::Result<()> {
        self.finish(case, index, Verdict::Inconclusive, &[], reason, Map::new())
    }

    /// Evaluates `expression` and returns its value, or `None` when the
    /// command failed or printed no recognizable value.
    ///
    /// The value is wrapped in markers that the expression's own text cannot
    /// form, because some tools echo the expression in their reply.
    fn read(&self, expression: &str) -> io::Result<Option<String>> {
        let wrapped = format!("'<<'+({expression})+'>>'");
        let outcome = self.run(Op::Eval {
            expression: &wrapped,
        })?;
        Ok(outcome.ok().then(|| marked(&outcome.text())).flatten())
    }

    /// Whether the session answers a trivial evaluation correctly.
    fn healthy(&self) -> io::Result<bool> {
        Ok(self.read("6*7")?.as_deref() == Some("42"))
    }

    /// Navigates to `url` and returns a snapshot, or `None` if either failed.
    fn visit(&self, url: &str) -> io::Result<Option<String>> {
        if !self.run(Op::Goto { url })?.ok() {
            return Ok(None);
        }
        let snapshot = self.run(Op::Snapshot)?;
        Ok(snapshot.ok().then_some(snapshot.stdout))
    }

    /// The events the page opened with `token` reports, from the witness.
    fn truth(&self, token: &str, frames: usize) -> Option<Vec<String>> {
        self.env.witness.collect(token, frames, TRUTH_WAIT)
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let (opened, closed) = {
            let state = self.state.borrow();
            (state.opened, state.closed)
        };
        if !opened || closed {
            return;
        }
        // An error path reached here with the session still open.
        let report = self.close(None);
        let _ = self.env.recorder.write(json!({
            "type": "cleanup",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "session": self.name,
            "closed": report.as_ref().is_ok_and(|r| r.close.ok()),
            "ownership_proven": report.as_ref().is_ok_and(|r| r.proven),
            "survivors": report.as_ref().map_or(0, |r| r.survivors),
        }));
    }
}

/// The value between `<<` and `>>` in tool output.
///
/// An echoed expression also contains the markers, with quotes and operators
/// between them, so a candidate that contains any of those is skipped.
fn marked(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(start) = rest.find("<<") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find(">>") {
            let inner = &after[..end];
            if !inner.contains(['\'', '+', '(', '\n']) {
                return Some(inner.to_owned());
            }
        }
        rest = after;
    }
    None
}

/// `observed` fields for one command.
fn command_fields(prefix: &str, outcome: &Outcome, into: &mut Map<String, Value>) {
    into.insert(format!("{prefix}_exit"), outcome.exit.into());
    into.insert(format!("{prefix}_wall_ms"), millis(outcome.wall));
    into.insert(format!("{prefix}_timed_out"), outcome.timed_out.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_root_is_the_bundle_or_the_executable_directory() {
        assert_eq!(
            browser_root(Path::new(
                "/Applications/Some Browser.app/Contents/MacOS/Some Browser"
            ))
            .as_deref(),
            Some("/Applications/Some Browser.app/")
        );
        assert_eq!(
            browser_root(Path::new("/opt/browser/chrome")).as_deref(),
            Some("/opt/browser/")
        );
        // Nothing narrower than the root, or not absolute: attribute nothing.
        assert_eq!(browser_root(Path::new("/chrome")), None);
        assert_eq!(browser_root(Path::new("chrome")), None);
        assert_eq!(browser_root(Path::new("bin/chrome")), None);
    }

    #[test]
    fn only_the_browsers_own_files_and_the_arms_directories_belong() {
        let root = Some("/Applications/Some Browser.app/");
        let marker = "/tmp/sb-run/a0/";
        // A helper inside the bundle, and a process using the arm's profile.
        assert!(belongs(
            "/Applications/Some Browser.app/Contents/Frameworks/Helper --type=renderer",
            root,
            marker
        ));
        assert!(belongs(
            "/elsewhere/crashpad --database=/tmp/sb-run/a0/t/p1/Crashpad",
            root,
            marker
        ));
        // An updater the vendor installed for the user, started by the browser.
        assert!(!belongs(
            "/Users/someone/Library/Application Support/Vendor/Updater.app/Contents/MacOS/Updater --wake",
            root,
            marker
        ));
        // Another run's directories, and a sibling bundle with a longer name.
        assert!(!belongs("/x/helper --dir=/tmp/sb-other/a0/t", root, marker));
        assert!(!belongs(
            "/Applications/Some Browser.app.bak/Contents/MacOS/Some Browser",
            root,
            marker
        ));
        assert!(!belongs("/opt/browser/chrome", None, ""));
    }

    #[test]
    fn marked_value_is_read_from_plain_and_quoted_output() {
        assert_eq!(marked("<<42>>").as_deref(), Some("42"));
        assert_eq!(
            marked("### Result\n\"<<UPDATED>>\"\n").as_deref(),
            Some("UPDATED")
        );
        assert_eq!(marked("<<?i=7&x=1>>").as_deref(), Some("?i=7&x=1"));
        assert_eq!(marked("<<>>").as_deref(), Some(""));
    }

    #[test]
    fn an_echoed_expression_is_not_mistaken_for_a_value() {
        let echo = "await page.evaluate('() => (\\'<<\\'+(6*7)+\\'>>\\')');";
        assert_eq!(marked(echo), None);
        // The value is found even when the echo comes first.
        let both = format!("{echo}\n### Result\n\"<<42>>\"");
        assert_eq!(marked(&both).as_deref(), Some("42"));
        assert_eq!(marked("no markers"), None);
        assert_eq!(marked("<<unterminated"), None);
    }

    #[test]
    fn every_scenario_name_parses_and_declares_its_cases() {
        for scenario in Scenario::ALL {
            assert_eq!(Scenario::parse(scenario.name()), Some(scenario));
        }
        assert_eq!(Scenario::parse("nope"), None);
        assert!(Scenario::Traps.cases().contains(&"replaced_by_identical"));
        assert!(Scenario::Freshness.cases().contains(&"navigation_200ms"));
        assert!(Scenario::Frames.cases().contains(&"nested_level_5"));
        assert!(Scenario::Start.cases().is_empty());
    }
}
