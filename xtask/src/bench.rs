//! `cargo xtask bench` and its companions.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use snap_testkit::adapter::{AgentBrowser, ArmDirs, PlaywrightCli, Role, Settle, ToolAdapter};
use snap_testkit::fixture::FixtureServer;
use snap_testkit::metrics::{DEADLINE_SLACK, UNSTATED_LIMIT};
use snap_testkit::process::{self, Identity, ProcessTable, kill_owned};
use snap_testkit::record::{
    Recorder, SCHEMA, create_private_dir, create_private_file, read_records,
};
use snap_testkit::report::{Report, metadata_mismatches, repeatability};
use snap_testkit::scenario::{Env, Scenario};

const BENCH_HELP: &str = "\
Usage: cargo xtask bench --browser <path> [options]

Runs each selected scenario against each selected tool configuration and writes
metadata.json, results.jsonl, artifacts/ and report.md to a new run directory.

Options:
  --browser <path>      Browser executable every arm drives. Also read from
                        SNAP_BENCH_BROWSER.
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

Choosing arms, scenarios, or trial counts by hand makes a g0 run ineligible
for the gate. The run still completes and says so in its metadata.";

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
        let mut options = Self {
            browser: std::env::var_os("SNAP_BENCH_BROWSER")
                .map(PathBuf::from)
                .unwrap_or_default(),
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

    /// Why this invocation cannot produce a gate result, apart from anything
    /// found later about the host and the tools.
    fn ineligible(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.profile != "g0" {
            reasons.push(format!("profile is `{}`, not `g0`", self.profile));
        }
        if self.arms.is_some() {
            reasons.push("arms were chosen by hand".to_owned());
        }
        if self.scenarios.is_some() {
            reasons.push("scenarios were chosen by hand".to_owned());
        }
        if self.trials.is_some() || !self.overrides.is_empty() {
            reasons.push("trial counts were overridden".to_owned());
        }
        reasons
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
    let (metadata, ineligible) = metadata(
        &options, &tools, &dirs, &scenarios, &order, &run_id, &stamp, seed, &path, &node,
    );
    let pretty = serde_json::to_string_pretty(&metadata).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut file = create_private_file(&out.join("metadata.json")).map_err(io_error)?;
        file.write_all(pretty.as_bytes()).map_err(io_error)?;
    }

    eprintln!("run {run_id}: results in {}", out.display());
    if options.profile == "g0" && !ineligible.is_empty() {
        eprintln!("this run is NOT eligible for gate G0:");
        for reason in &ineligible {
            eprintln!("  - {reason}");
        }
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
        })
        .collect();

    // A failed scenario stops the run, and cleanup below still happens.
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

    // Every arm is swept for anything still carrying its scratch path. The
    // scratch directory is removed only when the sweep is confirmed clean.
    let mut swept = true;
    for env in &envs {
        swept &= env.sweep().is_ok();
    }
    drop(envs);
    if swept && cleanup_confirmed(&scratch) {
        let _ = fs::remove_dir_all(&scratch);
    } else {
        eprintln!(
            "scratch directory kept because cleanup could not be confirmed: {}\nRun `cargo xtask bench-cleanup {}` to finish.",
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
            // A browser that updates itself mid-run is a different browser.
            "browser_sha256": sha256(&options.browser),
        }))
        .map_err(io_error)?;

    let records = read_records(&out.join("results.jsonl")).map_err(io_error)?;
    let report = Report::from_records(&records).to_markdown();
    {
        use std::io::Write;
        let mut file = create_private_file(&out.join("report.md")).map_err(io_error)?;
        file.write_all(report.as_bytes()).map_err(io_error)?;
    }
    println!("{report}");
    eprintln!("raw results: {}", out.join("results.jsonl").display());
    Ok(ExitCode::SUCCESS)
}

/// Whether no live process still carries the run's scratch path.
fn cleanup_confirmed(scratch: &Path) -> bool {
    ProcessTable::capture().is_ok_and(|table| {
        table
            .with_marker(&format!("{}/", scratch.display()))
            .is_empty()
    })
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

/// Describes the run and decides whether it may count for gate G0.
#[allow(clippy::too_many_arguments)]
fn metadata(
    options: &Options,
    tools: &[Box<dyn ToolAdapter>],
    dirs: &[ArmDirs],
    scenarios: &[Scenario],
    order: &[Vec<usize>],
    run_id: &str,
    stamp: &str,
    seed: u64,
    path: &str,
    node: &Path,
) -> (Value, Vec<String>) {
    let mut ineligible = options.ineligible();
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
        if !matches {
            ineligible.push(format!(
                "{} reports version {:?}, and the lockfile pins {:?}",
                tool.arm(),
                version,
                pinned
            ));
        }
        let resolved = fs::canonicalize(tool.program()).ok();
        let install = install_evidence(tool.as_ref(), resolved.as_deref());
        if let Some(problem) = install["problem"].as_str() {
            ineligible.push(format!("{}: {problem}", tool.arm()));
        }
        arms.push(json!({
            "arm": tool.arm(),
            "tool": tool.tool(),
            "role": tool.role().as_str(),
            "program": tool.program(),
            "resolved_program": resolved,
            "version": version,
            "pinned_version": pinned,
            "version_matches_pin": matches,
            "install": install,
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

    let commit = capture("git", &["rev-parse", "HEAD"]);
    let dirty = capture("git", &["status", "--porcelain"]).map(|status| !status.is_empty());
    if commit.is_none() || dirty != Some(false) {
        ineligible.push("the harness is not at a clean, known commit".to_owned());
    }
    let browser_version = capture_path(&options.browser, &["--version"]);
    if browser_version.is_none() {
        ineligible.push("the browser did not report its version".to_owned());
    }
    let node_version = capture_path(node, &["--version"]);
    if node_version.is_none() {
        ineligible.push("node did not report its version".to_owned());
    }
    if ProcessTable::capture().is_err() {
        ineligible.push("process observation is not available on this system".to_owned());
    }
    let lock = options.tools.join("../../package-lock.json");
    let lock_hash = sha256(&lock);
    if lock_hash.is_none() {
        ineligible.push("the competitor lockfile could not be hashed".to_owned());
    }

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
    let value = json!({
        "schema": SCHEMA,
        "run_id": run_id,
        "started_utc": stamp,
        "profile": options.profile,
        "gate_eligible": ineligible.is_empty(),
        "gate_ineligible_because": ineligible,
        "command_ceiling_ms": options.ceiling.as_millis() as u64,
        "hang_rule": {
            "stated_timeout_slack_ms": DEADLINE_SLACK.as_millis() as u64,
            "limit_when_no_timeout_is_stated_ms": UNSTATED_LIMIT.as_millis() as u64,
        },
        "stdio_grace_ms": process::STDIO_GRACE.as_millis() as u64,
        "arm_order_seed": seed,
        "host": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "kernel": capture("uname", &["-srm"]),
            "cpu": cpu_model(),
            "logical_cpus": std::thread::available_parallelism().map(usize::from).ok(),
            "ci": std::env::var("GITHUB_ACTIONS").is_ok(),
            "runner": std::env::var("RUNNER_NAME").ok(),
        },
        "node": {"path": node, "version": node_version},
        "browser": {
            "path": options.browser,
            "resolved": fs::canonicalize(&options.browser).ok(),
            "version": browser_version,
            "sha256": sha256(&options.browser),
        },
        "harness": {
            "git_commit": commit,
            "git_dirty": dirty,
            "competitor_manifest": pinned_versions(&options.tools),
            "competitor_lock_sha256": lock_hash,
        },
        "isolation": {
            "scratch": dirs.first().and_then(|arm| arm.root.parent()),
            "path": path,
            "inherited_environment": "HOME, USER, LOGNAME and the variables Windows needs to start a process. Nothing else.",
            "home": "The user's own. A different home hides the macOS login keychain from the browser and raises a system dialog. Both tools start the browser with a mock keychain.",
        },
        "privacy": "Raw tool output is stored unredacted. Fixtures are synthetic. Files are created for the owner only.",
        "arms": arms,
        "scenarios": scenario_list,
    });
    (value, ineligible)
}

/// Evidence that an arm runs the artifact the lockfile describes.
///
/// `agent-browser` can fall back to downloading a release binary when its
/// platform package is absent. A gate run must use the npm package, whose
/// integrity the lockfile pins, so the installed binary is compared with it.
fn install_evidence(tool: &dyn ToolAdapter, resolved: Option<&Path>) -> Value {
    if tool.tool() != "agent-browser" {
        return json!({"source": "npm package pinned by the lockfile"});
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
    let same = match (&packaged, sha256(resolved)) {
        (Some(packaged), Some(hash)) => sha256(packaged).as_deref() == Some(hash.as_str()),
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
        "platform_package_binary": packaged,
        "matches_platform_package": same,
        "problem": problem,
    })
}

/// Runs a helper under a deadline and returns its trimmed stdout on success.
fn capture(program: &str, args: &[&str]) -> Option<String> {
    capture_path(Path::new(program), args)
}

fn capture_path(program: &Path, args: &[&str]) -> Option<String> {
    let outcome = process::run(Command::new(program).args(args), PROBE_DEADLINE).ok()?;
    outcome.ok().then(|| outcome.stdout.trim().to_owned())
}

fn cpu_model() -> Option<String> {
    capture("sysctl", &["-n", "machdep.cpu.brand_string"]).or_else(|| {
        fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, model)| model.trim().to_owned())
        })
    })
}

/// The SHA-256 of a file, from whichever system tool is present.
fn sha256(path: &Path) -> Option<String> {
    let file = path.to_str()?;
    capture("shasum", &["-a", "256", file])
        .or_else(|| capture("sha256sum", &[file]))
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
fn gate_problems(loaded: &Loaded) -> Vec<String> {
    let mut problems = loaded.report.integrity.problems();
    let metadata = &loaded.metadata;
    if metadata.is_null() {
        problems.push("metadata.json is missing or unreadable".to_owned());
        return problems;
    }
    if metadata["schema"] != SCHEMA {
        problems.push(format!(
            "the run uses schema {}, not {SCHEMA}",
            metadata["schema"]
        ));
    }
    for reason in metadata["gate_ineligible_because"]
        .as_array()
        .into_iter()
        .flatten()
    {
        problems.push(reason.as_str().unwrap_or("unspecified").to_owned());
    }
    let (started_with, ended_with) = (
        metadata["browser"]["sha256"].as_str(),
        loaded.report.integrity.browser_sha256_at_end.as_deref(),
    );
    if loaded.report.integrity.complete && (started_with.is_none() || started_with != ended_with) {
        problems.push(
            "the browser executable was not shown to be the same at the end of the run".to_owned(),
        );
    }
    let primary = metadata["arms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|arm| arm["role"] == Role::Primary.as_str())
        .filter_map(|arm| arm["arm"].as_str());
    for arm in primary {
        problems.extend(loaded.report.coverage_gaps(arm, GATE_TRIALS));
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

/// Prints p50 drift between two runs.
///
/// By default this is the gate check: both runs must be eligible gate runs of
/// the same experiment with every operation present and fully sampled, and no
/// operation may drift past the limit. `--exploratory` compares whatever two
/// runs share and reports the problems as warnings.
pub fn compare(args: &[String]) -> CliResult {
    const USAGE: &str = "Usage: cargo xtask bench-compare <baseline-dir> <current-dir> [--max-drift <fraction>] [--exploratory]";
    let mut dirs = Vec::new();
    let mut limit = 0.10;
    let mut exploratory = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--exploratory" => exploratory = true,
            "--max-drift" => {
                limit = rest
                    .next()
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .ok_or_else(|| {
                        format!("--max-drift expects a fraction such as 0.10\n{USAGE}")
                    })?;
            }
            flag if flag.starts_with("--") => {
                return Err(format!("unknown option `{flag}`\n{USAGE}"));
            }
            dir => dirs.push(dir),
        }
    }
    let [baseline, current] = dirs.as_slice() else {
        return Err(USAGE.to_owned());
    };
    let (before, after) = (load(baseline)?, load(current)?);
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
        "| Arm | Scenario | Operation | Baseline p50 ms | Current p50 ms | Drift | Within limit |"
    );
    println!("|---|---|---|---|---|---|---|");
    for row in &comparison.rows {
        println!(
            "| {} | {} | {} | {:.1} | {:.1} | {:.1}% | {} |",
            row.arm,
            row.scenario,
            row.label,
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

/// Finishes the cleanup of a run that was interrupted.
///
/// Only two kinds of process are signalled: one whose command line carries the
/// run's own scratch path, and a daemon the run recorded whose process ID and
/// start time both still match. Nothing is matched by tool name, so other
/// sessions of the same tools are left alone.
pub fn cleanup(args: &[String]) -> CliResult {
    let [dir] = args else {
        return Err("Usage: cargo xtask bench-cleanup <run-dir>".to_owned());
    };
    let dir = Path::new(dir);
    let metadata: Value = fs::read_to_string(dir.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or(
            "metadata.json is missing or unreadable, so nothing can be attributed to this run",
        )?;
    let scratch = metadata["isolation"]["scratch"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("sb-") && name.len() > 6)
        })
        .ok_or("the run's scratch directory is not recorded")?;

    let table = ProcessTable::capture().map_err(|error| error.to_string())?;
    let mut owned: BTreeSet<Identity> = table.with_marker(&format!("{}/", scratch.display()));
    let records = read_records(&dir.join("results.jsonl")).map_err(|error| error.to_string())?;
    for record in records.records.iter().filter(|r| r["type"] == "owned") {
        let daemon = &record["daemon"];
        if let (Some(pid), Some(started)) = (daemon["pid"].as_u64(), daemon["started"].as_str()) {
            owned.insert(Identity {
                pid: pid as u32,
                started: started.to_owned(),
            });
        }
    }
    let report = kill_owned(&owned, Duration::from_secs(5)).map_err(|error| error.to_string())?;
    println!(
        "{} recorded or marked processes: {} killed, {} no longer matched, {} still alive.",
        owned.len(),
        report.signalled,
        report.not_matching,
        report.survivors.len()
    );
    if !report.confirmed() || !cleanup_confirmed(&scratch) {
        return Err(format!(
            "cleanup is not confirmed. The scratch directory was kept: {}",
            scratch.display()
        ));
    }
    match fs::remove_dir_all(&scratch) {
        Ok(()) => println!("Removed {}", scratch.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot remove {}: {error}", scratch.display())),
    }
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

        let g0 = parse(&["--browser", &browser, "--profile", "g0"]);
        assert_eq!(g0.scenarios(), Scenario::ALL.to_vec());
        assert_eq!(g0.trials(Scenario::Traps), 200);
        assert_eq!(g0.trials(Scenario::Cold), 200);
        assert_eq!(g0.trials(Scenario::Warm), 100);
        assert!(g0.ineligible().is_empty());
        assert_eq!(parse(&["--browser", &browser, "--seed", "7"]).seed, Some(7));
    }

    #[test]
    fn hand_picked_runs_are_not_gate_eligible() {
        let browser = browser();
        assert_eq!(
            parse(&["--browser", &browser]).ineligible(),
            ["profile is `smoke`, not `g0`"]
        );
        let narrowed = parse(&[
            "--browser",
            &browser,
            "--profile",
            "g0",
            "--set",
            "frozen=20",
            "--scenarios",
            "start,warm",
            "--arms",
            "agent-browser/default",
        ]);
        assert_eq!(narrowed.trials(Scenario::Frozen), 20);
        assert_eq!(
            narrowed.ineligible(),
            [
                "arms were chosen by hand",
                "scenarios were chosen by hand",
                "trial counts were overridden"
            ]
        );
    }

    #[test]
    fn options_reject_bad_input() {
        let browser = browser();
        let error = |list: &[&str]| fails(Options::parse(&args(list)));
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

    fn write_run(tag: &str, lines: &[Value], metadata: Option<Value>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snap-xtask-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let recorder = Recorder::create(&dir).expect("create run");
        for line in lines {
            recorder.write(line.clone()).expect("write");
        }
        if let Some(metadata) = metadata {
            fs::write(dir.join("metadata.json"), metadata.to_string()).expect("metadata");
        }
        dir
    }

    fn sample(label: &str, wall: f64) -> Value {
        json!({"type": "command", "arm": "t/default", "scenario": "warm", "label": label,
               "wall_ms": wall, "exit": 0, "timed_out": false, "stdio_held_open": false,
               "hang": null, "effect_ok": true, "stdout_bytes": 1})
    }

    fn run_compare(list: &[&str]) -> ExitCode {
        compare(&args(list)).unwrap_or_else(|error| panic!("{error}"))
    }

    fn code(exit: ExitCode) -> String {
        format!("{exit:?}")
    }

    #[test]
    fn compare_fails_when_an_operation_is_missing_or_a_line_is_corrupt() {
        let complete = json!({"type": "complete"});
        let first = write_run(
            "cmp-first",
            &[
                sample("eval", 100.0),
                sample("click", 50.0),
                complete.clone(),
            ],
            None,
        );
        let second = write_run(
            "cmp-second",
            &[sample("eval", 100.0), complete.clone()],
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
                .any(|p| p.contains("click is missing"))
        );
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("corrupt result lines"))
        );
        for dir in [first, second] {
            fs::remove_dir_all(dir).expect("cleanup");
        }
    }

    #[test]
    fn a_smoke_run_is_never_a_gate_result() {
        let metadata = json!({
            "schema": SCHEMA, "gate_eligible": false,
            "gate_ineligible_because": ["profile is `smoke`, not `g0`"],
            "arms": [{"arm": "t/default", "role": "primary"}],
        });
        let dir = write_run(
            "gate",
            &[sample("eval", 1.0), json!({"type": "complete"})],
            Some(metadata),
        );
        let problems = gate_problems(&load(&dir.to_string_lossy()).expect("load"));
        assert!(problems.contains(&"profile is `smoke`, not `g0`".to_owned()));
        // Every case of every rate scenario is missing for the primary arm.
        assert!(
            problems
                .iter()
                .any(|p| p.contains("traps/replaced_by_identical has 0 conclusive"))
        );
        let same = dir.to_string_lossy();
        assert_eq!(code(run_compare(&[&same, &same])), code(ExitCode::FAILURE));
        assert_eq!(
            code(report(&args(&[&same, "--gate"])).expect("report")),
            code(ExitCode::FAILURE)
        );
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_browser_that_changed_during_the_run_is_not_a_gate_result() {
        const SAME: &str = "the browser executable was not shown to be the same";
        let metadata = json!({
            "schema": SCHEMA, "gate_eligible": true, "gate_ineligible_because": [],
            "browser": {"sha256": "aaaa"}, "arms": [],
        });
        let problems_with = |tag: &str, complete: Value| {
            let dir = write_run(tag, &[complete], Some(metadata.clone()));
            let problems = gate_problems(&load(&dir.to_string_lossy()).expect("load"));
            fs::remove_dir_all(dir).expect("cleanup");
            problems
        };
        let unchanged = json!({"type": "complete", "browser_sha256": "aaaa"});
        assert_eq!(
            problems_with("same-browser", unchanged),
            Vec::<String>::new()
        );
        // Updated while the run was going, or never hashed at the end.
        let updated = json!({"type": "complete", "browser_sha256": "bbbb"});
        assert!(problems_with("new-browser", updated)[0].starts_with(SAME));
        assert!(problems_with("no-hash", json!({"type": "complete"}))[0].starts_with(SAME));
    }

    #[test]
    fn cleanup_refuses_a_run_it_cannot_attribute() {
        let dir = write_run(
            "cleanup",
            &[],
            Some(json!({"isolation": {"scratch": "/tmp"}})),
        );
        let error = fails(cleanup(&args(&[&dir.to_string_lossy()])));
        assert!(
            error.contains("scratch directory is not recorded"),
            "{error}"
        );
        fs::remove_dir_all(dir).expect("cleanup");
    }
}
