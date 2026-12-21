//! `cargo xtask bench` and its companions.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use snap_testkit::adapter::{AgentBrowser, PlaywrightCli, Settle, ToolAdapter};
use snap_testkit::fixture::FixtureServer;
use snap_testkit::process;
use snap_testkit::record::{Recorder, SCHEMA, read_records};
use snap_testkit::report::{Report, repeatability};
use snap_testkit::scenario::{Env, Scenario};

const BENCH_HELP: &str = "\
Usage: cargo xtask bench --browser <path> [options]

Runs each selected scenario against each selected tool configuration and writes
metadata.json, results.jsonl, artifacts/ and report.md to the output directory.

Options:
  --browser <path>      Browser executable every arm drives. Also read from
                        SNAP_BENCH_BROWSER.
  --tools <dir>         Directory holding the competitor launchers.
                        Default: benchmarks/competitors/node_modules/.bin
  --arms <list>         Comma-separated arms. Default: every arm whose launcher
                        exists. Arms: playwright-cli/default,
                        playwright-cli/settle0, agent-browser/default
  --scenarios <list>    Comma-separated scenarios, or `all`.
                        Default: start,cold,warm,flow,traps,freshness,frames
                        `all` adds: parallel,frozen,daemon-kill
  --profile <name>      Trial counts: `smoke` (default) or `g0`
  --trials <n>          Use n trials for every scenario
  --set <scenario>=<n>  Use n trials for one scenario. Repeatable.
  --deadline-ms <n>     Harness deadline per command. Default: 60000
  --out <dir>           Output directory. Default: target/bench/<UTC time>";

const DEFAULT_TOOLS: &str = "benchmarks/competitors/node_modules/.bin";
const DEFAULT_SCENARIOS: [Scenario; 7] = [
    Scenario::Start,
    Scenario::Cold,
    Scenario::Warm,
    Scenario::Flow,
    Scenario::Traps,
    Scenario::Freshness,
    Scenario::Frames,
];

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
        Scenario::Start | Scenario::Cold | Scenario::Warm | Scenario::Flow => 100,
        Scenario::Parallel => 50,
        Scenario::Traps
        | Scenario::Freshness
        | Scenario::Frames
        | Scenario::Frozen
        | Scenario::DaemonKill => 200,
    }
}

struct Options {
    browser: PathBuf,
    tools: PathBuf,
    arms: Option<Vec<String>>,
    scenarios: Vec<Scenario>,
    profile: String,
    trials: Option<usize>,
    overrides: Vec<(Scenario, usize)>,
    deadline: Duration,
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
            scenarios: DEFAULT_SCENARIOS.to_vec(),
            profile: "smoke".to_owned(),
            trials: None,
            overrides: Vec::new(),
            deadline: Duration::from_millis(60_000),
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
                "--scenarios" => options.scenarios = parse_scenarios(value()?)?,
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
                "--deadline-ms" => {
                    options.deadline = Duration::from_millis(parse_count(value()?)? as u64);
                }
                "--out" => options.out = Some(PathBuf::from(value()?)),
                other => return Err(format!("unknown option `{other}`\n\n{BENCH_HELP}")),
            }
        }
        if options.browser.as_os_str().is_empty() {
            return Err(format!(
                "no browser given. Pass --browser or set SNAP_BENCH_BROWSER.\n\n{BENCH_HELP}"
            ));
        }
        // Commands run in a per-arm working directory, so every path they are
        // given must be absolute.
        let absolute = |path: &Path| {
            std::path::absolute(path)
                .map_err(|error| format!("cannot resolve {}: {error}", path.display()))
        };
        options.browser = absolute(&options.browser)?;
        options.tools = absolute(&options.tools)?;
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

    fn trials(&self, scenario: Scenario) -> usize {
        if let Some((_, count)) = self.overrides.iter().rev().find(|(s, _)| *s == scenario) {
            return *count;
        }
        self.trials.unwrap_or_else(|| match self.profile.as_str() {
            "g0" => g0_trials(scenario),
            _ => smoke_trials(scenario),
        })
    }
}

fn parse_count(text: &str) -> Result<usize, String> {
    text.parse()
        .map_err(|_| format!("expected a whole number, got `{text}`"))
}

fn parse_scenarios(list: &str) -> Result<Vec<Scenario>, String> {
    if list == "all" {
        return Ok(Scenario::ALL.to_vec());
    }
    list.split(',')
        .map(|name| Scenario::parse(name).ok_or_else(|| format!("unknown scenario `{name}`")))
        .collect()
}

/// Builds the adapters whose launchers exist under `tools`.
fn adapters(options: &Options, run_id: &str) -> Result<Vec<Box<dyn ToolAdapter>>, String> {
    let playwright = options.tools.join("playwright-cli");
    let agent_browser = options.tools.join("agent-browser");
    let browser = &options.browser;
    let mut available: Vec<Box<dyn ToolAdapter>> = Vec::new();
    if playwright.exists() {
        for settle in [Settle::Default, Settle::Zero] {
            available.push(Box::new(PlaywrightCli::new(
                playwright.clone(),
                browser.clone(),
                settle,
            )));
        }
    }
    if agent_browser.exists() {
        available.push(Box::new(AgentBrowser::new(
            agent_browser,
            browser.clone(),
            format!("snapbench-{run_id}"),
        )));
    }
    let selected: Vec<Box<dyn ToolAdapter>> = match &options.arms {
        None => available,
        Some(wanted) => {
            for arm in wanted {
                if !available.iter().any(|tool| tool.arm() == arm) {
                    return Err(format!(
                        "arm `{arm}` is unknown or its launcher is missing under {}",
                        options.tools.display()
                    ));
                }
            }
            available
                .into_iter()
                .filter(|tool| wanted.iter().any(|arm| arm == tool.arm()))
                .collect()
        }
    };
    if selected.is_empty() {
        return Err(format!(
            "no tool launchers found under {}. See benchmarks/README.md for setup.",
            options.tools.display()
        ));
    }
    Ok(selected)
}

pub fn run(args: &[String]) -> CliResult {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{BENCH_HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let options = Options::parse(args)?;
    let started = SystemTime::now();
    let stamp = utc_stamp(started);
    let seed = started
        .duration_since(UNIX_EPOCH)
        .map_or(1, |elapsed| elapsed.as_nanos() as u64 | 1);
    let run_id = format!("b{}", base36(seed % 36_u64.pow(5), 5));
    let tools = adapters(&options, &run_id)?;
    let out = match &options.out {
        Some(out) => out.clone(),
        None => std::path::absolute(Path::new("target/bench").join(stamp.replace(':', "")))
            .map_err(|error| format!("cannot resolve the output directory: {error}"))?,
    };
    let io_error = |error: io::Error| format!("benchmark failed: {error}");

    let recorder = Recorder::create(&out).map_err(io_error)?;
    let fixtures = FixtureServer::start().map_err(io_error)?;
    let order = arm_order(tools.len(), options.scenarios.len(), seed);
    let metadata = metadata(&options, &tools, &run_id, &stamp, seed, &order);
    let pretty = serde_json::to_string_pretty(&metadata).map_err(|e| e.to_string())?;
    fs::write(out.join("metadata.json"), pretty).map_err(io_error)?;

    eprintln!("run {run_id}: writing to {}", out.display());
    for (index, scenario) in options.scenarios.iter().enumerate() {
        for &arm_index in &order[index] {
            let tool = tools[arm_index].as_ref();
            let trials = options.trials(*scenario);
            eprintln!("  {} x{trials} on {}", scenario.name(), tool.arm());
            let workdir = out.join("work").join(tool.arm().replace('/', "_"));
            fs::create_dir_all(&workdir).map_err(io_error)?;
            let env = Env::new(
                tool,
                &fixtures,
                &recorder,
                workdir,
                format!("{run_id}{arm_index}x{index}"),
                options.deadline,
            );
            scenario.run(&env, trials).map_err(io_error)?;
        }
    }
    for tool in &tools {
        tool.cleanup();
    }

    let records = read_records(&out.join("results.jsonl")).map_err(io_error)?;
    let report = Report::from_records(&records).to_markdown();
    fs::write(out.join("report.md"), &report).map_err(io_error)?;
    println!("{report}");
    eprintln!("raw results: {}", out.join("results.jsonl").display());
    Ok(ExitCode::SUCCESS)
}

/// The order arms run in for each scenario.
///
/// Arms are interleaved one scenario block at a time, in an order shuffled per
/// scenario, so no arm always runs first on a cold machine or last on a warm
/// one. The seed is written to the metadata so the order can be reproduced.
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

fn metadata(
    options: &Options,
    tools: &[Box<dyn ToolAdapter>],
    run_id: &str,
    stamp: &str,
    seed: u64,
    order: &[Vec<usize>],
) -> Value {
    let arms: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let version = Command::new(tool.program())
                .args(tool.version_args())
                .output()
                .ok()
                .map(|output| last_line(&String::from_utf8_lossy(&output.stdout)));
            json!({
                "arm": tool.arm(),
                "tool": tool.tool(),
                "program": tool.program(),
                "resolved_program": fs::canonicalize(tool.program()).ok(),
                "version": version,
                "config": tool.config(),
                "environment": tool.env().into_iter().collect::<std::collections::BTreeMap<_, _>>(),
            })
        })
        .collect();
    let scenarios: Vec<Value> = options
        .scenarios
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
    json!({
        "schema": SCHEMA,
        "run_id": run_id,
        "started_utc": stamp,
        "profile": options.profile,
        "command_deadline_ms": options.deadline.as_millis() as u64,
        "stdio_grace_ms": process::STDIO_GRACE.as_millis() as u64,
        "arm_order_seed": seed,
        "host": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "kernel": capture("uname", &["-srm"]),
        },
        "browser": {
            "path": options.browser,
            "version": capture_path(&options.browser, &["--version"]),
        },
        "harness": {
            "git_commit": capture("git", &["rev-parse", "HEAD"]),
            "git_dirty": capture("git", &["status", "--porcelain"]).map(|status| !status.is_empty()),
            "competitor_manifest": fs::read_to_string("benchmarks/competitors/package.json")
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .map(|manifest| manifest["dependencies"].clone()),
        },
        "arms": arms,
        "scenarios": scenarios,
    })
}

fn capture(program: &str, args: &[&str]) -> Option<String> {
    capture_path(Path::new(program), args)
}

fn capture_path(program: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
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

fn load_report(dir: &str) -> Result<Report, String> {
    let path = Path::new(dir).join("results.jsonl");
    let records =
        read_records(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    Ok(Report::from_records(&records))
}

pub fn report(args: &[String]) -> CliResult {
    let [dir] = args else {
        return Err("Usage: cargo xtask bench-report <result-dir>".to_owned());
    };
    println!("{}", load_report(dir)?.to_markdown());
    Ok(ExitCode::SUCCESS)
}

/// Prints p50 drift between two runs and fails when any operation moved more
/// than the limit. Gate G0 requires 10% or less.
pub fn compare(args: &[String]) -> CliResult {
    const USAGE: &str =
        "Usage: cargo xtask bench-compare <baseline-dir> <current-dir> [--max-drift <fraction>]";
    let (dirs, limit) = match args {
        [a, b] => ((a, b), 0.10),
        [a, b, flag, limit] if flag == "--max-drift" => (
            (a, b),
            limit
                .parse::<f64>()
                .map_err(|_| format!("--max-drift expects a fraction such as 0.10\n{USAGE}"))?,
        ),
        _ => return Err(USAGE.to_owned()),
    };
    let rows = repeatability(&load_report(dirs.0)?, &load_report(dirs.1)?);
    if rows.is_empty() {
        return Err("the two runs share no measured operation".to_owned());
    }
    println!("| Arm | Operation | Baseline p50 ms | Current p50 ms | Drift | Within limit |");
    println!("|---|---|---|---|---|---|");
    let mut worst: f64 = 0.0;
    for row in &rows {
        worst = worst.max(row.drift);
        println!(
            "| {} | {} | {:.1} | {:.1} | {:.1}% | {} |",
            row.arm,
            row.label,
            row.baseline_p50,
            row.current_p50,
            100.0 * row.drift,
            if row.drift <= limit { "yes" } else { "no" }
        );
    }
    println!(
        "\nWorst drift {:.1}% against a limit of {:.1}%.",
        100.0 * worst,
        100.0 * limit
    );
    Ok(if worst <= limit {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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

    #[test]
    fn formats_utc_timestamps() {
        let at = |seconds| utc_stamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_797_819_671), "2026-12-21T02:21:11Z");
    }

    #[test]
    fn base36_pads_to_width() {
        assert_eq!(base36(0, 5), "00000");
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
    fn options_apply_profile_then_trials_then_per_scenario_overrides() {
        let browser = browser();
        let options =
            Options::parse(&args(&["--browser", &browser])).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(options.trials(Scenario::Warm), 10);
        assert_eq!(options.scenarios, DEFAULT_SCENARIOS.to_vec());

        let options = Options::parse(&args(&[
            "--browser",
            &browser,
            "--profile",
            "g0",
            "--set",
            "frozen=20",
            "--scenarios",
            "all",
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(options.trials(Scenario::Traps), 200);
        assert_eq!(options.trials(Scenario::Frozen), 20);
        assert_eq!(options.scenarios, Scenario::ALL.to_vec());

        let options = Options::parse(&args(&[
            "--browser",
            &browser,
            "--trials",
            "7",
            "--set",
            "cold=2",
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(options.trials(Scenario::Flow), 7);
        assert_eq!(options.trials(Scenario::Cold), 2);
    }

    #[test]
    fn options_reject_bad_input() {
        let browser = browser();
        let error = |list: &[&str]| Options::parse(&args(list)).err().expect("an error");
        assert!(error(&["--browser", "/no/such/browser"]).contains("not found"));
        assert!(error(&["--browser", &browser, "--profile", "huge"]).contains("unknown profile"));
        assert!(
            error(&["--browser", &browser, "--scenarios", "nope"]).contains("unknown scenario")
        );
        assert!(error(&["--browser", &browser, "--set", "warm"]).contains("<scenario>=<n>"));
        assert!(error(&["--browser", &browser, "--trials"]).contains("needs a value"));
        assert!(error(&["--browser", &browser, "--wat"]).contains("unknown option"));
    }

    #[test]
    fn last_line_skips_trailing_blank_lines_and_banners() {
        assert_eq!(last_line("╔══ update ══╗\n0.1.27\n\n"), "0.1.27");
        assert_eq!(last_line(""), "");
    }
}
