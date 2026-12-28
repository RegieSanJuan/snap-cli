//! Benchmark scenarios, written once against [`ToolAdapter`].
//!
//! A scenario drives one tool configuration through a fixed script and writes
//! what it observed. These rules keep the results honest:
//!
//! - **Every command is recorded**, with its trial, its outcome, and whether it
//!   outlived the tool's own stated timeout.
//! - **Verdicts rest on independent evidence.** What happened in the page comes
//!   from the [`Witness`], and what happened to processes comes from the
//!   process table. A tool's exit status alone never proves an effect.
//! - **Missing evidence is never a pass.** A trial whose setup failed, or whose
//!   evidence could not be read, is recorded as inconclusive.
//! - **The benchmark observes.** It counts what a session leaves behind and
//!   stops nothing, unless the caller holds a [`KillPermit`] for a machine
//!   that is thrown away after the run. The scenarios that must kill a
//!   process do not run without one.
//!
//! A process belongs to a session only when it is the daemon the tool named,
//! verified, or when it was seen beneath such a process and runs with a
//! browser profile inside the arm's private directories, as one exact
//! argument. Everything else a session starts is counted as unattributed and
//! is never signalled.

mod edges;
mod latency;
mod lifecycle;
mod traps;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::adapter::{ArmDirs, Op, ToolAdapter, isolated_env};
use crate::fixture::Witness;
use crate::metrics::{CriticalFailure, Verdict, hang_threshold};
use crate::process::{
    self, Identity, KillPermit, KillReport, Outcome, ProcessInfo, ProcessTable, STDIO_GRACE,
    executable_names, has_argument, kill_verified, profile_argument, profile_path,
};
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
    Bfcache,
    ClientKill,
    Late,
    Navigation,
    LongSession,
}

impl Scenario {
    pub const ALL: [Self; 15] = [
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
        Self::Bfcache,
        Self::ClientKill,
        Self::Late,
        Self::Navigation,
        Self::LongSession,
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
            Self::Bfcache => "bfcache",
            Self::ClientKill => "client-kill",
            Self::Late => "late",
            Self::Navigation => "navigation",
            Self::LongSession => "long-session",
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
            Self::Start => &["version_reported"],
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
            Self::Bfcache => &["back_restore", "forward_restore", "session_close"],
            Self::ClientKill => &["client_killed", "session_close"],
            Self::Late => &["late_element", "session_close"],
            Self::Navigation => &["slow_navigation", "refused_navigation", "session_close"],
            Self::LongSession => &["overlong_name", "session_close"],
        }
    }

    /// Whether the scenario has to stop a process to do its work or to clean
    /// up after the failure it provokes. Such a scenario runs only for a
    /// caller that holds a [`KillPermit`].
    pub fn needs_kill_permit(self) -> bool {
        matches!(self, Self::Frozen | Self::DaemonKill | Self::ClientKill)
    }

    /// The latency operations this scenario measures. A probe is a command
    /// that is expected to be refused, timed for how long the refusal takes.
    fn samples(self) -> Vec<(String, bool)> {
        let plain = |labels: &[&str]| labels.iter().map(|l| ((*l).to_owned(), false)).collect();
        match self {
            Self::Start => plain(&["start"]),
            Self::Cold => plain(&["cold_open", "close"]),
            Self::Warm => self
                .cases()
                .iter()
                .filter(|case| **case != SESSION_CLOSE)
                .map(|case| ((*case).to_owned(), false))
                .collect(),
            Self::Flow | Self::Parallel => plain(&latency::FLOW_LABELS),
            Self::Freshness => self
                .cases()
                .iter()
                .filter(|case| **case != SESSION_CLOSE)
                .map(|case| (format!("click_{case}"), false))
                .collect(),
            Self::Frozen => vec![
                ("frozen_snapshot".to_owned(), true),
                ("frozen_eval".to_owned(), true),
            ],
            Self::Traps
            | Self::Frames
            | Self::DaemonKill
            | Self::Bfcache
            | Self::ClientKill
            | Self::Late
            | Self::Navigation
            | Self::LongSession => Vec::new(),
        }
    }

    /// What a complete run of `trials` trials records: how many trials of
    /// each case, and how many attempts of each latency operation.
    ///
    /// A gate report checks a run against this, so a case that silently did
    /// not run, ran twice, or ran under another name is noticed.
    pub fn plan(self, trials: usize) -> Plan {
        let per_session = match self {
            Self::Parallel => trials * latency::PARALLEL_SESSIONS,
            _ => trials,
        };
        let cases = self
            .cases()
            .iter()
            .map(|case| {
                let count = match (self, *case) {
                    (Self::Start | Self::Warm, _) => Count::Exactly(1),
                    // A trap that leaves the session unusable makes the
                    // scenario start a new one, which adds a close.
                    (Self::Traps, SESSION_CLOSE) => Count::AtLeast(1),
                    (Self::Freshness | Self::Frames, SESSION_CLOSE) => Count::Exactly(1),
                    _ => Count::Exactly(per_session),
                };
                ((*case).to_owned(), count)
            })
            .collect();
        let samples = self
            .samples()
            .into_iter()
            .map(|(label, probe)| (label, per_session, probe))
            .collect();
        Plan { cases, samples }
    }

    /// Runs `trials` trials of this scenario against `env`'s tool.
    ///
    /// A scenario that needs a permit the caller does not hold records every
    /// one of its trials as inconclusive and starts nothing.
    pub fn run(self, env: &Env<'_>, trials: usize) -> io::Result<()> {
        if self.needs_kill_permit() && env.permit.is_none() {
            return env.skip(self, trials, NEEDS_PERMIT);
        }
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
            Self::Bfcache
            | Self::ClientKill
            | Self::Late
            | Self::Navigation
            | Self::LongSession => edges::run(self, env, trials),
        }
    }
}

/// The case every session records when it is closed between trials.
pub const SESSION_CLOSE: &str = "session_close";
/// Why a scenario that must stop a process did not run.
pub const NEEDS_PERMIT: &str = "this scenario stops processes and runs only on a disposable runner";

/// How many trials of a case a complete run records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Exactly(usize),
    AtLeast(usize),
}

/// What a complete run of one scenario records. See [`Scenario::plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub cases: Vec<(String, Count)>,
    /// Label, planned attempts, and whether the operation is a probe.
    pub samples: Vec<(String, usize, bool)>,
}

/// Why a process is a session's own. Checked again, against a fresh listing,
/// every time the process is counted and before it is ever signalled.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Proof {
    /// The tool named this process as the daemon of this session, it did not
    /// predate the session, and it runs that daemon's command line.
    Daemon { session: String },
    /// The process was seen beneath an owned process and runs with exactly
    /// this browser profile argument, inside the arm's private directories.
    Profile(String),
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
    /// Held only on a machine that is thrown away after the run. Without it
    /// the benchmark stops nothing but its own overrunning commands.
    pub permit: Option<KillPermit>,
    next_session: AtomicUsize,
    next_trial: AtomicUsize,
    /// Every process a session of this arm proved it owned.
    ledger: Mutex<BTreeMap<Identity, Proof>>,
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
            permit: None,
            next_session: AtomicUsize::new(0),
            next_trial: AtomicUsize::new(0),
            ledger: Mutex::new(BTreeMap::new()),
        }
    }

    /// Allows this arm to stop the processes it proves it owns.
    pub fn with_permit(mut self, permit: Option<KillPermit>) -> Self {
        self.permit = permit;
        self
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

    /// Whether `info` still shows what made a process this arm's own.
    fn still_ours(&self, proof: &Proof, info: &ProcessInfo) -> bool {
        match proof {
            Proof::Daemon { session } => self.tool.is_daemon_command(session, &info.command),
            Proof::Profile(argument) => has_argument(&info.command, argument),
        }
    }

    /// Records every planned trial of `scenario` as inconclusive.
    fn skip(&self, scenario: Scenario, trials: usize, reason: &str) -> io::Result<()> {
        for (case, count) in scenario.plan(trials).cases {
            let (Count::Exactly(count) | Count::AtLeast(count)) = count;
            for trial in 0..count {
                self.recorder.write(json!({
                    "type": "trial",
                    "arm": self.tool.arm(),
                    "scenario": scenario.name(),
                    "case": case,
                    "trial": trial,
                    "trial_id": self.token(),
                    "session": null,
                    "verdict": Verdict::Inconclusive.as_str(),
                    "critical": [],
                    "hang_kinds": [],
                    "reason": reason,
                    "effects_confirmed": {},
                    "observed": {},
                }))?;
            }
        }
        Ok(())
    }

    /// Looks, after the arm's last scenario, for processes its sessions
    /// proved they owned and that are still running, and records the result.
    ///
    /// With a permit the leftovers are stopped. Without one they are only
    /// counted. Returns whether the arm is confirmed to have left nothing.
    pub fn finish_arm(&self) -> io::Result<bool> {
        let ledger = self
            .ledger
            .lock()
            .map(|ledger| ledger.clone())
            .unwrap_or_default();
        let proven = |identity: &Identity, info: &ProcessInfo| {
            ledger
                .get(identity)
                .is_some_and(|proof| self.still_ours(proof, info))
        };
        let owned: BTreeSet<Identity> = ledger.keys().cloned().collect();
        let look = || {
            ProcessTable::capture().map(|table| {
                let (alive, _) = process::select_targets(&table, &owned, &proven);
                // A system credential prompt would block a browser until a person
                // answers it. Its helper process being present is worth a warning.
                (
                    alive.len(),
                    table.any_executable_ends_with("/SecurityAgent"),
                )
            })
        };
        let (leftover, prompt) = match look() {
            Ok(seen) => seen,
            Err(error) => {
                self.recorder.write(json!({
                    "type": "arm_end", "arm": self.tool.arm(), "verified": false,
                    "reason": error.to_string(),
                }))?;
                return Ok(false);
            }
        };
        let killed = match &self.permit {
            Some(permit) if leftover > 0 => {
                kill_verified(permit, &owned, &proven, KILL_CONFIRM).ok()
            }
            _ => None,
        };
        let still_alive = match &killed {
            Some(_) => look().map(|(alive, _)| alive).ok(),
            None => Some(leftover),
        };
        self.recorder.write(json!({
            "type": "arm_end",
            "arm": self.tool.arm(),
            "verified": still_alive.is_some(),
            "leftover_processes": leftover,
            "killed": killed.as_ref().map_or(0, |report| report.signalled),
            "still_alive": still_alive,
            "credential_prompt_helper_running": prompt,
        }))?;
        Ok(still_alive == Some(0))
    }
}

/// Why a close that left a process the harness cannot attribute is not a pass.
const UNATTRIBUTED: &str =
    "a process started under the session is not provably its own and was left running";

/// How `outcome` broke a deadline, if it did.
///
/// The time that counts is the time until a caller reading the output to its
/// end could go on, which is the later of the exit and end-of-file.
fn hang_kind(outcome: &Outcome, stated: Option<Duration>) -> Option<&'static str> {
    let threshold = hang_threshold(stated);
    let late = if stated.is_some() {
        "stated_deadline"
    } else {
        "unstated_limit"
    };
    if outcome.timed_out {
        Some("ceiling")
    } else if outcome.wall > threshold {
        Some(late)
    } else {
        match outcome.caller_complete() {
            None => Some("stdio_held_open"),
            Some(complete) if complete > threshold => Some(late),
            Some(_) => None,
        }
    }
}

/// The events in `after` that follow those in `before`, when `after` is the
/// same log grown longer. `None` when it is not, which means the document was
/// replaced in between and nothing can be said about the order of events.
fn since<'a>(before: &[String], after: &'a [String]) -> Option<&'a [String]> {
    after.starts_with(before).then(|| &after[before.len()..])
}

/// What the benchmark knows about one session.
#[derive(Default)]
struct State {
    /// The daemon the tool itself named, verified against the process table.
    daemon: Option<Identity>,
    /// The daemon and every process proven to be the session's own.
    owned: BTreeMap<Identity, Proof>,
    /// Processes seen beneath an owned process without proof of their own.
    /// They are counted and never signalled.
    foreign: BTreeSet<Identity>,
    /// Browser profile directories the session's processes were started with.
    profiles: BTreeSet<PathBuf>,
    /// A look at the process table failed since the session was opened, so a
    /// process may have come and gone unseen.
    blind: bool,
    opened: bool,
    closed: bool,
    trial: Option<String>,
    /// How commands since the last finished trial broke a deadline.
    hangs: BTreeSet<&'static str>,
    /// For each latency operation of the current trial, whether its effect
    /// was confirmed by evidence other than the tool's exit status.
    effects: BTreeMap<String, bool>,
}

/// What was left after a session was closed. Nothing has been stopped.
struct CloseReport {
    close: Outcome,
    /// Ownership of the session's processes was established and every look
    /// at the process table since the session opened succeeded.
    proven: bool,
    /// Owned processes still running at the end of the grace period.
    survivors: usize,
    /// File names of the executables of processes started under the session
    /// that are not provably its own and were still running then.
    unattributed: Vec<String>,
    profiles_left: usize,
    /// How long the benchmark went on looking after the close returned: the
    /// grace period, plus what its own process listings took.
    observed_for: Duration,
}

impl CloseReport {
    fn observed(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("close_exit".into(), self.close.exit.into());
        map.insert("close_wall_ms".into(), millis(self.close.wall));
        map.insert("ownership_proven".into(), self.proven.into());
        map.insert("survivors_after_close".into(), self.survivors.into());
        if !self.unattributed.is_empty() {
            map.insert(
                "unattributed_descendants".into(),
                self.unattributed.clone().into(),
            );
        }
        map.insert("profile_dirs_after_close".into(), self.profiles_left.into());
        map.insert("observed_after_close_ms".into(), millis(self.observed_for));
        map
    }

    /// Nothing provably the session's own was left.
    fn clean(&self) -> bool {
        self.survivors == 0 && self.profiles_left == 0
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
        if !self.clean() {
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
/// Dropping a session that is still open closes it with the tool's own
/// command, so an error path does not leave a browser behind by omission.
struct Session<'a> {
    env: &'a Env<'a>,
    scenario: Scenario,
    name: String,
    state: RefCell<State>,
}

impl Session<'_> {
    /// Starts a trial. Commands run from here on carry its ID.
    ///
    /// A deadline broken by a command since the last finished trial stays on
    /// record and counts against this one, so a hang between trials is never
    /// dropped.
    fn begin(&self) -> String {
        let id = self.env.token();
        let mut state = self.state.borrow_mut();
        state.trial = Some(id.clone());
        state.effects.clear();
        id
    }

    /// States whether the effects of this trial's samples of `labels` were
    /// confirmed by evidence other than the tool's exit status. A sample whose
    /// trial does not say `true` for its label is not reported as latency.
    fn confirm_effects(&self, labels: &[&str], confirmed: bool) {
        let mut state = self.state.borrow_mut();
        for label in labels {
            state.effects.insert((*label).to_owned(), confirmed);
        }
    }

    /// Runs `op` as a setup or probe step. Recorded, but not a latency sample.
    fn run(&self, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, None, false, None)
    }

    /// Runs `op` as a latency sample named `label`.
    fn measure(&self, label: &str, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, Some(label), false, None)
    }

    /// Runs `op` as a latency sample whose own output `check` also judges.
    fn measure_checked(
        &self,
        label: &str,
        op: Op<'_>,
        check: &dyn Fn(&Outcome) -> bool,
    ) -> io::Result<Outcome> {
        self.execute(op, Some(label), false, Some(check))
    }

    /// Runs `op` as a probe named `label`: a command expected to be refused,
    /// timed for how long the refusal takes.
    fn probe(&self, label: &str, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, Some(label), true, None)
    }

    fn execute(
        &self,
        op: Op<'_>,
        label: Option<&str>,
        probe: bool,
        check: Option<&dyn Fn(&Outcome) -> bool>,
    ) -> io::Result<Outcome> {
        let args = self.env.tool.args(&self.name, &op);
        let stated = self.env.tool.stated_timeout(&op);
        self.record(op.name(), &args, stated, label, probe, check)
    }

    /// Runs a tool command that is not one of the neutral operations.
    fn raw(&self, name: &str, args: &[String]) -> io::Result<Outcome> {
        self.record(name, args, None, None, false, None)
    }

    fn record(
        &self,
        name: &str,
        args: &[String],
        stated: Option<Duration>,
        label: Option<&str>,
        probe: bool,
        check: Option<&dyn Fn(&Outcome) -> bool>,
    ) -> io::Result<Outcome> {
        let outcome = process::run_contained(
            &mut self.env.command(args),
            self.env.ceiling,
            STDIO_GRACE,
            self.env.permit.as_ref(),
        )?;
        self.write_command(name, stated, label, probe, check, outcome)
    }

    fn write_command(
        &self,
        name: &str,
        stated: Option<Duration>,
        label: Option<&str>,
        probe: bool,
        check: Option<&dyn Fn(&Outcome) -> bool>,
        outcome: Outcome,
    ) -> io::Result<Outcome> {
        let hang = hang_kind(&outcome, stated);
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
            "probe": probe,
            "wall_ms": millis(outcome.wall),
            "eof_ms": outcome.eof.map(millis),
            "caller_complete_ms": outcome.caller_complete().map(millis),
            "exit": outcome.exit,
            "timed_out": outcome.timed_out,
            "stdio_held_open": outcome.stdio_held_open,
            "read_failed": outcome.read_failed,
            "unreaped": outcome.unreaped,
            "stated_timeout_ms": stated.map(|t| t.as_millis() as u64),
            "hang_threshold_ms": hang_threshold(stated).as_millis() as u64,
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
        let outcome = self.execute(Op::Open { url }, label, false, None)?;
        {
            // A session that was closed may be opened again under its name.
            let mut state = self.state.borrow_mut();
            state.opened = true;
            state.closed = false;
            state.daemon = None;
            state.blind = before.is_none();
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
            let alive = table.is_alive(&identity);
            let matches = tool.is_daemon_command(&self.name, &table.get(pid)?.command);
            (alive && !predates && matches).then_some(identity)
        });
        {
            let mut state = self.state.borrow_mut();
            state.daemon = verified.clone();
            if let Some(daemon) = verified.clone() {
                let session = self.name.clone();
                state.owned.insert(daemon, Proof::Daemon { session });
            }
        }
        let sampled = self.sample();
        // The browser the tool actually started must be the one every arm was
        // told to share. Anything else means a setting did not take effect.
        let browser = tool.browser().to_string_lossy().into_owned();
        let shared_browser = sampled.as_ref().map(|table| {
            let state = self.state.borrow();
            state
                .owned
                .iter()
                .filter(|(_, proof)| matches!(proof, Proof::Profile(_)))
                .filter_map(|(identity, _)| table.get(identity.pid))
                .any(|info| {
                    info.command
                        .strip_prefix(&browser)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
                })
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
    /// Everything already owned is checked against its proof again, because a
    /// process can start running another program without its ID or start time
    /// changing. Then every process beneath an owned one is sorted: owned when
    /// it runs with a profile inside the arm's directories, otherwise
    /// unattributed. Returns `None`, and remembers the gap, when the table
    /// could not be read in full.
    fn sample(&self) -> Option<ProcessTable> {
        let env = self.env;
        let mut state = self.state.borrow_mut();
        let Ok(table) = ProcessTable::capture() else {
            state.blind = true;
            return None;
        };
        let lost: Vec<Identity> = state
            .owned
            .iter()
            .filter(|(identity, proof)| {
                table.is_alive(identity)
                    && !table
                        .get(identity.pid)
                        .is_some_and(|info| env.still_ours(proof, info))
            })
            .map(|(identity, _)| identity.clone())
            .collect();
        for identity in lost {
            state.owned.remove(&identity);
            if state.daemon.as_ref() == Some(&identity) {
                state.daemon = None;
            }
            state.foreign.insert(identity);
        }

        let roots: Vec<u32> = state
            .owned
            .keys()
            .filter(|identity| table.is_alive(identity))
            .map(|identity| identity.pid)
            .collect();
        for identity in roots.into_iter().flat_map(|root| table.tree(root)) {
            if state.owned.contains_key(&identity) {
                continue;
            }
            let Some(info) = table.get(identity.pid).filter(|info| !info.zombie) else {
                continue;
            };
            match profile_argument(&info.command, &env.dirs.root) {
                Some(argument) => {
                    state.profiles.extend(profile_path(argument));
                    state.foreign.remove(&identity);
                    state
                        .owned
                        .insert(identity, Proof::Profile(argument.to_owned()));
                }
                None => {
                    state.foreign.insert(identity);
                }
            }
        }
        if let Ok(mut ledger) = env.ledger.lock() {
            ledger.extend(state.owned.iter().map(|(i, p)| (i.clone(), p.clone())));
        }
        Some(table)
    }

    /// The owned processes still running what makes them owned, or `None`
    /// when the process table could not be read.
    fn alive(&self) -> Option<BTreeSet<Identity>> {
        let table = self.sample()?;
        let state = self.state.borrow();
        Some(
            state
                .owned
                .keys()
                .filter(|identity| table.is_alive(identity))
                .cloned()
                .collect(),
        )
    }

    /// The owned processes other than the daemon, as last seen.
    fn browser_identities(&self) -> BTreeSet<Identity> {
        let state = self.state.borrow();
        state
            .owned
            .iter()
            .filter(|(_, proof)| matches!(proof, Proof::Profile(_)))
            .map(|(identity, _)| identity.clone())
            .collect()
    }

    fn ownership_proven(&self) -> bool {
        let state = self.state.borrow();
        state.daemon.is_some() && !state.blind
    }

    /// Waits until `until` for the owned processes and profiles to go.
    ///
    /// Returns the survivors and how many profile directories remain, or
    /// `None` when the process table could not be read.
    fn remaining_at(&self, until: Instant) -> Option<(BTreeSet<Identity>, usize)> {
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

    /// Waits until `until` for `processes`, which this session owns, to go.
    /// Returns how many are still running what made them owned, or `None`
    /// when the process table could not be read.
    fn remaining_of(&self, processes: &BTreeSet<Identity>, until: Instant) -> Option<usize> {
        loop {
            let alive = self.alive()?;
            let left = processes.intersection(&alive).count();
            if left == 0 || Instant::now() >= until {
                return Some(left);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The executable names of processes started under the session that are
    /// not provably its own and are still running at `until`, or `None` when
    /// that could not be established. They are reported and left alone.
    fn unattributed_at(&self, until: Instant) -> Option<Vec<String>> {
        loop {
            let table = ProcessTable::capture().ok()?;
            let alive: Vec<u32> = self
                .state
                .borrow()
                .foreign
                .iter()
                .filter(|identity| table.is_alive(identity))
                .map(|identity| identity.pid)
                .collect();
            if alive.is_empty() {
                return Some(Vec::new());
            }
            if Instant::now() >= until {
                // Only the executable's file name is kept. The command line of
                // a process that is not the benchmark's is not its to record.
                let names = executable_names(&alive).ok()?;
                return Some(
                    alive
                        .iter()
                        .map(|pid| names.get(pid).cloned().unwrap_or_else(|| "unknown".into()))
                        .collect(),
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Closes the session with the tool's own command and observes what is
    /// left when the grace period ends. Stops nothing.
    fn close(&self, label: Option<&str>) -> io::Result<CloseReport> {
        // One more look before closing catches helpers started since the open.
        self.sample();
        let close = self.execute(Op::Close, label, false, None)?;
        self.state.borrow_mut().closed = true;
        let closed_at = close.ended;
        let grace_ends = closed_at + EXIT_GRACE;
        let remaining = self.remaining_at(grace_ends);
        let unattributed = self.unattributed_at(grace_ends);
        let proven = self.ownership_proven() && remaining.is_some() && unattributed.is_some();
        let (survivors, profiles_left) = remaining.unwrap_or_default();
        Ok(CloseReport {
            close,
            proven,
            survivors: survivors.len(),
            unattributed: unattributed.unwrap_or_default(),
            profiles_left,
            observed_for: closed_at.elapsed(),
        })
    }

    /// Stops what the session still provably owns. Does nothing, and returns
    /// `None`, without a permit.
    ///
    /// Each process is checked against a fresh listing and against its proof
    /// immediately before the signal.
    fn settle(&self) -> Option<KillReport> {
        let permit = self.env.permit.as_ref()?;
        let owned = self.state.borrow().owned.clone();
        let identities: BTreeSet<Identity> = owned.keys().cloned().collect();
        let proven = |identity: &Identity, info: &ProcessInfo| {
            owned
                .get(identity)
                .is_some_and(|proof| self.env.still_ours(proof, info))
        };
        kill_verified(permit, &identities, &proven, KILL_CONFIRM).ok()
    }

    /// Kills the session's verified daemon and nothing else. Returns `None`
    /// without a permit, without a verified daemon, or when the process table
    /// could not be read.
    fn kill_daemon(&self) -> Option<KillReport> {
        let permit = self.env.permit.as_ref()?;
        let daemon = self.state.borrow().daemon.clone()?;
        let proven = |_: &Identity, info: &ProcessInfo| {
            self.env.tool.is_daemon_command(&self.name, &info.command)
        };
        kill_verified(permit, &BTreeSet::from([daemon]), &proven, KILL_CONFIRM).ok()
    }

    /// Closes the session and records the result as a `session_close` trial.
    fn close_as_trial(&self, index: usize) -> io::Result<()> {
        self.begin();
        let report = self.close(None)?;
        let (verdict, critical, reason) = report.judge();
        let mut observed = report.observed();
        if let Some(forced) = self.settle() {
            observed.insert("force_killed".into(), forced.signalled.into());
            observed.insert("force_kill_confirmed".into(), forced.confirmed().into());
        }
        self.finish(SESSION_CLOSE, index, verdict, &critical, reason, observed)
    }

    /// Writes the record for the current trial.
    ///
    /// A command that broke a deadline since the last finished trial adds the
    /// hang class and turns a pass into a failure, whichever step it was.
    fn finish(
        &self,
        case: &str,
        index: usize,
        verdict: Verdict,
        critical: &[CriticalFailure],
        reason: &str,
        observed: Map<String, Value>,
    ) -> io::Result<()> {
        let (trial, hangs, effects) = {
            let mut state = self.state.borrow_mut();
            (
                state.trial.take(),
                std::mem::take(&mut state.hangs),
                std::mem::take(&mut state.effects),
            )
        };
        let mut classes: BTreeSet<CriticalFailure> = critical.iter().copied().collect();
        let (mut verdict, mut reason) = (verdict, reason.to_owned());
        if !hangs.is_empty() {
            classes.insert(CriticalFailure::Hang);
        }
        // A critical failure is a failure whatever else the trial could or
        // could not establish.
        if !classes.is_empty() && verdict != Verdict::Fail {
            verdict = Verdict::Fail;
            reason = if hangs.is_empty() {
                "a critical failure was observed".to_owned()
            } else {
                "a command broke its deadline".to_owned()
            };
        }
        self.env.recorder.write(json!({
            "type": "trial",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "case": case,
            "trial": index,
            "trial_id": trial.unwrap_or_else(|| self.env.token()),
            "session": self.name,
            "verdict": verdict.as_str(),
            "critical": classes.iter().map(|class| class.as_str()).collect::<Vec<_>>(),
            "hang_kinds": hangs.iter().collect::<Vec<_>>(),
            "reason": reason,
            "effects_confirmed": effects,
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
        Ok(self.read_timed(expression)?.0)
    }

    /// [`Session::read`], with the command's outcome for its timings.
    fn read_timed(&self, expression: &str) -> io::Result<(Option<String>, Outcome)> {
        let wrapped = format!("'<<'+({expression})+'>>'");
        let outcome = self.run(Op::Eval {
            expression: &wrapped,
        })?;
        let value = outcome.ok().then(|| marked(&outcome.text())).flatten();
        Ok((value, outcome))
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

    /// The events the open page loaded with `token` reports, from the witness.
    fn truth(&self, token: &str, frames: usize) -> Option<Vec<String>> {
        self.env.witness.collect(token, frames, TRUTH_WAIT)
    }

    /// Leaves the current page and returns the events that the page loaded
    /// with `token` in leave mode reported as it went, from the witness.
    fn leave(&self, token: &str) -> io::Result<Option<Vec<String>>> {
        let elsewhere = self.env.url("/spa.html");
        self.run(Op::Goto { url: &elsewhere })?;
        Ok(self.env.witness.left(token, TRUTH_WAIT))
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
        let forced = self.settle();
        let _ = self.env.recorder.write(json!({
            "type": "cleanup",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "session": self.name,
            "closed": report.as_ref().is_ok_and(|r| r.close.ok()),
            "ownership_proven": report.as_ref().is_ok_and(|r| r.proven),
            "survivors": report.as_ref().map_or(0, |r| r.survivors),
            "force_killed": forced.map(|report| report.signalled),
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

    fn outcome(wall_ms: u64, eof_ms: Option<u64>, timed_out: bool) -> Outcome {
        let started = Instant::now();
        Outcome {
            started,
            ended: started + Duration::from_millis(wall_ms),
            wall: Duration::from_millis(wall_ms),
            eof: eof_ms.map(Duration::from_millis),
            exit: (!timed_out).then_some(0),
            timed_out,
            stdio_held_open: eof_ms.is_none(),
            unreaped: false,
            read_failed: false,
            stdout: String::new(),
            stderr: String::new(),
            stdout_bytes: 0,
            stderr_bytes: 0,
        }
    }

    #[test]
    fn a_deadline_is_judged_by_when_the_caller_could_go_on() {
        let stated = Some(Duration::from_millis(5_000));
        // The stated timeout plus the two-second allowance is 7,000 ms.
        assert_eq!(hang_kind(&outcome(6_900, Some(6_950), false), stated), None);
        assert_eq!(
            hang_kind(&outcome(7_100, Some(7_100), false), stated),
            Some("stated_deadline")
        );
        // Exited in time, but the output stayed open past the deadline. A
        // caller reading to the end waited that long.
        assert_eq!(
            hang_kind(&outcome(6_900, Some(8_800), false), stated),
            Some("stated_deadline")
        );
        assert_eq!(
            hang_kind(&outcome(100, None, false), stated),
            Some("stdio_held_open")
        );
        assert_eq!(
            hang_kind(&outcome(65_000, None, true), stated),
            Some("ceiling")
        );
        assert_eq!(
            hang_kind(&outcome(61_000, Some(61_000), false), None),
            Some("unstated_limit")
        );
        assert_eq!(hang_kind(&outcome(59_000, Some(59_000), false), None), None);
    }

    #[test]
    fn events_after_a_point_are_those_the_same_log_gained() {
        let log = |events: &[&str]| events.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>();
        let before = log(&["top:click:accept", "top:click:swap"]);
        let after = log(&["top:click:accept", "top:click:swap", "top:click:swap"]);
        // The second click on the same element is new, and is not filtered
        // out because an earlier setup click had the same target.
        assert_eq!(since(&before, &after), Some(&after[2..]));
        assert_eq!(since(&before, &before), Some(&[][..]));
        // Another document's log is not a continuation.
        assert_eq!(since(&before, &log(&["top:click:victim"])), None);
        assert_eq!(since(&before, &log(&["top:click:accept"])), None);
    }

    #[test]
    fn every_scenario_plans_its_cases_and_samples() {
        for scenario in Scenario::ALL {
            let plan = scenario.plan(7);
            let names: Vec<&str> = plan.cases.iter().map(|(case, _)| case.as_str()).collect();
            assert_eq!(names, scenario.cases(), "{scenario:?}");
        }
        let flow = Scenario::Flow.plan(7);
        assert!(
            flow.cases
                .contains(&("signup".to_owned(), Count::Exactly(7)))
        );
        assert!(
            flow.cases
                .contains(&(SESSION_CLOSE.to_owned(), Count::Exactly(7)))
        );
        assert_eq!(flow.samples.len(), 7);
        assert!(
            flow.samples
                .iter()
                .all(|(_, count, probe)| *count == 7 && !probe)
        );
        let parallel = Scenario::Parallel.plan(7);
        assert!(
            parallel
                .cases
                .contains(&("signup_x4".to_owned(), Count::Exactly(28)))
        );
        let traps = Scenario::Traps.plan(7);
        assert!(
            traps
                .cases
                .contains(&("dialog".to_owned(), Count::Exactly(7)))
        );
        assert!(
            traps
                .cases
                .contains(&(SESSION_CLOSE.to_owned(), Count::AtLeast(1)))
        );
        assert!(traps.samples.is_empty());
        let warm = Scenario::Warm.plan(7);
        assert!(
            warm.cases
                .iter()
                .all(|(_, count)| *count == Count::Exactly(1))
        );
        assert!(warm.samples.contains(&("warm_goto".to_owned(), 7, false)));
        let frozen = Scenario::Frozen.plan(7);
        assert_eq!(
            frozen.samples,
            [
                ("frozen_snapshot".to_owned(), 7, true),
                ("frozen_eval".to_owned(), 7, true)
            ]
        );
        assert_eq!(
            Scenario::Start.plan(7).cases,
            [("version_reported".to_owned(), Count::Exactly(1))]
        );
        assert!(Scenario::Frozen.needs_kill_permit() && Scenario::DaemonKill.needs_kill_permit());
        assert!(!Scenario::Traps.needs_kill_permit());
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
        assert_eq!(Scenario::Start.cases(), ["version_reported"]);
    }
}
