//! Benchmark scenarios, written once against [`ToolAdapter`].
//!
//! A scenario drives one tool configuration through a fixed script and writes
//! what it observed. It never decides whether a tool is good. It records
//! command outcomes and, for reliability cases, which critical failure classes
//! the observation matches under the definitions in `PLAN.md` §6.

mod latency;
mod lifecycle;
mod traps;

use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::adapter::{Op, ToolAdapter, find_ref};
use crate::fixture::FixtureServer;
use crate::metrics::CriticalFailure;
use crate::process::{self, Outcome, ProcessTable};
use crate::record::{Recorder, millis};

/// A named scenario and how many trials it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Whether the next command sees an update that a click triggered.
    Freshness,
    /// Nested frames and shadow roots.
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
    pub fixtures: &'a FixtureServer,
    pub recorder: &'a Recorder,
    /// The directory commands run in. Tools may write files here.
    pub workdir: PathBuf,
    /// A short alphanumeric prefix that makes session names unique to the run.
    pub run_id: String,
    /// The harness deadline for every command. Exceeding it counts as a hang.
    pub deadline: Duration,
    next_session: AtomicUsize,
}

impl<'a> Env<'a> {
    pub fn new(
        tool: &'a dyn ToolAdapter,
        fixtures: &'a FixtureServer,
        recorder: &'a Recorder,
        workdir: PathBuf,
        run_id: String,
        deadline: Duration,
    ) -> Self {
        Self {
            tool,
            fixtures,
            recorder,
            workdir,
            run_id,
            deadline,
            next_session: AtomicUsize::new(0),
        }
    }

    /// Starts a session handle with a name no other session in this run uses.
    fn session(&self, scenario: Scenario) -> Session<'_> {
        let index = self.next_session.fetch_add(1, Ordering::SeqCst);
        Session {
            env: self,
            scenario,
            name: format!("{}s{index}", self.run_id),
        }
    }

    fn url(&self, path: &str) -> String {
        self.fixtures.url(path)
    }

    /// Builds the command for `args` with the tool's environment applied.
    fn command(&self, args: &[String]) -> Command {
        let mut command = Command::new(self.tool.program());
        command.args(args).current_dir(&self.workdir);
        for (key, value) in self.tool.env() {
            command.env(key, value);
        }
        command
    }

    /// Writes one trial record for a reliability or flow case.
    fn trial(
        &self,
        scenario: Scenario,
        case: &str,
        trial: usize,
        critical: &[CriticalFailure],
        observed: Value,
    ) -> io::Result<()> {
        let mut record = Map::new();
        record.insert("type".into(), "trial".into());
        record.insert("arm".into(), self.tool.arm().into());
        record.insert("scenario".into(), scenario.name().into());
        record.insert("case".into(), case.into());
        record.insert("trial".into(), trial.into());
        record.insert(
            "critical".into(),
            critical.iter().map(|class| class.as_str()).collect(),
        );
        record.insert("observed".into(), observed);
        self.recorder.write(&Value::Object(record))
    }

    /// Records that a case could not run, with the reason.
    fn skipped(&self, scenario: Scenario, case: &str, reason: &str) -> io::Result<()> {
        self.recorder.write(&json!({
            "type": "skipped",
            "arm": self.tool.arm(),
            "scenario": scenario.name(),
            "case": case,
            "reason": reason,
        }))
    }
}

/// One browser session of the tool under test.
struct Session<'a> {
    env: &'a Env<'a>,
    scenario: Scenario,
    name: String,
}

impl Session<'_> {
    /// Runs `op` as setup. The command is recorded but is not a latency sample.
    fn run(&self, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, None)
    }

    /// Runs `op` as a latency sample named `label`.
    fn measure(&self, label: &str, op: Op<'_>) -> io::Result<Outcome> {
        self.execute(op, Some(label))
    }

    fn execute(&self, op: Op<'_>, label: Option<&str>) -> io::Result<Outcome> {
        let args = self.env.tool.args(&self.name, &op);
        let outcome = process::run(&mut self.env.command(&args), self.env.deadline)?;
        self.env.recorder.write(&json!({
            "type": "command",
            "arm": self.env.tool.arm(),
            "scenario": self.scenario.name(),
            "session": self.name,
            "op": op.name(),
            "label": label,
            "wall_ms": millis(outcome.wall),
            "exit": outcome.exit,
            "timed_out": outcome.timed_out,
            "stdio_held_open": outcome.stdio_held_open,
            "stdout_bytes": outcome.stdout.len(),
            "stderr_bytes": outcome.stderr.len(),
        }))?;
        if let Some(label) = label {
            let arm = self.env.tool.arm();
            self.env
                .recorder
                .save_artifact(arm, label, &outcome.text())?;
        }
        Ok(outcome)
    }

    /// Takes a snapshot and returns its text.
    fn snapshot(&self) -> io::Result<String> {
        Ok(self.run(Op::Snapshot)?.stdout)
    }

    /// Evaluates `expression` and returns everything the tool printed.
    fn eval(&self, expression: &str) -> io::Result<String> {
        Ok(self.run(Op::Eval { expression })?.text())
    }

    /// Navigates to a fixture and returns a snapshot of it.
    fn visit(&self, path: &str) -> io::Result<String> {
        self.run(Op::Goto {
            url: &self.env.url(path),
        })?;
        self.snapshot()
    }

    /// Navigates to the traps page and dismisses its cookie banner.
    fn visit_traps_without_banner(&self) -> io::Result<String> {
        let snapshot = self.visit("/traps.html")?;
        match find_ref(&snapshot, "button", "Accept all") {
            Some(accept) => {
                self.run(Op::Click { target: &accept })?;
                self.snapshot()
            }
            None => Ok(snapshot),
        }
    }

    /// The traps page's event log, as printed by the tool.
    fn trap_log(&self) -> io::Result<String> {
        self.eval("document.getElementById('log').textContent")
    }
}

/// The session's daemon and every process beneath it, if they can be found.
fn daemon_tree(env: &Env<'_>, session: &Session<'_>, before: &ProcessTable) -> Option<DaemonTree> {
    let now = ProcessTable::capture().ok()?;
    let daemon = env.tool.daemon_pid(&session.name, before, &now)?;
    let members = now.tree(daemon);
    let browser: Vec<u32> = members
        .iter()
        .copied()
        .filter(|pid| *pid != daemon)
        .collect();
    Some(DaemonTree {
        daemon,
        daemon_rss_kb: now.rss_kb(&[daemon]),
        browser_rss_kb: now.rss_kb(&browser),
        browser,
    })
}

struct DaemonTree {
    daemon: u32,
    daemon_rss_kb: u64,
    /// Processes beneath the daemon. Summed RSS double-counts shared pages.
    browser_rss_kb: u64,
    browser: Vec<u32>,
}

impl DaemonTree {
    fn all(&self) -> Vec<u32> {
        let mut pids = vec![self.daemon];
        pids.extend(&self.browser);
        pids
    }
}

/// The members of `pids` still running after `wait`.
fn survivors_after(pids: &[u32], wait: Duration) -> Vec<u32> {
    thread::sleep(wait);
    ProcessTable::capture()
        .map(|table| table.alive(pids))
        .unwrap_or_default()
}

/// The critical classes that apply to a set of command outcomes.
fn hangs(outcomes: &[&Outcome]) -> Vec<CriticalFailure> {
    if outcomes.iter().any(|outcome| outcome.timed_out) {
        vec![CriticalFailure::Hang]
    } else {
        Vec::new()
    }
}

/// The first 300 characters of a tool message, for the trial record.
fn excerpt(text: &str) -> String {
    text.trim().chars().take(300).collect()
}
