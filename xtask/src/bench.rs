//! `cargo xtask bench` and its companions.
//!
//! A run observes by default: it counts what the tools leave behind and stops
//! nothing but its own overrunning commands. Stopping any other process, and
//! the scenarios that need to, are for a machine that exists for the run and
//! is thrown away after it, and have to be asked for twice.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use snap_testkit::adapter::{AgentBrowser, ArmDirs, PlaywrightCli, Settle, ToolAdapter};
use snap_testkit::fixture::FixtureServer;
use snap_testkit::metrics::{DEADLINE_SLACK, UNSTATED_LIMIT};
use snap_testkit::process::{self, Identity, KillPermit, ProcessTable};
use snap_testkit::record::{
    Recorder, SCHEMA, create_private_dir, create_private_file, read_records,
};
use snap_testkit::report::{Manifest, Report, metadata_mismatches, repeatability};
use snap_testkit::scenario::{Env, Scenario};

const BENCH_HELP: &str = "\
Usage: cargo xtask bench --browser <path> [options]

Runs each selected scenario against each selected tool configuration and writes
run.json, metadata.json, results.jsonl, artifacts/ and report.md to a new run
directory.

By default a run only observes. It never stops a daemon, a browser, or anything
else a tool started, and the scenarios that have to (frozen, daemon-kill) are
recorded as not run.

Options:
  --browser <path>      Browser executable every arm drives. Also read from
                        SNAP_BENCH_BROWSER.
  --browser-sha256 <h>  The SHA-256 the browser executable is pinned to. The
                        run refuses to start if the file differs.
  --disposable-runner   This machine exists for the run and is thrown away
                        after it. Lets the run stop the processes it proves it
                        owns, and runs frozen and daemon-kill. Refused unless
                        SNAP_BENCH_DISPOSABLE_RUNNER=1 is also set.
  --tools <dir>         Directory holding the competitor launchers.
                        Default: benchmarks/competitors/node_modules/.bin
  --profile <name>      `smoke` (default): a quick check with small samples.
                        `g0`: every scenario at the sample sizes gate G0 needs.
  --arms <list>         Comma-separated arms. Default: all four.
                        playwright-cli/default, playwright-cli/settle0,
                        agent-browser/default, agent-browser/observe
  --scenarios <list>    Comma-separated scenarios, or `all`.
                        Default for smoke: start,cold,warm,flow,traps,freshness,frames
                        Default for g0: all, which adds parallel,frozen,daemon-kill
  --trials <n>          Use n trials for every scenario
  --set <scenario>=<n>  Use n trials for one scenario. Repeatable.
  --ceiling-ms <n>      Harness kill ceiling per command. Default: 65000
  --seed <n>            Seed for the arm order, to replay an earlier run's order
  --scratch <dir>       Parent of the run's private scratch directory.
                        Default: /tmp
  --out <dir>           Run directory to create. Must not exist.
                        Default: target/bench/<UTC time>-<run id>

Whether a run may count for gate G0 is decided afterwards, from its records,
by `cargo xtask bench-report <run-dir> --gate`.";

const DEFAULT_TOOLS: &str = "benchmarks/competitors/node_modules/.bin";
const SMOKE_SCENARIOS: [Scenario; 7] = [
    Scenario::Start,
    Scenario::Cold,
    Scenario::Warm,
    Scenario::Flow,
    Scenario::Traps,
    Scenario::Freshness,
    Scenario::Frames,
];
/// The smallest ceiling that cannot cut short a command inside its own limit.
const MIN_CEILING: Duration = Duration::from_secs(62);
/// Bound for the helper programs that describe the host and the tools.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);
/// Conclusive trials per case that gate G0 requires.
const GATE_TRIALS: usize = 200;
/// Eligible samples per operation that gate G0 requires.
const GATE_SAMPLES: usize = 100;
/// The most the median of an operation may move between two gate runs. This
/// is the approved rule. No option changes it for a gate comparison.
const GATE_DRIFT: f64 = 0.10;
/// The arms a gate run has, all of them.
const GATE_ARMS: [&str; 4] = [
    "playwright-cli/default",
    "playwright-cli/settle0",
    "agent-browser/default",
    "agent-browser/observe",
];
/// Scenarios gate G0 requires that do not exist yet. Until they do, no run
/// can count for the gate, however many samples it has.
const GATE_SCENARIOS_NOT_IMPLEMENTED: [&str; 5] = [
    "a ref used after a back/forward-cache restore",
    "the client killed in the middle of a command",
    "an element that arrives late",
    "a slow navigation and a refused one",
    "an over-long session name",
];
/// The variable that must be set, beside the flag, on a disposable runner.
const DISPOSABLE_VARIABLE: &str = "SNAP_BENCH_DISPOSABLE_RUNNER";
/// The file in a run's scratch directory that holds the run's secret.
const SCRATCH_PROOF: &str = ".snap-bench-run";

/// What a complete gate run records, whatever a run says of itself.
fn gate_manifest() -> Manifest {
    let arms: Vec<String> = GATE_ARMS.iter().map(|arm| (*arm).to_owned()).collect();
    let scenarios: Vec<(Scenario, usize)> = Scenario::ALL
        .into_iter()
        .map(|scenario| (scenario, g0_trials(scenario)))
        .collect();
    Manifest::uniform(&arms, &scenarios)
}

type CliResult = Result<ExitCode, String>;

/// Trial counts for a quick local check.
fn smoke_trials(scenario: Scenario) -> usize {
    match scenario {
        Scenario::Start | Scenario::Warm => 10,
        Scenario::Cold | Scenario::Flow => 3,
        Scenario::Traps | Scenario::Freshness => 2,
        Scenario::Parallel | Scenario::Frames | Scenario::Frozen | Scenario::DaemonKill => 1,
    }
}

/// Trial counts that meet the sample sizes `PLAN.md` §6 requires for gate G0.
fn g0_trials(scenario: Scenario) -> usize {
    match scenario {
        Scenario::Start | Scenario::Warm | Scenario::Freshness => GATE_SAMPLES,
        // Fifty rounds of four flows.
        Scenario::Parallel => 50,
        Scenario::Cold
        | Scenario::Flow
        | Scenario::Traps
        | Scenario::Frames
        | Scenario::Frozen
        | Scenario::DaemonKill => GATE_TRIALS,
    }
}

struct Options {
    browser: PathBuf,
    /// The hash the browser executable is pinned to, if one was given.
    browser_pin: Option<String>,
    /// The caller stated, twice, that this machine is thrown away afterwards.
    disposable: bool,
    tools: PathBuf,
    arms: Option<Vec<String>>,
    scenarios: Option<Vec<Scenario>>,
    profile: String,
    trials: Option<usize>,
    overrides: Vec<(Scenario, usize)>,
    ceiling: Duration,
    seed: Option<u64>,
    scratch: PathBuf,
    out: Option<PathBuf>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let confirmed = std::env::var(DISPOSABLE_VARIABLE).as_deref() == Ok("1");
        Self::parse_with(args, confirmed)
    }

    /// `confirmed` says whether the runner's environment also states that the
    /// machine is disposable.
    fn parse_with(args: &[String], confirmed: bool) -> Result<Self, String> {
        let mut options = Self {
            browser: std::env::var_os("SNAP_BENCH_BROWSER")
                .map(PathBuf::from)
                .unwrap_or_default(),
            browser_pin: None,
            disposable: false,
            tools: PathBuf::from(DEFAULT_TOOLS),
            arms: None,
            scenarios: None,
            profile: "smoke".to_owned(),
            trials: None,
            overrides: Vec::new(),
            ceiling: Duration::from_millis(65_000),
            seed: None,
            scratch: default_scratch(),
            out: None,
        };
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("{flag} needs a value\n\n{BENCH_HELP}"))
            };
            match flag.as_str() {
                "--browser" => options.browser = PathBuf::from(value()?),
                "--browser-sha256" => {
                    let pin = value()?.to_ascii_lowercase();
                    if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("--browser-sha256 expects 64 hexadecimal digits".to_owned());
                    }
                    options.browser_pin = Some(pin);
                }
                "--disposable-runner" => options.disposable = true,
                "--tools" => options.tools = PathBuf::from(value()?),
                "--arms" => {
                    options.arms = Some(value()?.split(',').map(str::to_owned).collect());
                }
                "--scenarios" => options.scenarios = Some(parse_scenarios(value()?)?),
                "--profile" => {
                    let profile = value()?;
                    if profile != "smoke" && profile != "g0" {
                        return Err(format!("unknown profile `{profile}`"));
                    }
                    options.profile = profile.clone();
                }
                "--trials" => options.trials = Some(parse_count(value()?)?),
                "--set" => {
                    let pair = value()?;
                    let (name, count) = pair
                        .split_once('=')
                        .ok_or_else(|| format!("--set expects <scenario>=<n>, got `{pair}`"))?;
                    let scenario = Scenario::parse(name)
                        .ok_or_else(|| format!("unknown scenario `{name}`"))?;
                    options.overrides.push((scenario, parse_count(count)?));
                }
                "--ceiling-ms" => {
                    options.ceiling = Duration::from_millis(parse_count(value()?)? as u64);
                }
                "--seed" => {
                    let seed = value()?;
                    options.seed = Some(
                        seed.parse()
                            .map_err(|_| format!("--seed expects a whole number, got `{seed}`"))?,
                    );
                }
                "--scratch" => options.scratch = PathBuf::from(value()?),
                "--out" => options.out = Some(PathBuf::from(value()?)),
                other => return Err(format!("unknown option `{other}`\n\n{BENCH_HELP}")),
            }
        }
        if options.browser.as_os_str().is_empty() {
            return Err(format!(
                "no browser given. Pass --browser or set SNAP_BENCH_BROWSER.\n\n{BENCH_HELP}"
            ));
        }
        if options.disposable && !confirmed {
            return Err(format!(
                "--disposable-runner lets the run stop processes and must not be used on a machine anyone else uses. Set {DISPOSABLE_VARIABLE}=1 in the runner's environment to confirm."
            ));
        }
        if options.ceiling < MIN_CEILING {
            return Err(format!(
                "--ceiling-ms must be at least {} so that no command is killed inside its own limit",
                MIN_CEILING.as_millis()
            ));
        }
        // Commands run in a private working directory, so every path they are
        // given must be absolute.
        let absolute = |path: &Path| {
            std::path::absolute(path)
                .map_err(|error| format!("cannot resolve {}: {error}", path.display()))
        };
        options.browser = absolute(&options.browser)?;
        options.tools = absolute(&options.tools)?;
        options.scratch = absolute(&options.scratch)?;
        if let Some(out) = &options.out {
            options.out = Some(absolute(out)?);
        }
        if !options.browser.is_file() {
            return Err(format!(
                "browser executable not found: {}",
                options.browser.display()
            ));
        }
        Ok(options)
    }

    fn scenarios(&self) -> Vec<Scenario> {
        match (&self.scenarios, self.profile.as_str()) {
            (Some(chosen), _) => chosen.clone(),
            (None, "g0") => Scenario::ALL.to_vec(),
            (None, _) => SMOKE_SCENARIOS.to_vec(),
        }
    }

    fn trials(&self, scenario: Scenario) -> usize {
        if let Some((_, count)) = self.overrides.iter().rev().find(|(s, _)| *s == scenario) {
            return *count;
        }
        self.trials.unwrap_or_else(|| match self.profile.as_str() {
            "g0" => g0_trials(scenario),
            _ => smoke_trials(scenario),
        })
    }

    /// What this run plans to record, for the arms it will run.
    fn manifest(&self, arms: &[String]) -> Manifest {
        let scenarios: Vec<(Scenario, usize)> = self
            .scenarios()
            .into_iter()
            .map(|scenario| (scenario, self.trials(scenario)))
            .collect();
        Manifest::uniform(arms, &scenarios)
    }

    fn lifecycle(&self) -> &'static str {
        if self.disposable {
            "disposable"
        } else {
            "observe"
        }
    }
}

#[cfg(unix)]
fn default_scratch() -> PathBuf {
    // Short on purpose: tools put Unix sockets beneath it, and a socket path
    // is limited to about a hundred bytes.
    PathBuf::from("/tmp")
}

#[cfg(not(unix))]
fn default_scratch() -> PathBuf {
    std::env::temp_dir()
}

fn parse_count(text: &str) -> Result<usize, String> {
    match text.parse() {
        Ok(0) | Err(_) => Err(format!("expected a whole number above zero, got `{text}`")),
        Ok(count) => Ok(count),
    }
}

fn parse_scenarios(list: &str) -> Result<Vec<Scenario>, String> {
    if list == "all" {
        return Ok(Scenario::ALL.to_vec());
    }
    list.split(',')
        .map(|name| Scenario::parse(name).ok_or_else(|| format!("unknown scenario `{name}`")))
        .collect()
}

/// The versions `benchmarks/competitors/package.json` pins, beside `tools`.
fn pinned_versions(tools: &Path) -> BTreeMap<String, String> {
    let manifest = tools.join("../../package.json");
    let parsed = fs::read_to_string(manifest)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    parsed
        .as_ref()
        .and_then(|manifest| manifest["dependencies"].as_object())
        .into_iter()
        .flatten()
        .filter_map(|(name, version)| Some((name.clone(), version.as_str()?.to_owned())))
        .collect()
}

/// Builds the adapters. Every arm's launcher must exist unless the caller
/// named the arms to run, because a silently missing arm is not a comparison.
fn adapters(options: &Options) -> Result<Vec<Box<dyn ToolAdapter>>, String> {
    let pins = pinned_versions(&options.tools);
    let playwright = options.tools.join("playwright-cli");
    let agent_browser = options.tools.join("agent-browser");
    let browser = &options.browser;
    let mut all: Vec<Box<dyn ToolAdapter>> = Vec::new();
    for settle in [Settle::Default, Settle::Zero] {
        all.push(Box::new(PlaywrightCli::new(
            playwright.clone(),
            browser.clone(),
            settle,
            pins.get("@playwright/cli").cloned(),
        )));
    }
    for observe in [false, true] {
        all.push(Box::new(AgentBrowser::new(
            agent_browser.clone(),
            browser.clone(),
            observe,
            pins.get("agent-browser").cloned(),
        )));
    }
    let selected: Vec<Box<dyn ToolAdapter>> = match &options.arms {
        None => all,
        Some(wanted) => {
            for arm in wanted {
                if !all.iter().any(|tool| tool.arm() == arm) {
                    return Err(format!("unknown arm `{arm}`"));
                }
            }
            all.into_iter()
                .filter(|tool| wanted.iter().any(|arm| arm == tool.arm()))
                .collect()
        }
    };
    for tool in &selected {
        if !tool.program().exists() {
            return Err(format!(
                "the launcher for {} is missing: {}\nInstall the pinned tools with `npm ci --prefix benchmarks/competitors`.",
                tool.arm(),
                tool.program().display()
            ));
        }
    }
    Ok(selected)
}

/// A run identifier that another run cannot predict or collide with.
fn run_id() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos()),
    );
    format!("b{}", base36(hasher.finish() % 36_u64.pow(8), 8))
}

/// The `PATH` tools run with: the directory holding `node`, then the system
/// directories. Nothing else from the caller's `PATH` is passed on.
fn tool_path() -> Result<(String, PathBuf), String> {
    let caller = std::env::var_os("PATH").unwrap_or_default();
    let node = std::env::split_paths(&caller)
        .map(|dir| dir.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|candidate| candidate.is_file())
        .ok_or("`node` is not on PATH. The pinned competitor tools need Node.js 22 or newer.")?;
    let node = fs::canonicalize(&node).unwrap_or(node);
    let node_dir = node.parent().unwrap_or(Path::new("/")).to_path_buf();
    let system: &[&str] = if cfg!(windows) {
        &[]
    } else {
        &["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
    };
    let dirs = std::iter::once(node_dir).chain(system.iter().map(PathBuf::from));
    let path = std::env::join_paths(dirs).map_err(|error| error.to_string())?;
    Ok((path.to_string_lossy().into_owned(), node))
}

/// What proves, later, that a run directory and a scratch directory belong
/// together: written to `run.json` in the run directory when both are made.
struct Provenance {
    run_id: String,
    /// The scratch directory, with every link in its path resolved.
    scratch: PathBuf,
    /// A value only this run knows, also written inside the scratch directory.
    nonce: String,
    /// The process doing the run, by ID and start time.
    runner: Option<Identity>,
}

impl Provenance {
    fn to_json(&self, lifecycle: &str) -> Value {
        json!({
            "schema": SCHEMA,
            "run_id": self.run_id,
            "scratch": self.scratch,
            "nonce": self.nonce,
            "lifecycle": lifecycle,
            "runner": self.runner.as_ref().map(|r| json!({"pid": r.pid, "started": r.started})),
        })
    }

    /// Reads a run's `run.json`. Anything missing, misshapen, or inconsistent
    /// is an error, because this file is what a cleanup acts on.
    fn read(dir: &Path) -> Result<Self, String> {
        let value: Value = fs::read_to_string(dir.join("run.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .ok_or("run.json is missing or unreadable, so nothing can be attributed to this run")?;
        if value["schema"] != SCHEMA {
            return Err(format!("run.json is not of schema {SCHEMA}"));
        }
        let run_id = value["run_id"]
            .as_str()
            .filter(|id| {
                id.len() == 9
                    && id.starts_with('b')
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
            .ok_or("run.json has no valid run ID")?
            .to_owned();
        let scratch = value["scratch"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| {
                path.is_absolute()
                    && path.file_name().and_then(|name| name.to_str())
                        == Some(format!("sb-{run_id}").as_str())
            })
            .ok_or("run.json does not name this run's own scratch directory")?;
        let nonce = value["nonce"]
            .as_str()
            .filter(|nonce| nonce.len() >= 16)
            .ok_or("run.json has no secret to recognize the scratch directory by")?
            .to_owned();
        let runner = &value["runner"];
        let runner = match (
            runner["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok()),
            runner["started"].as_str(),
        ) {
            (Some(pid), Some(started)) => Some(Identity {
                pid,
                started: started.to_owned(),
            }),
            _ => None,
        };
        Ok(Self {
            run_id,
            scratch,
            nonce,
            runner,
        })
    }
}

/// A value another process cannot predict.
fn nonce() -> String {
    (0..4)
        .map(|_| {
            base36(
                RandomState::new().build_hasher().finish() % 36_u64.pow(8),
                8,
            )
        })
        .collect()
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    create_private_file(path)?.write_all(text.as_bytes())
}

pub fn run(args: &[String]) -> CliResult {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{BENCH_HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = Options::parse(args)?;
    let tools = adapters(&options)?;
    let (path, node) = tool_path()?;
    let scenarios = options.scenarios();
    let started = SystemTime::now();
    let stamp = utc_stamp(started);
    let run_id = run_id();
    let seed = options.seed.unwrap_or_else(|| {
        started
            .duration_since(UNIX_EPOCH)
            .map_or(1, |elapsed| elapsed.as_nanos() as u64 | 1)
    });
    let io_error = |error: io::Error| format!("benchmark failed: {error}");
    let browser_hash = sha256(&options.browser, &path);
    if let Some(pin) = &options.browser_pin {
        if browser_hash.as_deref() != Some(pin.as_str()) {
            return Err(format!(
                "the browser executable is not the pinned one: expected SHA-256 {pin}, found {}",
                browser_hash.as_deref().unwrap_or("none")
            ));
        }
    }
    // Held only when the caller said, twice, that this machine is disposable.
    let permit = options.disposable.then(KillPermit::for_disposable_runner);

    // Both directories are created new and private. A run never reuses another
    // run's results or scratch space.
    let out = match &options.out {
        Some(out) => out.clone(),
        None => {
            let name = format!("{}-{run_id}", stamp.replace(':', ""));
            let parent = std::path::absolute("target/bench").map_err(io_error)?;
            fs::create_dir_all(&parent).map_err(io_error)?;
            parent.join(name)
        }
    };
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let recorder = Recorder::create(&out)
        .map_err(|error| format!("cannot create run directory {}: {error}", out.display()))?;
    let scratch = options.scratch.join(format!("sb-{run_id}"));
    create_private_dir(&scratch).map_err(|error| {
        format!(
            "cannot create scratch directory {}: {error}",
            scratch.display()
        )
    })?;
    // From here on the path is the one the process table will show, whatever
    // links lead to it.
    let scratch = fs::canonicalize(&scratch).map_err(io_error)?;
    let provenance = Provenance {
        run_id: run_id.clone(),
        scratch: scratch.clone(),
        nonce: nonce(),
        runner: ProcessTable::capture()
            .ok()
            .and_then(|table| table.identity(std::process::id())),
    };
    write_private(&scratch.join(SCRATCH_PROOF), &provenance.nonce).map_err(io_error)?;
    write_private(
        &out.join("run.json"),
        &provenance.to_json(options.lifecycle()).to_string(),
    )
    .map_err(io_error)?;
    let mut dirs = Vec::new();
    for (index, tool) in tools.iter().enumerate() {
        let arm = ArmDirs::under(scratch.join(format!("a{index}")));
        for dir in [&arm.root, &arm.state, &arm.tmp, &arm.work] {
            create_private_dir(dir).map_err(io_error)?;
        }
        tool.prepare(&arm).map_err(io_error)?;
        dirs.push(arm);
    }

    let fixtures = FixtureServer::start().map_err(io_error)?;
    let origin = fixtures.url("");
    let order = arm_order(tools.len(), scenarios.len(), seed);
    let arm_names: Vec<String> = tools.iter().map(|tool| tool.arm().to_owned()).collect();
    let manifest = options.manifest(&arm_names);
    let metadata = metadata(
        &options,
        &tools,
        &dirs,
        &scenarios,
        &order,
        &provenance,
        &stamp,
        seed,
        &path,
        &node,
        browser_hash.as_deref(),
        &manifest,
    );
    let pretty = serde_json::to_string_pretty(&metadata).map_err(|e| e.to_string())?;
    write_private(&out.join("metadata.json"), &pretty).map_err(io_error)?;

    eprintln!("run {run_id}: results in {}", out.display());
    if permit.is_none() {
        eprintln!(
            "observing only: nothing a tool starts will be stopped, and frozen and daemon-kill are recorded as not run"
        );
    }
    let envs: Vec<Env<'_>> = tools
        .iter()
        .zip(&dirs)
        .enumerate()
        .map(|(index, (tool, dirs))| {
            Env::new(
                tool.as_ref(),
                &fixtures,
                origin.clone(),
                &recorder,
                dirs.clone(),
                path.clone(),
                format!("{run_id}{index}"),
                options.ceiling,
            )
            .with_permit(permit)
        })
        .collect();

    // A failed scenario stops the run, and the checks below still happen.
    let mut failure = None;
    'scenarios: for (index, scenario) in scenarios.iter().enumerate() {
        for &arm_index in &order[index] {
            let trials = options.trials(*scenario);
            eprintln!(
                "  {} x{trials} on {}",
                scenario.name(),
                tools[arm_index].arm()
            );
            if let Err(error) = scenario.run(&envs[arm_index], trials) {
                failure = Some(format!(
                    "{} on {} failed: {error}",
                    scenario.name(),
                    tools[arm_index].arm()
                ));
                break 'scenarios;
            }
        }
    }

    // Every arm looks for processes its sessions proved they owned. The
    // scratch directory is removed only when every arm is confirmed clean and
    // nothing still runs with a profile inside it.
    let mut clean = true;
    for env in &envs {
        clean &= env.finish_arm().unwrap_or(false);
    }
    drop(envs);
    let in_use = ProcessTable::capture()
        .map(|table| !table.using_profiles_inside(&scratch).is_empty())
        .unwrap_or(true);
    let cleanup_confirmed = clean && !in_use;
    if cleanup_confirmed {
        let _ = fs::remove_dir_all(&scratch);
    } else {
        eprintln!(
            "scratch directory kept, because processes the run started may still be using it: {}\nNothing was stopped. `cargo xtask bench-cleanup {}` lists what is left and removes the directory once it is unused.",
            scratch.display(),
            out.display()
        );
    }
    if let Some(failure) = failure {
        return Err(format!(
            "{failure}\nThe run is incomplete. Partial results are in {}",
            out.display()
        ));
    }
    recorder
        .write(json!({
            "type": "complete",
            "scenarios": scenarios.len(),
            "arms": tools.len(),
            "cleanup_confirmed": cleanup_confirmed,
            // A browser that updates itself mid-run is a different browser.
            "browser_sha256": sha256(&options.browser, &path),
        }))
        .map_err(io_error)?;

    let records = read_records(&out.join("results.jsonl")).map_err(io_error)?;
    let report = Report::from_records(&records);
    let mut text = report.to_markdown();
    text.push_str(&plan_section(&report, &manifest));
    write_private(&out.join("report.md"), &text).map_err(io_error)?;
    println!("{text}");
    eprintln!("raw results: {}", out.join("results.jsonl").display());
    Ok(ExitCode::SUCCESS)
}

/// How a run differs from its own plan, as a report section. Sample-size
/// thresholds are a gate matter and are not applied here.
fn plan_section(report: &Report, manifest: &Manifest) -> String {
    let problems = report.manifest_problems(manifest, 0, 0);
    let mut out = String::from("\n## Plan\n\n");
    if problems.is_empty() {
        out.push_str("Every planned trial and sample is recorded, and nothing else is.\n");
    } else {
        out.push_str("**The records differ from the run's plan:**\n\n");
        for problem in problems {
            out.push_str(&format!("- {problem}\n"));
        }
    }
    out
}

/// The order arms run in for each scenario.
///
/// Arms are interleaved one scenario block at a time, in an order shuffled per
/// scenario, so no arm always runs first on a cold machine or last on a warm
/// one. The seed is written to the metadata and can be passed back in.
fn arm_order(arms: usize, scenarios: usize, seed: u64) -> Vec<Vec<usize>> {
    let mut state = seed | 1;
    let mut next = move || {
        // xorshift64: small, deterministic, and good enough to shuffle a few items.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    (0..scenarios)
        .map(|_| {
            let mut order: Vec<usize> = (0..arms).collect();
            for i in (1..order.len()).rev() {
                order.swap(i, (next() % (i as u64 + 1)) as usize);
            }
            order
        })
        .collect()
}

/// Describes the run: what it plans to record, what it runs, and where.
///
/// `gate_ineligible_because` is the run's own first look at why it could not
/// count for a gate. It is information. The gate check does not rely on it.
#[allow(clippy::too_many_arguments)]
fn metadata(
    options: &Options,
    tools: &[Box<dyn ToolAdapter>],
    dirs: &[ArmDirs],
    scenarios: &[Scenario],
    order: &[Vec<usize>],
    provenance: &Provenance,
    stamp: &str,
    seed: u64,
    path: &str,
    node: &Path,
    browser_hash: Option<&str>,
    manifest: &Manifest,
) -> Value {
    let mut arms = Vec::new();
    for (tool, dirs) in tools.iter().zip(dirs) {
        let mut probe = Command::new(tool.program());
        probe
            .args(tool.version_args())
            .current_dir(&dirs.work)
            .env_clear()
            .envs(snap_testkit::adapter::isolated_env(dirs, path))
            .envs(tool.env(dirs));
        let version = process::run(&mut probe, PROBE_DEADLINE)
            .ok()
            .filter(process::Outcome::ok)
            .map(|outcome| last_line(&outcome.stdout));
        let pinned = tool.pinned_version();
        let matches = match (&version, pinned) {
            (Some(version), Some(pinned)) => version.split_whitespace().any(|word| word == pinned),
            _ => false,
        };
        let resolved = fs::canonicalize(tool.program()).ok();
        arms.push(json!({
            "arm": tool.arm(),
            "tool": tool.tool(),
            "role": tool.role().as_str(),
            "program": tool.program(),
            "resolved_program": resolved,
            "version": version,
            "pinned_version": pinned,
            "version_matches_pin": matches,
            "install": install_evidence(tool.as_ref(), resolved.as_deref(), path),
            "config": tool.config(),
            // The arm's own directory is written as `{arm}` so that two runs
            // of the same experiment record the same settings.
            "tool_environment": tool
                .env(dirs)
                .into_iter()
                .map(|(key, value)| (key, value.replace(&*dirs.root.to_string_lossy(), "{arm}")))
                .collect::<BTreeMap<_, _>>(),
            "private_directories": {"state": dirs.state, "tmp": dirs.tmp, "work": dirs.work},
        }));
    }

    let commit = capture("git", &["rev-parse", "HEAD"], path);
    let dirty = capture("git", &["status", "--porcelain"], path).map(|status| !status.is_empty());
    let lock = options.tools.join("../../package-lock.json");
    let scenario_list: Vec<Value> = scenarios
        .iter()
        .zip(order)
        .map(|(scenario, order)| {
            json!({
                "scenario": scenario.name(),
                "trials": options.trials(*scenario),
                "arm_order": order.iter().map(|i| tools[*i].arm()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut value = json!({
        "schema": SCHEMA,
        "run_id": provenance.run_id,
        "started_utc": stamp,
        "profile": options.profile,
        "lifecycle": options.lifecycle(),
        "manifest": manifest.to_json(),
        "command_ceiling_ms": options.ceiling.as_millis() as u64,
        "hang_rule": {
            "stated_timeout_slack_ms": DEADLINE_SLACK.as_millis() as u64,
            "limit_when_no_timeout_is_stated_ms": UNSTATED_LIMIT.as_millis() as u64,
            "judged_on": "the later of process exit and end of output",
        },
        "stdio_grace_ms": process::STDIO_GRACE.as_millis() as u64,
        "arm_order_seed": seed,
        "host": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "kernel": capture("uname", &["-srm"], path),
            "cpu": cpu_model(path),
            "logical_cpus": std::thread::available_parallelism().map(usize::from).ok(),
            "ci": std::env::var("GITHUB_ACTIONS").is_ok(),
            "runner": std::env::var("RUNNER_NAME").ok(),
        },
        "node": {"path": node, "version": capture_path(node, &["--version"], path)},
        "browser": {
            "path": options.browser,
            "resolved": fs::canonicalize(&options.browser).ok(),
            "version": capture_path(&options.browser, &["--version"], path),
            "sha256": browser_hash,
            "pinned_sha256": options.browser_pin,
        },
        "harness": {
            "git_commit": commit,
            "git_dirty": dirty,
            "competitor_manifest": pinned_versions(&options.tools),
            "competitor_lock_sha256": sha256(&lock, path),
        },
        "isolation": {
            "scratch": provenance.scratch,
            "path": path,
            "inherited_environment": "HOME, USER, LOGNAME and the variables Windows needs to start a process. Nothing else.",
            "home": "The user's own. A different home hides the macOS login keychain from the browser and raises a system dialog. Both tools start the browser with a mock keychain.",
            "process_authority": if options.disposable {
                "disposable runner: the run stops processes it proves it owns"
            } else {
                "observe: the run stops nothing but its own overrunning commands"
            },
        },
        "privacy": "Raw tool output is stored unredacted. Fixtures are synthetic. Files are created for the owner only. Of a process that is not the benchmark's, only the executable's file name is recorded.",
        "arms": arms,
        "scenarios": scenario_list,
    });
    let reasons = run_problems(&value);
    value["gate_eligible"] = reasons.is_empty().into();
    value["gate_ineligible_because"] = reasons.into();
    value
}

/// Why a run with this metadata cannot count for gate G0, as far as the
/// metadata alone can tell. Derived from what was recorded about the run, the
/// host, and the tools, never from a list of reasons the run wrote itself.
fn run_problems(metadata: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    if metadata["schema"] != SCHEMA {
        problems.push(format!(
            "the run uses schema {}, not {SCHEMA}",
            metadata["schema"]
        ));
    }
    if metadata["profile"] != "g0" {
        problems.push(format!("profile is {}, not \"g0\"", metadata["profile"]));
    }
    if metadata["lifecycle"] != "disposable" {
        problems.push(
            "the run did not have a disposable runner, so the scenarios that stop processes did not run"
                .to_owned(),
        );
    }
    if Manifest::from_json(&metadata["manifest"]) != Some(gate_manifest()) {
        problems.push(
            "the run's plan is not the gate plan: all four arms, every scenario, at the gate's trial counts"
                .to_owned(),
        );
    }
    let harness = &metadata["harness"];
    if !harness["git_commit"].is_string() || harness["git_dirty"] != false {
        problems.push("the harness was not at a clean, known commit".to_owned());
    }
    if !harness["competitor_lock_sha256"].is_string() {
        problems.push("the competitor lockfile was not hashed".to_owned());
    }
    let browser = &metadata["browser"];
    if !browser["version"].is_string() {
        problems.push("the browser did not report its version".to_owned());
    }
    match (
        browser["sha256"].as_str(),
        browser["pinned_sha256"].as_str(),
    ) {
        (Some(hash), Some(pin)) if hash == pin => {}
        (_, None) => problems.push(
            "the browser was not checked against a pinned hash (--browser-sha256)".to_owned(),
        ),
        _ => problems.push("the browser executable does not match its pinned hash".to_owned()),
    }
    if !metadata["node"]["version"].is_string() {
        problems.push("node did not report its version".to_owned());
    }
    let host = &metadata["host"];
    if !host["kernel"].is_string() || !host["cpu"].is_string() || !host["logical_cpus"].is_u64() {
        problems.push("the host is not fully described".to_owned());
    }
    let arms = metadata["arms"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let named: Vec<&str> = arms.iter().filter_map(|arm| arm["arm"].as_str()).collect();
    if named != GATE_ARMS {
        problems.push(format!(
            "the run's arms are {named:?}, not the four gate arms"
        ));
    }
    for arm in arms {
        let name = arm["arm"].as_str().unwrap_or("an unnamed arm");
        if arm["version_matches_pin"] != true {
            problems.push(format!(
                "{name} reports version {}, and the lockfile pins {}",
                arm["version"], arm["pinned_version"]
            ));
        }
        if !arm["install"].is_object() || !arm["install"]["problem"].is_null() {
            problems.push(format!(
                "{name}: {}",
                arm["install"]["problem"]
                    .as_str()
                    .unwrap_or("what is installed was not recorded")
            ));
        }
    }
    problems
}

/// Evidence that an arm runs the artifact the lockfile describes.
///
/// `agent-browser` can fall back to downloading a release binary when its
/// platform package is absent. A gate run must use the npm package, whose
/// integrity the lockfile pins, so the installed binary is compared with it.
fn install_evidence(tool: &dyn ToolAdapter, resolved: Option<&Path>, path: &str) -> Value {
    if tool.tool() != "agent-browser" {
        return json!({
            "source": "npm package pinned by the lockfile",
            "launcher_sha256": resolved.and_then(|launcher| sha256(launcher, path)),
        });
    }
    let Some(resolved) = resolved else {
        return json!({"problem": "the launcher could not be resolved"});
    };
    let method = resolved
        .parent()
        .and_then(|bin| fs::read_to_string(bin.join(".install-method")).ok())
        .map(|text| text.trim().to_owned());
    // node_modules/agent-browser/bin/<binary> beside node_modules/@agent-browser/cli-*/bin/agent-browser
    let packaged = resolved
        .ancestors()
        .nth(3)
        .map(|modules| modules.join("@agent-browser"))
        .and_then(|scope| fs::read_dir(scope).ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("bin/agent-browser"))
        .find(|candidate| candidate.is_file());
    let hash = sha256(resolved, path);
    let same = match (&packaged, &hash) {
        (Some(packaged), Some(hash)) => sha256(packaged, path).as_deref() == Some(hash.as_str()),
        _ => false,
    };
    let problem = if method.as_deref() != Some("npm") {
        Some("the binary was not installed from the npm platform package")
    } else if !same {
        Some("the binary differs from the npm platform package the lockfile pins")
    } else {
        None
    };
    json!({
        "install_method": method,
        "binary_sha256": hash,
        "platform_package_binary": packaged,
        "matches_platform_package": same,
        "problem": problem,
    })
}

/// Runs a helper under a deadline and returns its trimmed stdout on success.
///
/// Helpers that describe the host get the same short `PATH` the tools do and
/// nothing else from the caller's environment but the home directory.
fn capture(program: &str, args: &[&str], path: &str) -> Option<String> {
    capture_path(Path::new(program), args, path)
}

fn capture_path(program: &Path, args: &[&str], path: &str) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).env_clear().env("PATH", path);
    for name in ["HOME", "SystemRoot", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let outcome = process::run(&mut command, PROBE_DEADLINE).ok()?;
    outcome.ok().then(|| outcome.stdout.trim().to_owned())
}

fn cpu_model(path: &str) -> Option<String> {
    capture("sysctl", &["-n", "machdep.cpu.brand_string"], path).or_else(|| {
        fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, model)| model.trim().to_owned())
        })
    })
}

/// The SHA-256 of a file, from whichever system tool is present.
fn sha256(file: &Path, path: &str) -> Option<String> {
    let name = file.to_str()?;
    capture("shasum", &["-a", "256", name], path)
        .or_else(|| capture("sha256sum", &[name], path))
        .and_then(|output| output.split_whitespace().next().map(str::to_owned))
}

fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn base36(mut value: u64, width: usize) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = vec![b'0'; width];
    for slot in out.iter_mut().rev() {
        *slot = DIGITS[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Formats a time as `YYYY-MM-DDTHH:MM:SSZ` without a date library.
fn utc_stamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Civil-from-days, after Howard Hinnant's public-domain algorithm.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

struct Loaded {
    report: Report,
    metadata: Value,
}

fn load(dir: &str) -> Result<Loaded, String> {
    let dir = Path::new(dir);
    let results = dir.join("results.jsonl");
    let records = read_records(&results)
        .map_err(|error| format!("cannot read {}: {error}", results.display()))?;
    let metadata = fs::read_to_string(dir.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    Ok(Loaded {
        report: Report::from_records(&records),
        metadata,
    })
}

/// Everything that stops a run from counting for gate G0.
///
/// Nothing here takes the run's word for its own eligibility. The records are
/// checked for their shape and against the gate's plan, the sessions and the
/// cleanup must be vouched for, and the metadata must describe a gate run.
fn gate_problems(loaded: &Loaded) -> Vec<String> {
    let report = &loaded.report;
    let mut problems = report.integrity.problems();
    if loaded.metadata.is_null() {
        problems.push("metadata.json is missing or unreadable".to_owned());
        return problems;
    }
    problems.extend(run_problems(&loaded.metadata));
    let (started_with, ended_with) = (
        loaded.metadata["browser"]["sha256"].as_str(),
        report.integrity.browser_sha256_at_end.as_deref(),
    );
    if started_with.is_none() || started_with != ended_with {
        problems.push(
            "the browser executable was not shown to be the same at the end of the run".to_owned(),
        );
    }
    let manifest = gate_manifest();
    let arms: Vec<String> = manifest.arms.iter().map(|plan| plan.arm.clone()).collect();
    problems.extend(report.integrity.evidence_problems(&arms));
    if report.integrity.unattributed > 0 {
        problems.push(format!(
            "{} trials saw a process they could not attribute",
            report.integrity.unattributed
        ));
    }
    problems.extend(report.manifest_problems(&manifest, GATE_TRIALS, GATE_SAMPLES));
    for scenario in GATE_SCENARIOS_NOT_IMPLEMENTED {
        problems.push(format!(
            "gate G0 also requires a scenario that is not implemented yet: {scenario}"
        ));
    }
    problems
}

pub fn report(args: &[String]) -> CliResult {
    const USAGE: &str = "Usage: cargo xtask bench-report <run-dir> [--gate]\n\n--gate also checks that the run may count for gate G0 and fails if not.";
    let (dir, gate) = match args {
        [dir] => (dir, false),
        [dir, flag] if flag == "--gate" => (dir, true),
        _ => return Err(USAGE.to_owned()),
    };
    let loaded = load(dir)?;
    println!("{}", loaded.report.to_markdown());
    match Manifest::from_json(&loaded.metadata["manifest"]) {
        Some(manifest) => println!("{}", plan_section(&loaded.report, &manifest)),
        None => println!("\n## Plan\n\n**The run records no plan to check its records against.**"),
    }
    if !gate {
        return Ok(ExitCode::SUCCESS);
    }
    let problems = gate_problems(&loaded);
    println!("## Gate eligibility\n");
    if problems.is_empty() {
        println!("This run may be used for gate G0.");
        return Ok(ExitCode::SUCCESS);
    }
    println!("This run may NOT be used for gate G0:\n");
    for problem in &problems {
        println!("- {problem}");
    }
    Ok(ExitCode::FAILURE)
}

/// What `bench-compare` was asked to do.
#[derive(Debug, PartialEq)]
struct CompareOptions {
    baseline: String,
    current: String,
    limit: f64,
    exploratory: bool,
}

impl CompareOptions {
    const USAGE: &'static str = "Usage: cargo xtask bench-compare <baseline-dir> <current-dir> [--exploratory [--max-drift <fraction>]]\n\nWithout --exploratory this is the gate check, and the drift limit is the approved 10%.";

    fn parse(args: &[String]) -> Result<Self, String> {
        let mut dirs = Vec::new();
        let mut limit = None;
        let mut exploratory = false;
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--exploratory" => exploratory = true,
                "--max-drift" => {
                    limit = Some(
                        rest.next()
                            .and_then(|value| value.parse::<f64>().ok())
                            .filter(|value| value.is_finite() && *value >= 0.0)
                            .ok_or_else(|| {
                                format!(
                                    "--max-drift expects a fraction such as 0.10\n{}",
                                    Self::USAGE
                                )
                            })?,
                    );
                }
                flag if flag.starts_with("--") => {
                    return Err(format!("unknown option `{flag}`\n{}", Self::USAGE));
                }
                dir => dirs.push(dir.to_owned()),
            }
        }
        if limit.is_some() && !exploratory {
            return Err(format!(
                "--max-drift changes the limit a gate comparison is held to, which is fixed at {:.0}%. It is accepted only with --exploratory, and an exploratory comparison is never a gate result.",
                100.0 * GATE_DRIFT
            ));
        }
        let [baseline, current]: [String; 2] =
            dirs.try_into().map_err(|_| Self::USAGE.to_owned())?;
        Ok(Self {
            baseline,
            current,
            limit: limit.unwrap_or(GATE_DRIFT),
            exploratory,
        })
    }
}

/// Prints p50 drift between two runs.
///
/// By default this is the gate check: both runs must be eligible gate runs of
/// the same experiment with every operation present and fully sampled, and no
/// operation may drift past the approved limit. `--exploratory` compares
/// whatever two runs share, reports the problems as warnings, and is never a
/// gate result.
pub fn compare(args: &[String]) -> CliResult {
    let options = CompareOptions::parse(args)?;
    let (limit, exploratory) = (options.limit, options.exploratory);
    let (before, after) = (load(&options.baseline)?, load(&options.current)?);
    let min_samples = if exploratory { 1 } else { GATE_SAMPLES };
    let mut comparison = repeatability(&before.report, &after.report, min_samples);
    if !exploratory {
        comparison
            .problems
            .extend(metadata_mismatches(&before.metadata, &after.metadata));
        for (name, loaded) in [("baseline", &before), ("current", &after)] {
            for problem in gate_problems(loaded) {
                let problem = format!("{name}: {problem}");
                if !comparison.problems.contains(&problem) {
                    comparison.problems.push(problem);
                }
            }
        }
    }

    println!(
        "| Arm | Scenario | Operation | Kind | Baseline p50 ms | Current p50 ms | Drift | Within limit |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    for row in &comparison.rows {
        println!(
            "| {} | {} | {} | {} | {:.1} | {:.1} | {:.1}% | {} |",
            row.arm,
            row.scenario,
            row.label,
            if row.probe { "probe" } else { "latency" },
            row.baseline_p50,
            row.current_p50,
            100.0 * row.drift,
            if row.drift <= limit { "yes" } else { "no" }
        );
    }
    println!(
        "\nWorst drift {:.1}% against a limit of {:.1}%.",
        100.0 * comparison.worst(),
        100.0 * limit
    );
    if !comparison.not_timed.is_empty() {
        println!(
            "\nProbes that did not end by themselves often enough in either run to be timed. This is a reliability finding in both runs, not a drift:\n"
        );
        for note in &comparison.not_timed {
            println!("- {note}");
        }
    }
    if !comparison.problems.is_empty() {
        let heading = if exploratory {
            "Warnings (exploratory comparison, not a gate result):"
        } else {
            "This comparison is NOT a valid gate result:"
        };
        println!("\n{heading}\n");
        for problem in &comparison.problems {
            println!("- {problem}");
        }
    }
    let passed = if exploratory {
        println!(
            "\nThis is an exploratory comparison. It is not a gate result, whatever it shows."
        );
        !comparison.rows.is_empty() && comparison.worst() <= limit
    } else {
        comparison.passes(limit)
    };
    Ok(if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Why `scratch` must not be removed now, given the runner identity and a
/// complete listing of the processes on the machine.
///
/// `recorded` are the daemons the run's own records name. They and the
/// listing are used only to refuse. Nothing here selects a process to signal.
fn cleanup_refusal(
    runner: &Identity,
    scratch: &Path,
    table: &ProcessTable,
    recorded: &[Identity],
) -> Option<String> {
    if table.is_alive(runner) {
        return Some(format!(
            "the run is still active (process {}). Stop it, or let it finish, first.",
            runner.pid
        ));
    }
    let using = table.using_profiles_inside(scratch);
    if !using.is_empty() {
        return Some(format!(
            "{} processes still run with a profile inside the scratch directory: {using:?}. This command stops nothing. Close them yourself, then run it again.",
            using.len()
        ));
    }
    let daemons: Vec<u32> = recorded
        .iter()
        .filter(|identity| table.is_alive(identity))
        .map(|identity| identity.pid)
        .collect();
    if !daemons.is_empty() {
        return Some(format!(
            "{} daemons the run recorded may still be running: {daemons:?}. This command stops nothing. Close them yourself, then run it again.",
            daemons.len()
        ));
    }
    None
}

/// Why `provenance` does not prove that its scratch directory was made by the
/// run in `dir`, or `None` when it does.
fn scratch_fault(provenance: &Provenance) -> Option<String> {
    let scratch = &provenance.scratch;
    let kind = match fs::symlink_metadata(scratch) {
        Ok(found) => found.file_type(),
        Err(error) => return Some(format!("cannot look at {}: {error}", scratch.display())),
    };
    if !kind.is_dir() {
        return Some(format!(
            "{} is a link or a file, not the directory the run made",
            scratch.display()
        ));
    }
    if fs::canonicalize(scratch).ok().as_deref() != Some(scratch.as_path()) {
        return Some(format!(
            "{} is reached through a link and is not where the run made its directory",
            scratch.display()
        ));
    }
    let proof = scratch.join(SCRATCH_PROOF);
    let is_file = fs::symlink_metadata(&proof).is_ok_and(|found| found.file_type().is_file());
    if !is_file || fs::read_to_string(&proof).ok().as_deref() != Some(provenance.nonce.as_str()) {
        return Some(format!(
            "{} does not hold this run's secret, so it was not made by this run",
            scratch.display()
        ));
    }
    None
}

/// Removes the scratch directory of a run that was interrupted, once nothing
/// is using it.
///
/// This command signals no process, ever. It acts only on a scratch directory
/// that the run directory's own `run.json` names and that holds the run's
/// secret, and only when the run is no longer going and no process the run
/// could have started is still alive. Otherwise it says what is in the way.
pub fn cleanup(args: &[String]) -> CliResult {
    let [dir] = args else {
        return Err("Usage: cargo xtask bench-cleanup <run-dir>".to_owned());
    };
    let dir = Path::new(dir);
    let provenance = Provenance::read(dir)?;
    if fs::symlink_metadata(&provenance.scratch).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        println!(
            "Nothing to clean: {} is gone.",
            provenance.scratch.display()
        );
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(fault) = scratch_fault(&provenance) {
        return Err(format!("{fault}. Nothing was removed."));
    }
    // Reject incomplete provenance even where process observation is unavailable.
    let runner = provenance.runner.as_ref().ok_or(
        "the run did not record which process ran it, so it cannot be told whether the run is still going. Nothing was removed.",
    )?;
    // A daemon is only ever looked for here to refuse, so a record that was
    // tampered with can at worst make this command do nothing.
    let recorded: Vec<Identity> = read_records(&dir.join("results.jsonl"))
        .map(|read| read.records)
        .unwrap_or_default()
        .iter()
        .filter(|record| record["type"] == "owned" && record["verified"] == true)
        .filter_map(|record| {
            Some(Identity {
                pid: u32::try_from(record["daemon"]["pid"].as_u64()?).ok()?,
                started: record["daemon"]["started"].as_str()?.to_owned(),
            })
        })
        .collect();
    let table = ProcessTable::capture().map_err(|error| {
        format!("the process table could not be read in full ({error}). Nothing was removed.")
    })?;
    if let Some(refusal) = cleanup_refusal(runner, &provenance.scratch, &table, &recorded) {
        return Err(format!("{refusal} Nothing was removed."));
    }
    fs::remove_dir_all(&provenance.scratch)
        .map_err(|error| format!("cannot remove {}: {error}", provenance.scratch.display()))?;
    println!("Removed {}", provenance.scratch.display());
    Ok(ExitCode::SUCCESS)
}

pub fn fixtures(args: &[String]) -> CliResult {
    if !args.is_empty() {
        return Err("Usage: cargo xtask fixtures".to_owned());
    }
    let server = FixtureServer::start().map_err(|error| error.to_string())?;
    println!("{}", server.url("/signup.html"));
    println!(
        "Serving fixtures on port {}. Press Ctrl-C to stop.",
        server.port()
    );
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snap_testkit::scenario::Count;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn browser() -> String {
        std::env::current_exe()
            .expect("current exe")
            .to_string_lossy()
            .into_owned()
    }

    fn fails<T>(result: Result<T, String>) -> String {
        match result {
            Err(error) => error,
            Ok(_) => panic!("expected an error"),
        }
    }

    fn parse(list: &[&str]) -> Options {
        Options::parse(&args(list)).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn formats_utc_timestamps() {
        let at = |seconds| utc_stamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_797_819_671), "2026-12-21T02:21:11Z");
    }

    #[test]
    fn run_ids_are_short_alphanumeric_and_differ() {
        let (first, second) = (run_id(), run_id());
        assert_eq!(first.len(), 9);
        assert!(first.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(first, second);
        assert_eq!(base36(35, 2), "0z");
        assert_eq!(base36(36, 2), "10");
    }

    #[test]
    fn arm_order_is_a_reproducible_permutation_per_scenario() {
        let order = arm_order(3, 4, 42);
        assert_eq!(order, arm_order(3, 4, 42));
        assert_eq!(order.len(), 4);
        for scenario in &order {
            let mut sorted = scenario.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, vec![0, 1, 2]);
        }
        assert_ne!(arm_order(3, 8, 42), arm_order(3, 8, 99));
    }

    #[test]
    fn the_g0_profile_runs_every_scenario_at_gate_sample_sizes() {
        let browser = browser();
        let smoke = parse(&["--browser", &browser]);
        assert_eq!(smoke.scenarios(), SMOKE_SCENARIOS.to_vec());
        assert_eq!(smoke.trials(Scenario::Warm), 10);
        assert_eq!(smoke.lifecycle(), "observe");
        // A plain run does not include the scenarios that stop processes.
        assert!(!smoke.scenarios().iter().any(|s| s.needs_kill_permit()));

        let g0 = parse(&["--browser", &browser, "--profile", "g0"]);
        assert_eq!(g0.scenarios(), Scenario::ALL.to_vec());
        assert_eq!(g0.trials(Scenario::Traps), 200);
        assert_eq!(g0.trials(Scenario::Cold), 200);
        assert_eq!(g0.trials(Scenario::Warm), 100);
        assert_eq!(parse(&["--browser", &browser, "--seed", "7"]).seed, Some(7));
    }

    fn gate_arms() -> Vec<String> {
        GATE_ARMS.iter().map(|arm| (*arm).to_owned()).collect()
    }

    #[test]
    fn only_the_untouched_g0_profile_plans_what_the_gate_plans() {
        let browser = browser();
        let plan = |list: &[&str]| parse(list).manifest(&gate_arms());
        assert_eq!(
            plan(&["--browser", &browser, "--profile", "g0"]),
            gate_manifest()
        );
        for narrowed in [
            vec!["--browser", &browser],
            vec![
                "--browser",
                &browser,
                "--profile",
                "g0",
                "--set",
                "frozen=20",
            ],
            vec!["--browser", &browser, "--profile", "g0", "--trials", "300"],
            vec![
                "--browser",
                &browser,
                "--profile",
                "g0",
                "--scenarios",
                "start,warm",
            ],
        ] {
            assert_ne!(plan(&narrowed), gate_manifest(), "{narrowed:?}");
        }
        // Fewer arms is another plan too.
        let g0 = parse(&["--browser", &browser, "--profile", "g0"]);
        assert_ne!(g0.manifest(&gate_arms()[..3]), gate_manifest());
        assert_eq!(gate_manifest().arms.len(), 4);
        assert_eq!(gate_manifest().arms[0].scenarios.len(), Scenario::ALL.len());
    }

    #[test]
    fn options_reject_bad_input() {
        let browser = browser();
        let error = |list: &[&str]| fails(Options::parse_with(&args(list), false));
        assert!(error(&["--browser", "/no/such/browser"]).contains("not found"));
        assert!(error(&["--browser", &browser, "--profile", "huge"]).contains("unknown profile"));
        assert!(
            error(&["--browser", &browser, "--scenarios", "nope"]).contains("unknown scenario")
        );
        assert!(error(&["--browser", &browser, "--set", "warm"]).contains("<scenario>=<n>"));
        assert!(error(&["--browser", &browser, "--trials"]).contains("needs a value"));
        assert!(error(&["--browser", &browser, "--wat"]).contains("unknown option"));
        // Zero trials would report a clean result from no evidence.
        assert!(error(&["--browser", &browser, "--trials", "0"]).contains("above zero"));
        assert!(error(&["--browser", &browser, "--set", "traps=0"]).contains("above zero"));
        // A ceiling below a tool's own limit would turn slow commands into hangs.
        assert!(error(&["--browser", &browser, "--ceiling-ms", "5000"]).contains("at least 62000"));
        assert!(error(&["--browser", &browser, "--browser-sha256", "abc"]).contains("64 hex"));
    }

    #[test]
    fn stopping_processes_has_to_be_asked_for_twice() {
        let browser = browser();
        let list = args(&["--browser", &browser, "--disposable-runner"]);
        // The flag alone, as someone might type on their own machine.
        let refused = fails(Options::parse_with(&list, false));
        assert!(refused.contains(DISPOSABLE_VARIABLE), "{refused}");
        // The flag and the runner's own statement.
        let options = Options::parse_with(&list, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(options.disposable);
        assert_eq!(options.lifecycle(), "disposable");
        // The runner's statement alone changes nothing.
        let plain = Options::parse_with(&args(&["--browser", &browser]), true);
        assert!(!plain.unwrap_or_else(|e| panic!("{e}")).disposable);
    }

    #[test]
    fn a_missing_launcher_is_an_error_not_a_dropped_arm() {
        let browser = browser();
        let empty = std::env::temp_dir().join(format!("snap-xtask-empty-{}", std::process::id()));
        fs::create_dir_all(&empty).expect("mkdir");
        let tools = empty.to_string_lossy().into_owned();
        let options = parse(&["--browser", &browser, "--tools", &tools]);
        let error = fails(adapters(&options));
        assert!(
            error.contains("the launcher for playwright-cli/default is missing"),
            "{error}"
        );
        let unknown = parse(&["--browser", &browser, "--tools", &tools, "--arms", "snap/x"]);
        assert!(fails(adapters(&unknown)).contains("unknown arm"));
        fs::remove_dir_all(empty).expect("cleanup");
    }

    #[test]
    fn last_line_skips_trailing_blank_lines_and_banners() {
        assert_eq!(last_line("╔══ update ══╗\n0.1.27\n\n"), "0.1.27");
        assert_eq!(last_line(""), "");
    }

    /// A directory for one test, with every link in its path resolved.
    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snap-xtask-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        fs::canonicalize(&dir).expect("canonical")
    }

    fn write_run(tag: &str, lines: &[Value], metadata: Option<Value>) -> PathBuf {
        let dir = temp(tag).join("run");
        let recorder = Recorder::create(&dir).expect("create run");
        for line in lines {
            recorder.write(line.clone()).expect("write");
        }
        if let Some(metadata) = metadata {
            fs::write(dir.join("metadata.json"), metadata.to_string()).expect("metadata");
        }
        dir
    }

    fn remove_run(dir: PathBuf) {
        fs::remove_dir_all(dir.parent().expect("parent")).expect("cleanup");
    }

    /// Metadata that describes a gate run in every respect.
    fn gate_metadata() -> Value {
        let arms: Vec<Value> = GATE_ARMS
            .iter()
            .map(|arm| {
                json!({"arm": arm, "role": "primary", "version": "1.0", "pinned_version": "1.0",
                       "version_matches_pin": true, "install": {"problem": null}, "config": {},
                       "tool_environment": {}})
            })
            .collect();
        json!({
            "schema": SCHEMA, "profile": "g0", "lifecycle": "disposable",
            "manifest": gate_manifest().to_json(),
            "command_ceiling_ms": 65_000,
            "host": {"os": "linux", "arch": "x86_64", "kernel": "6.8", "cpu": "cpu", "logical_cpus": 4},
            "node": {"version": "v22.1.0"},
            "browser": {"path": "/opt/chrome/chrome", "version": "Chrome 140", "sha256": "aa", "pinned_sha256": "aa"},
            "harness": {"git_commit": "abc", "git_dirty": false, "competitor_lock_sha256": "ff"},
            "arms": arms,
            // What a run might claim about itself. The gate does not read it.
            "gate_eligible": true, "gate_ineligible_because": [],
        })
    }

    /// The records of a complete, clean run of `manifest`: every planned
    /// trial passes with its effects confirmed, and every planned sample is
    /// there.
    fn clean_records(manifest: &Manifest) -> Vec<Value> {
        let mut lines = Vec::new();
        let mut next = 0;
        for plan in &manifest.arms {
            lines.push(
                json!({"type": "owned", "arm": plan.arm, "session": "s", "verified": true,
                              "runs_shared_browser": true}),
            );
            for (scenario, trials) in &plan.scenarios {
                let planned = scenario.plan(*trials);
                let mut samples = planned.samples.clone();
                for (case, count) in planned.cases {
                    let (Count::Exactly(count) | Count::AtLeast(count)) = count;
                    for trial in 0..count {
                        next += 1;
                        let id = format!("t{next}");
                        // The first case of a scenario carries its samples.
                        let mut effects = serde_json::Map::new();
                        for (label, attempts, probe) in &mut samples {
                            let take = (*attempts).min(if count == 1 { *attempts } else { 1 });
                            *attempts -= take;
                            for _ in 0..take {
                                lines.push(json!({"type": "command", "arm": plan.arm,
                                    "scenario": scenario.name(), "op": "op", "label": label,
                                    "trial_id": id, "probe": probe, "wall_ms": 10.0,
                                    "exit": i64::from(*probe), "timed_out": false,
                                    "stdio_held_open": false, "read_failed": false,
                                    "hang": null, "effect_ok": null, "stdout_bytes": 1}));
                            }
                            effects.insert(label.clone(), true.into());
                        }
                        lines.push(json!({"type": "trial", "arm": plan.arm,
                            "scenario": scenario.name(), "case": case, "trial": trial,
                            "trial_id": id, "verdict": "pass", "critical": [],
                            "effects_confirmed": effects, "observed": {}}));
                    }
                }
            }
            lines.push(json!({"type": "arm_end", "arm": plan.arm, "verified": true,
                              "leftover_processes": 0, "killed": 0, "still_alive": 0,
                              "credential_prompt_helper_running": false}));
        }
        lines.push(json!({"type": "complete", "browser_sha256": "aa", "cleanup_confirmed": true}));
        lines
    }

    fn loaded(lines: Vec<Value>, metadata: Value) -> Loaded {
        Loaded {
            report: Report::from_records(&snap_testkit::record::Records {
                records: lines,
                ..Default::default()
            }),
            metadata,
        }
    }

    /// The gate problems that remain once the unimplemented scenarios, which
    /// block every run for now, are set aside.
    fn other_problems(loaded: &Loaded) -> Vec<String> {
        gate_problems(loaded)
            .into_iter()
            .filter(|problem| !problem.contains("not implemented yet"))
            .collect()
    }

    #[test]
    fn a_complete_clean_gate_run_is_held_back_only_by_the_missing_scenarios() {
        let run = loaded(clean_records(&gate_manifest()), gate_metadata());
        assert_eq!(other_problems(&run), Vec::<String>::new());
        // And those alone keep G0 open, whatever the sample counts.
        let all = gate_problems(&run);
        assert_eq!(all.len(), GATE_SCENARIOS_NOT_IMPLEMENTED.len());
        assert!(all[0].contains("gate G0 also requires a scenario that is not implemented yet"));
    }

    #[test]
    fn an_empty_run_is_not_a_gate_result() {
        // What a file with one completion record and next to no metadata
        // looks like. Nothing in it is malformed. There is just nothing in it.
        let metadata = json!({"schema": SCHEMA, "browser": {"sha256": "mock"}});
        let complete = json!({"type": "complete", "browser_sha256": "mock"});
        let dir = write_run(
            "no-evidence",
            std::slice::from_ref(&complete),
            Some(metadata.clone()),
        );
        let run = load(&dir.to_string_lossy()).expect("load");
        assert!(run.report.integrity.problems().is_empty());
        let problems = other_problems(&run);
        for expected in [
            "profile is null, not \"g0\"",
            "the run's plan is not the gate plan",
            "the harness was not at a clean, known commit",
            "the browser was not checked against a pinned hash",
            "the run's arms are [], not the four gate arms",
            "playwright-cli/default: no end-of-run check for leftovers",
            "agent-browser/observe: traps/replaced_by_identical has 0 trials, the plan has exactly 200",
            "playwright-cli/settle0: warm/warm_click has 0 eligible samples, needs 100",
        ] {
            assert!(problems.iter().any(|p| p.contains(expected)), "{expected}");
        }
        let path = dir.to_string_lossy().into_owned();
        assert_eq!(
            code(report(&args(&[&path, "--gate"])).expect("report")),
            code(ExitCode::FAILURE)
        );

        // The same record twice under the same sequence number.
        let line = format!(
            "{{\"schema\":\"{SCHEMA}\",\"seq\":0,\"type\":\"complete\",\"browser_sha256\":\"mock\"}}\n"
        );
        fs::write(dir.join("results.jsonl"), line.repeat(2)).expect("write");
        let twice = load(&path).expect("load");
        let problems = twice.report.integrity.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("out of order at lines [2]"))
        );
        assert!(problems.iter().any(|p| p.contains("exactly once")));
        assert_eq!(
            code(report(&args(&[&path, "--gate"])).expect("report")),
            code(ExitCode::FAILURE)
        );
        // Well-formed gate metadata does not make an empty run a gate run.
        let empty = loaded(vec![complete], gate_metadata());
        assert!(other_problems(&empty).len() > 100);
        remove_run(dir);
    }

    #[test]
    fn a_run_is_judged_on_what_was_recorded_not_on_what_it_claims() {
        let problems_with = |pointer: &str, value: Value| {
            let mut metadata = gate_metadata();
            *metadata.pointer_mut(pointer).expect("field") = value;
            other_problems(&loaded(clean_records(&gate_manifest()), metadata))
        };
        // Each of these runs still says `gate_eligible: true` with no reasons.
        for (pointer, value, expected) in [
            ("/profile", json!("smoke"), "profile is \"smoke\""),
            (
                "/lifecycle",
                json!("observe"),
                "did not have a disposable runner",
            ),
            ("/schema", json!("snap-bench/v2"), "uses schema"),
            ("/harness/git_dirty", json!(true), "clean, known commit"),
            ("/harness/git_commit", Value::Null, "clean, known commit"),
            (
                "/harness/competitor_lock_sha256",
                Value::Null,
                "lockfile was not hashed",
            ),
            (
                "/browser/pinned_sha256",
                Value::Null,
                "not checked against a pinned hash",
            ),
            (
                "/browser/pinned_sha256",
                json!("bb"),
                "does not match its pinned hash",
            ),
            (
                "/browser/version",
                Value::Null,
                "did not report its version",
            ),
            ("/node/version", Value::Null, "node did not report"),
            (
                "/host/logical_cpus",
                Value::Null,
                "host is not fully described",
            ),
            (
                "/arms/2/version_matches_pin",
                json!(false),
                "agent-browser/default reports version",
            ),
            (
                "/arms/3/install/problem",
                json!("built from source"),
                "agent-browser/observe: built from source",
            ),
            (
                "/arms/0/install",
                Value::Null,
                "what is installed was not recorded",
            ),
            (
                "/arms/1/arm",
                json!("playwright-cli/custom"),
                "not the four gate arms",
            ),
        ] {
            let problems = problems_with(pointer, value);
            assert!(
                problems.iter().any(|p| p.contains(expected)),
                "{expected}: {problems:?}"
            );
        }
        // A plan with one scenario cut to fewer trials, with records to match.
        let mut narrowed = gate_manifest();
        narrowed.arms[0].scenarios[1].1 = 3;
        let mut metadata = gate_metadata();
        metadata["manifest"] = narrowed.to_json();
        let problems = other_problems(&loaded(clean_records(&narrowed), metadata));
        assert!(
            problems
                .iter()
                .any(|p| p.contains("the run's plan is not the gate plan"))
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("cold/close_leaves_nothing has 3 trials"))
        );
    }

    #[test]
    fn missing_repeated_or_unvouched_evidence_is_not_a_gate_result() {
        let problems = |edit: &dyn Fn(&mut Vec<Value>)| {
            let mut lines = clean_records(&gate_manifest());
            edit(&mut lines);
            other_problems(&loaded(lines, gate_metadata()))
        };
        let position = |lines: &[Value], kind: &str| {
            lines
                .iter()
                .position(|line| line["type"] == kind)
                .expect("record")
        };
        // One trial dropped, and its samples left behind.
        let dropped = problems(&|lines| {
            let at = lines
                .iter()
                .position(|l| l["case"] == "replaced_by_identical")
                .expect("trial");
            lines.remove(at);
        });
        assert!(
            dropped
                .iter()
                .any(|p| p.contains("traps/replaced_by_identical has 199 trials"))
        );
        // One trial repeated under the same ID.
        let repeated = problems(&|lines| {
            let at = position(lines, "trial");
            lines.insert(at, lines[at].clone());
        });
        assert!(repeated.iter().any(|p| p.contains("is recorded twice")));
        // A session with no verified daemon, and one not shown to run the
        // shared browser.
        let unverified = problems(&|lines| {
            let at = position(lines, "owned");
            lines[at]["verified"] = json!(false);
            lines[at]["runs_shared_browser"] = Value::Null;
        });
        assert!(
            unverified
                .iter()
                .any(|p| p.contains("1 of 4 sessions had no verified daemon"))
        );
        assert!(
            unverified
                .iter()
                .any(|p| p.contains("not shown to run the shared browser"))
        );
        // An arm whose end-of-run check failed, found leftovers, or is absent.
        let unchecked = problems(&|lines| {
            let at = position(lines, "arm_end");
            lines[at]["verified"] = json!(false);
        });
        assert!(
            unchecked
                .iter()
                .any(|p| p.contains("end-of-run check could not be made"))
        );
        let dirty = problems(&|lines| {
            let at = position(lines, "arm_end");
            lines[at]["still_alive"] = json!(2);
        });
        assert!(
            dirty
                .iter()
                .any(|p| p.contains("2 owned processes were still running"))
        );
        let absent = problems(&|lines| {
            let at = position(lines, "arm_end");
            lines.remove(at);
        });
        assert!(
            absent
                .iter()
                .any(|p| p.contains("no end-of-run check for leftovers"))
        );
        // A credential prompt, an error-path close, an unattributed process.
        let prompted = problems(&|lines| {
            let at = position(lines, "arm_end");
            lines[at]["credential_prompt_helper_running"] = json!(true);
        });
        assert!(
            prompted
                .iter()
                .any(|p| p.contains("credential prompt helper"))
        );
        let cleaned = problems(&|lines| lines.insert(0, json!({"type": "cleanup", "arm": "a"})));
        assert!(
            cleaned
                .iter()
                .any(|p| p.contains("closed on an error path"))
        );
        let foreign = problems(&|lines| {
            let at = position(lines, "trial");
            lines[at]["observed"] = json!({"unattributed_descendants": ["Updater"]});
        });
        assert!(foreign.iter().any(|p| p.contains("could not attribute")));
        // Samples whose effect was not confirmed, however clean they look.
        let unconfirmed = problems(&|lines| {
            for line in lines.iter_mut().filter(|l| l["type"] == "trial") {
                if line["effects_confirmed"]["warm_fill"] == true {
                    line["effects_confirmed"]["warm_fill"] = json!(false);
                }
            }
        });
        assert!(
            unconfirmed
                .iter()
                .any(|p| p.contains("warm/warm_fill has 0 eligible samples, needs 100"))
        );
        // The completion record missing, or not the last record.
        let unfinished = problems(&|lines| {
            lines.pop();
        });
        assert!(
            unfinished
                .iter()
                .any(|p| p.contains("did not record its completion"))
        );
        let trailing = problems(&|lines| lines.push(json!({"type": "cleanup", "arm": "a"})));
        assert!(
            trailing
                .iter()
                .any(|p| p.contains("did not record its completion"))
        );
    }

    #[test]
    fn a_browser_that_changed_during_the_run_is_not_a_gate_result() {
        const SAME: &str = "the browser executable was not shown to be the same";
        let problems_with = |hash: Value| {
            let mut lines = clean_records(&gate_manifest());
            let last = lines.len() - 1;
            lines[last]["browser_sha256"] = hash;
            other_problems(&loaded(lines, gate_metadata()))
        };
        assert_eq!(problems_with(json!("aa")), Vec::<String>::new());
        // Updated while the run was going, or never hashed at the end.
        assert!(problems_with(json!("bb"))[0].starts_with(SAME));
        assert!(problems_with(Value::Null)[0].starts_with(SAME));
    }

    fn sample(label: &str, wall: f64) -> Value {
        json!({"type": "command", "arm": "t/default", "scenario": "warm", "op": "op",
               "label": label, "trial_id": "t1", "probe": false, "wall_ms": wall, "exit": 0,
               "timed_out": false, "stdio_held_open": false, "read_failed": false,
               "hang": null, "effect_ok": true, "stdout_bytes": 1})
    }

    fn batch(labels: &[&str]) -> Value {
        let effects: serde_json::Map<String, Value> = labels
            .iter()
            .map(|label| ((*label).to_owned(), true.into()))
            .collect();
        json!({"type": "trial", "arm": "t/default", "scenario": "warm", "case": "warm_eval",
               "trial": 0, "trial_id": "t1", "verdict": "pass", "critical": [],
               "effects_confirmed": effects, "observed": {}})
    }

    fn run_compare(list: &[&str]) -> ExitCode {
        compare(&args(list)).unwrap_or_else(|error| panic!("{error}"))
    }

    fn code(exit: ExitCode) -> String {
        format!("{exit:?}")
    }

    #[test]
    fn the_drift_limit_of_a_gate_comparison_cannot_be_changed() {
        let parse = |list: &[&str]| CompareOptions::parse(&args(list));
        let gate = parse(&["a", "b"]).expect("gate");
        assert_eq!((gate.limit, gate.exploratory), (0.10, false));
        // Any limit, looser or stricter, is refused outside exploratory mode.
        for limit in ["0.35", "0.10", "0.01"] {
            let refused = fails(parse(&["a", "b", "--max-drift", limit]));
            assert!(refused.contains("fixed at 10%"), "{refused}");
            let refused = fails(parse(&["--max-drift", limit, "a", "b"]));
            assert!(refused.contains("only with --exploratory"), "{refused}");
        }
        let exploring = parse(&["a", "b", "--exploratory", "--max-drift", "0.35"]).expect("ok");
        assert_eq!((exploring.limit, exploring.exploratory), (0.35, true));
        assert_eq!(
            parse(&["--max-drift", "0.35", "--exploratory", "a", "b"])
                .expect("ok")
                .limit,
            0.35
        );
        assert!(
            fails(parse(&["a", "b", "--exploratory", "--max-drift", "-1"])).contains("fraction")
        );
        assert!(fails(parse(&["a", "b", "--wat"])).contains("unknown option"));
        assert!(fails(parse(&["a"])).contains("Usage"));
        assert!(fails(parse(&["a", "b", "c"])).contains("Usage"));
    }

    #[test]
    fn compare_fails_when_an_operation_is_missing_or_a_line_is_corrupt() {
        let complete = json!({"type": "complete"});
        let first = write_run(
            "cmp-first",
            &[
                sample("warm_eval", 100.0),
                sample("warm_click", 50.0),
                batch(&["warm_eval", "warm_click"]),
                complete.clone(),
            ],
            None,
        );
        let second = write_run(
            "cmp-second",
            &[
                sample("warm_eval", 100.0),
                batch(&["warm_eval"]),
                complete.clone(),
            ],
            None,
        );
        // Damage the second run the way a crashed writer or a bad disk would.
        let results = second.join("results.jsonl");
        let mut text = fs::read_to_string(&results).expect("read");
        text.insert_str(0, "{ this is not a record\n");
        fs::write(&results, text).expect("write");

        let (a, b) = (first.to_string_lossy(), second.to_string_lossy());
        // Even the lenient mode reports the damage. The strict default fails.
        assert_eq!(code(run_compare(&[&a, &b])), code(ExitCode::FAILURE));
        assert_eq!(
            code(run_compare(&[&a, &a, "--exploratory"])),
            code(ExitCode::SUCCESS)
        );
        let loaded = load(&b).expect("load");
        assert_eq!(loaded.report.integrity.corrupt_lines, vec![1]);
        let comparison = repeatability(&load(&a).expect("load").report, &loaded.report, 1);
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("warm_click is missing"))
        );
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("corrupt result lines"))
        );
        for dir in [first, second] {
            remove_run(dir);
        }
    }

    #[test]
    fn a_smoke_run_is_never_a_gate_result() {
        let mut metadata = gate_metadata();
        metadata["profile"] = json!("smoke");
        let dir = write_run(
            "gate",
            &[
                sample("warm_eval", 1.0),
                batch(&["warm_eval"]),
                json!({"type": "complete"}),
            ],
            Some(metadata),
        );
        let problems = gate_problems(&load(&dir.to_string_lossy()).expect("load"));
        assert!(problems.contains(&"profile is \"smoke\", not \"g0\"".to_owned()));
        let same = dir.to_string_lossy();
        // Two identical smoke runs drift by nothing, and are still no gate
        // result. Only the exploratory comparison accepts them.
        assert_eq!(code(run_compare(&[&same, &same])), code(ExitCode::FAILURE));
        assert_eq!(
            code(run_compare(&[&same, &same, "--exploratory"])),
            code(ExitCode::SUCCESS)
        );
        assert_eq!(
            code(report(&args(&[&same, "--gate"])).expect("report")),
            code(ExitCode::FAILURE)
        );
        assert_eq!(
            code(report(&args(&[&same])).expect("report")),
            code(ExitCode::SUCCESS)
        );
        remove_run(dir);
    }

    const LAUNCHD: &str = "    1     0   1200 Ss   Sun Dec 20 23:25:54 2026     /sbin/launchd\n";

    fn listing(rows: &str) -> ProcessTable {
        ProcessTable::parse(&format!("{LAUNCHD}{rows}")).expect("listing")
    }

    fn identity(pid: u32, started: &str) -> Identity {
        Identity {
            pid,
            started: started.to_owned(),
        }
    }

    /// A run directory and a scratch directory that belong together, as a run
    /// that ended some time ago left them.
    fn finished_run(tag: &str) -> (PathBuf, Provenance) {
        let root = temp(tag);
        let run_id = format!("b{}", base36(tag.len() as u64 * 7_919, 8));
        let provenance = Provenance {
            run_id: run_id.clone(),
            scratch: root.join(format!("sb-{run_id}")),
            nonce: nonce(),
            // A process that is not running: the ID of launchd with a start
            // time that is not its own.
            runner: Some(identity(1, "Thu Jan  1 00:00:00 1970")),
        };
        let run = root.join("run");
        fs::create_dir_all(&run).expect("run dir");
        fs::create_dir_all(provenance.scratch.join("a0").join("t")).expect("scratch");
        fs::write(provenance.scratch.join(SCRATCH_PROOF), &provenance.nonce).expect("proof");
        fs::write(
            run.join("run.json"),
            provenance.to_json("observe").to_string(),
        )
        .expect("run.json");
        (run, provenance)
    }

    fn run_cleanup(run: &Path) -> Result<ExitCode, String> {
        cleanup(&args(&[&run.to_string_lossy()]))
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_removes_the_scratch_directory_of_a_run_that_is_over() {
        let (run, provenance) = finished_run("cleanup-done");
        assert_eq!(
            code(run_cleanup(&run).expect("cleanup")),
            code(ExitCode::SUCCESS)
        );
        assert!(!provenance.scratch.exists());
        // A second time there is nothing left to do, and that is fine.
        assert_eq!(
            code(run_cleanup(&run).expect("cleanup")),
            code(ExitCode::SUCCESS)
        );
        remove_run(run);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_refuses_while_the_run_is_still_going() {
        let (run, mut provenance) = finished_run("cleanup-active");
        // The run is this very process.
        provenance.runner = ProcessTable::capture()
            .expect("ps")
            .identity(std::process::id());
        assert!(provenance.runner.is_some());
        fs::write(
            run.join("run.json"),
            provenance.to_json("observe").to_string(),
        )
        .expect("write");
        let refused = fails(run_cleanup(&run));
        assert!(refused.contains("still active"), "{refused}");
        assert!(refused.contains("Nothing was removed"));
        assert!(provenance.scratch.join("a0").join("t").is_dir());
        remove_run(run);
    }

    #[cfg(not(unix))]
    #[test]
    fn cleanup_preserves_scratch_without_process_observation() {
        let (run, provenance) = finished_run("cleanup-unsupported");
        let refused = fails(run_cleanup(&run));
        assert!(
            refused.contains("process table could not be read"),
            "{refused}"
        );
        assert!(provenance.scratch.join("a0").join("t").is_dir());
        remove_run(run);
    }

    #[test]
    fn cleanup_refuses_a_run_it_cannot_attribute() {
        let (run, provenance) = finished_run("cleanup-forged");
        let rewrite = |edit: &dyn Fn(&mut Value)| {
            let mut value = provenance.to_json("observe");
            edit(&mut value);
            fs::write(run.join("run.json"), value.to_string()).expect("write");
            fails(run_cleanup(&run))
        };
        // Another directory altogether, even one named like a scratch
        // directory, and even one that exists.
        let other = provenance.scratch.with_file_name("sb-bzzzzzzzz");
        fs::create_dir_all(&other).expect("other");
        let named = other.to_string_lossy().into_owned();
        assert!(rewrite(&|v| v["scratch"] = json!(named)).contains("own scratch directory"));
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
        assert!(rewrite(&|v| v["scratch"] = json!(home)).contains("own scratch directory"));
        assert!(
            rewrite(&|v| v["scratch"] = json!("sb-relative")).contains("own scratch directory")
        );
        // The right directory, the wrong secret.
        assert!(
            rewrite(&|v| v["nonce"] = json!("0123456789abcdef0123"))
                .contains("was not made by this run")
        );
        assert!(rewrite(&|v| v["nonce"] = json!("short")).contains("no secret"));
        // No record of who ran it, or a process ID that is not one.
        assert!(rewrite(&|v| v["runner"] = Value::Null).contains("did not record which process"));
        assert!(
            rewrite(&|v| v["runner"]["pid"] = json!(4_294_967_297_u64))
                .contains("did not record which process")
        );
        assert!(rewrite(&|v| v["run_id"] = json!("../../etc")).contains("no valid run ID"));
        assert!(rewrite(&|v| v["schema"] = json!("other/v1")).contains("not of schema"));
        // Nothing was touched by any of those.
        assert!(provenance.scratch.join("a0").join("t").is_dir() && other.is_dir());

        fs::remove_file(run.join("run.json")).expect("remove");
        assert!(fails(run_cleanup(&run)).contains("run.json is missing"));
        remove_run(run);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_follow_a_link_where_the_scratch_directory_should_be() {
        let (run, provenance) = finished_run("cleanup-link");
        // The scratch directory is swapped for a link to a directory that
        // holds the right secret but is somewhere else.
        let elsewhere = provenance.scratch.with_file_name("precious");
        fs::rename(&provenance.scratch, &elsewhere).expect("move");
        std::os::unix::fs::symlink(&elsewhere, &provenance.scratch).expect("link");
        let refused = fails(run_cleanup(&run));
        assert!(refused.contains("a link or a file"), "{refused}");
        assert!(elsewhere.join("a0").join("t").is_dir());
        // A plain file in its place is not removed either.
        fs::remove_file(&provenance.scratch).expect("unlink");
        fs::write(&provenance.scratch, "x").expect("file");
        assert!(fails(run_cleanup(&run)).contains("a link or a file"));
        // The secret itself replaced by a link to a file with the same text.
        fs::remove_file(&provenance.scratch).expect("remove");
        fs::rename(&elsewhere, &provenance.scratch).expect("move back");
        let proof = provenance.scratch.join(SCRATCH_PROOF);
        fs::rename(&proof, run.join("copy")).expect("move proof");
        std::os::unix::fs::symlink(run.join("copy"), &proof).expect("link proof");
        assert!(fails(run_cleanup(&run)).contains("was not made by this run"));
        remove_run(run);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_of_one_run_leaves_another_runs_directory_alone() {
        let (first, one) = finished_run("cleanup-one");
        let (second, two) = finished_run("cleanup-other-run");
        assert_ne!(one.scratch, two.scratch);
        assert_eq!(
            code(run_cleanup(&first).expect("cleanup")),
            code(ExitCode::SUCCESS)
        );
        assert!(!one.scratch.exists());
        assert!(two.scratch.join("a0").join("t").is_dir());
        remove_run(first);
        remove_run(second);
    }

    #[test]
    fn cleanup_waits_for_everything_that_may_still_use_the_directory() {
        let (run, provenance) = finished_run("cleanup-in-use");
        let refusal_for = |table: &ProcessTable, recorded: &[Identity]| {
            cleanup_refusal(
                provenance.runner.as_ref().expect("runner"),
                &provenance.scratch,
                table,
                recorded,
            )
        };
        #[cfg(unix)]
        {
            let profile = provenance.scratch.join("a0/t/p1");
            let rows = format!(
                "   40     1   9000 S    Mon Dec 21 12:14:26 2026     /Apps/Browser --headless --user-data-dir={}\n   41     1   9000 S    Mon Dec 21 12:14:27 2026     /usr/bin/tail -f {}/a0/w/log\n   50     1   5000 S    Mon Dec 21 12:14:25 2026     node daemon.js\n",
                profile.display(),
                provenance.scratch.display()
            );
            // A browser still runs with a profile inside the directory.
            let refusal = refusal_for(&listing(&rows), &[]).expect("refusal");
            assert!(
                refusal.contains("1 processes still run with a profile"),
                "{refusal}"
            );
            assert!(refusal.contains("[40]") && refusal.contains("stops nothing"));
        }
        // A daemon the run recorded is still running.
        let daemon = identity(50, "Mon Dec 21 12:14:25 2026");
        let quiet = "   50     1   5000 S    Mon Dec 21 12:14:25 2026     node daemon.js\n";
        let refusal = refusal_for(&listing(quiet), std::slice::from_ref(&daemon)).expect("refusal");
        assert!(refusal.contains("daemons the run recorded") && refusal.contains("[50]"));
        // The same ID belongs to something that started at another time.
        let reused = identity(50, "Mon Dec 21 09:00:00 2026");
        assert_eq!(refusal_for(&listing(quiet), &[reused]), None);
        // Someone only reading a file in there does not hold it open in a way
        // that matters, and is not the run's process either.
        let reader = format!(
            "   41     1   9000 S    Mon Dec 21 12:14:27 2026     /usr/bin/tail -f {}/a0/w/log\n",
            provenance.scratch.display()
        );
        assert_eq!(refusal_for(&listing(&reader), &[]), None);
        assert_eq!(refusal_for(&listing(""), &[daemon]), None);
        remove_run(run);
    }
}
