//! Turns raw result records into the tables the roadmap gates read.
//!
//! Reports are derived data and can always be rebuilt from `results.jsonl`.
//! This module also decides whether a run may be used for a gate at all. It
//! fails closed: a corrupt line, an unknown record or outcome, a missing case,
//! too few conclusive trials, or a run that never finished makes the run
//! ineligible, and the report says why.
//!
//! The aggregation contract, which `PLAN.md` §6 repeats:
//!
//! - **Latency** is summarized per arm, scenario, and operation, over samples
//!   that exited 0 inside their deadline with their effect verified. Failed
//!   and hung samples are counted beside the summary and never inside it.
//! - **Critical failure rate** is trials with at least one critical class,
//!   divided by conclusive trials, over the cases of [`RATE_SCENARIOS`].
//!   Inconclusive trials are in neither number and are shown separately.
//! - **Freshness** is passes divided by conclusive trials, per case.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::metrics::{CriticalFailure, Summary, Verdict, drift, wilson_95};
use crate::record::Records;
use crate::scenario::Scenario;

/// The scenarios whose cases make up the critical failure rate.
///
/// The parallel scenario is left out because the flows of one round share a
/// machine and are not independent trials. The warm batches and the freshness
/// cases are measurements, reported in their own tables.
pub const RATE_SCENARIOS: [Scenario; 6] = [
    Scenario::Cold,
    Scenario::Flow,
    Scenario::Traps,
    Scenario::Frames,
    Scenario::Frozen,
    Scenario::DaemonKill,
];

/// Latency of one operation in one scenario for one arm.
#[derive(Debug, Clone, PartialEq)]
pub struct LatencyRow {
    pub arm: String,
    pub scenario: String,
    pub label: String,
    /// Order statistics over the eligible samples. `None` when there are none.
    pub summary: Option<Summary>,
    /// Every sample taken, eligible or not.
    pub samples: usize,
    /// Samples that exited non-zero, failed their output check, or hung.
    pub failed: usize,
    /// Samples that broke a deadline or left the caller's pipes open.
    pub hung: usize,
    /// Median bytes written to stdout by the eligible samples.
    pub stdout_bytes: f64,
}

impl LatencyRow {
    pub fn eligible(&self) -> usize {
        self.summary.map_or(0, |summary| summary.n)
    }
}

/// Outcomes of one case for one arm.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseRow {
    pub arm: String,
    pub scenario: String,
    pub case: String,
    pub pass: usize,
    pub fail: usize,
    pub inconclusive: usize,
    /// Trials that matched each critical failure class.
    pub critical: BTreeMap<CriticalFailure, usize>,
    /// Trials that matched at least one critical failure class.
    pub critical_trials: usize,
    /// For each boolean field in the observation, how many trials had it true.
    pub tallies: BTreeMap<String, usize>,
    /// For each numeric field in the observation, its median.
    pub medians: BTreeMap<String, f64>,
}

impl CaseRow {
    /// Trials with a verdict of pass or fail.
    pub fn conclusive(&self) -> usize {
        self.pass + self.fail
    }
}

/// What is wrong with a run's records, if anything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Integrity {
    pub corrupt_lines: Vec<usize>,
    pub truncated_tail: bool,
    pub missing_seq: usize,
    /// Records whose type, verdict, or critical class this version does not know.
    pub unknown: usize,
    /// The run wrote its completion record.
    pub complete: bool,
    /// Sessions that were closed by the error path, and leftovers the final
    /// sweep had to kill.
    pub cleanup_events: usize,
    pub swept_processes: usize,
    /// Trials in which a process started under the session was not provably
    /// the session's own. It was left running and the trial is inconclusive.
    pub unattributed: usize,
    /// The hash of the browser executable when the run completed.
    pub browser_sha256_at_end: Option<String>,
    /// Sessions whose tool started a browser other than the shared one.
    pub wrong_browser: usize,
    /// Arms after which a system credential prompt helper was running.
    pub credential_prompts_suspected: usize,
}

impl Integrity {
    /// The reasons the records cannot be trusted as a whole run.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.corrupt_lines.is_empty() {
            problems.push(format!("corrupt result lines: {:?}", self.corrupt_lines));
        }
        if self.truncated_tail {
            problems.push("the results file ends in a partial line".to_owned());
        }
        if self.missing_seq > 0 {
            problems.push(format!(
                "{} records are missing from the sequence",
                self.missing_seq
            ));
        }
        if self.unknown > 0 {
            problems.push(format!(
                "{} records have an unknown type, verdict, or critical class",
                self.unknown
            ));
        }
        if !self.complete {
            problems.push("the run did not record its completion".to_owned());
        }
        if self.wrong_browser > 0 {
            problems.push(format!(
                "{} sessions ran a browser other than the shared one",
                self.wrong_browser
            ));
        }
        problems
    }
}

/// Everything derived from one run's records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub integrity: Integrity,
    pub latency: Vec<LatencyRow>,
    pub cases: Vec<CaseRow>,
}

/// The critical failure rate of one arm over the rate scenarios.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmRate {
    pub arm: String,
    pub conclusive: usize,
    pub inconclusive: usize,
    pub critical_trials: usize,
    pub by_class: BTreeMap<CriticalFailure, usize>,
}

type LatencyKey = (String, String, String);

impl Report {
    /// Builds a report from the records of one run.
    pub fn from_records(read: &Records) -> Self {
        let mut integrity = Integrity {
            corrupt_lines: read.corrupt_lines.clone(),
            truncated_tail: read.truncated_tail,
            missing_seq: read.missing_seq,
            ..Integrity::default()
        };
        let mut samples: BTreeMap<LatencyKey, Vec<&Value>> = BTreeMap::new();
        let mut trials: BTreeMap<LatencyKey, Vec<&Value>> = BTreeMap::new();
        for record in &read.records {
            let field = |name: &str| record[name].as_str().unwrap_or_default().to_owned();
            match record["type"].as_str() {
                Some("command") => {
                    if let Some(label) = record["label"].as_str() {
                        samples
                            .entry((field("arm"), field("scenario"), label.to_owned()))
                            .or_default()
                            .push(record);
                    }
                }
                Some("trial") => {
                    integrity.unattributed +=
                        usize::from(record["observed"]["unattributed_descendants"].is_array());
                    trials
                        .entry((field("arm"), field("scenario"), field("case")))
                        .or_default()
                        .push(record);
                }
                Some("complete") => {
                    integrity.complete = true;
                    integrity.browser_sha256_at_end =
                        record["browser_sha256"].as_str().map(str::to_owned);
                }
                Some("cleanup") => integrity.cleanup_events += 1,
                Some("sweep") => {
                    integrity.swept_processes +=
                        record["leftover_processes"].as_u64().unwrap_or(0) as usize;
                    integrity.credential_prompts_suspected +=
                        usize::from(record["credential_prompt_helper_running"] == true);
                }
                Some("owned") => {
                    integrity.wrong_browser += usize::from(record["runs_shared_browser"] == false);
                }
                _ => integrity.unknown += 1,
            }
        }

        let latency = samples
            .into_iter()
            .map(|((arm, scenario, label), records)| {
                let eligible: Vec<&&Value> = records.iter().filter(|r| is_eligible(r)).collect();
                let walls: Vec<f64> = eligible
                    .iter()
                    .filter_map(|r| r["wall_ms"].as_f64())
                    .collect();
                let bytes: Vec<f64> = eligible
                    .iter()
                    .filter_map(|r| r["stdout_bytes"].as_f64())
                    .collect();
                LatencyRow {
                    arm,
                    scenario,
                    label,
                    summary: Summary::of(&walls),
                    samples: records.len(),
                    failed: records.len() - eligible.len(),
                    hung: records.iter().filter(|r| !r["hang"].is_null()).count(),
                    stdout_bytes: Summary::of(&bytes).map_or(0.0, |s| s.p50),
                }
            })
            .collect();

        let cases = trials
            .into_iter()
            .map(|((arm, scenario, case), records)| {
                case_row(arm, scenario, case, &records, &mut integrity.unknown)
            })
            .collect();

        Self {
            integrity,
            latency,
            cases,
        }
    }

    /// The arms present in this report, in name order.
    pub fn arms(&self) -> Vec<String> {
        let arms: BTreeSet<String> = self
            .latency
            .iter()
            .map(|row| row.arm.clone())
            .chain(self.cases.iter().map(|row| row.arm.clone()))
            .collect();
        arms.into_iter().collect()
    }

    /// The critical failure rate of `arm` over [`RATE_SCENARIOS`].
    pub fn rate(&self, arm: &str) -> ArmRate {
        let mut rate = ArmRate {
            arm: arm.to_owned(),
            conclusive: 0,
            inconclusive: 0,
            critical_trials: 0,
            by_class: BTreeMap::new(),
        };
        let counted = |row: &&CaseRow| {
            row.arm == arm && RATE_SCENARIOS.iter().any(|s| s.name() == row.scenario)
        };
        for row in self.cases.iter().filter(counted) {
            rate.conclusive += row.conclusive();
            rate.inconclusive += row.inconclusive;
            rate.critical_trials += row.critical_trials;
            for (class, count) in &row.critical {
                *rate.by_class.entry(*class).or_default() += count;
            }
        }
        rate
    }

    /// Cases of the rate scenarios that are missing or have fewer than
    /// `required` conclusive trials for `arm`.
    pub fn coverage_gaps(&self, arm: &str, required: usize) -> Vec<String> {
        let mut gaps = Vec::new();
        for scenario in RATE_SCENARIOS {
            for case in scenario.cases() {
                let conclusive = self
                    .cases
                    .iter()
                    .find(|row| {
                        row.arm == arm && row.scenario == scenario.name() && row.case == *case
                    })
                    .map_or(0, CaseRow::conclusive);
                // A session is closed once per scenario run unless a trial
                // forces a restart, so its count does not scale with trials.
                let needed = if *case == "session_close" {
                    1
                } else {
                    required
                };
                if conclusive < needed {
                    gaps.push(format!(
                        "{arm}: {}/{case} has {conclusive} conclusive trials, needs {needed}",
                        scenario.name()
                    ));
                }
            }
        }
        gaps
    }

    /// Renders the report as Markdown tables.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let problems = self.integrity.problems();
        let _ = writeln!(out, "## Integrity\n");
        if problems.is_empty() {
            let _ = writeln!(out, "Records are intact and the run completed.");
        } else {
            let _ = writeln!(out, "**These results are not usable for a gate:**\n");
            for problem in &problems {
                let _ = writeln!(out, "- {problem}");
            }
        }
        if self.integrity.cleanup_events > 0 || self.integrity.swept_processes > 0 {
            let _ = writeln!(
                out,
                "\nCleanup had work to do: {} sessions closed on an error path, {} leftover processes killed by the final sweep.",
                self.integrity.cleanup_events, self.integrity.swept_processes
            );
        }

        if self.integrity.unattributed > 0 {
            let _ = writeln!(
                out,
                "\n{} trial(s) saw a process started under the session that is not provably the session's own, such as an updater the browser's vendor installed. It was left running, its command line is in the trial record, and the trial is inconclusive.",
                self.integrity.unattributed
            );
        }

        if self.integrity.credential_prompts_suspected > 0 {
            let _ = writeln!(
                out,
                "\n**A system credential prompt helper was running after {} arm(s).** A prompt blocks the browser until a person answers it, so timings from this run may be distorted.",
                self.integrity.credential_prompts_suspected
            );
        }

        let _ = writeln!(out, "\n## Latency\n");
        let _ = writeln!(
            out,
            "Summaries cover samples that exited 0 inside their deadline with their effect verified.\n"
        );
        let _ = writeln!(
            out,
            "| Arm | Scenario | Operation | Eligible | p50 ms | p95 ms | min ms | max ms | Failed | Hung | Median stdout bytes |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|---|---|");
        for row in &self.latency {
            let figures = match row.summary {
                Some(s) => format!("{:.1} | {:.1} | {:.1} | {:.1}", s.p50, s.p95, s.min, s.max),
                None => "— | — | — | —".to_owned(),
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} of {} | {figures} | {} | {} | {:.0} |",
                row.arm,
                row.scenario,
                row.label,
                row.eligible(),
                row.samples,
                row.failed,
                row.hung,
                row.stdout_bytes
            );
        }

        let _ = writeln!(out, "\n## Cases\n");
        let _ = writeln!(
            out,
            "| Arm | Scenario | Case | Pass | Fail | Inconclusive | Critical trials | Critical classes | Observed |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|");
        for row in &self.cases {
            let classes = if row.critical.is_empty() {
                "none".to_owned()
            } else {
                row.critical
                    .iter()
                    .map(|(class, count)| format!("{} {count}", class.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let attempted = row.conclusive() + row.inconclusive;
            let mut observed: Vec<String> = row
                .tallies
                .iter()
                .map(|(key, count)| format!("{key} {count}/{attempted}"))
                .collect();
            observed.extend(
                row.medians
                    .iter()
                    .map(|(key, median)| format!("{key} median {median:.1}")),
            );
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                row.arm,
                row.scenario,
                row.case,
                row.pass,
                row.fail,
                row.inconclusive,
                row.critical_trials,
                classes,
                observed.join("; ")
            );
        }

        let scenarios: Vec<&str> = RATE_SCENARIOS.iter().map(|s| s.name()).collect();
        let _ = writeln!(out, "\n## Critical failure rate\n");
        let _ = writeln!(
            out,
            "Trials with at least one critical class, over conclusive trials of: {}. Inconclusive trials are in neither number. The parallel scenario is excluded because its flows are not independent.\n",
            scenarios.join(", ")
        );
        let _ = writeln!(
            out,
            "| Arm | Class | Trials with class | Conclusive trials | Rate | Wilson 95% interval | Inconclusive |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|");
        for arm in self.arms() {
            let rate = self.rate(&arm);
            if rate.conclusive + rate.inconclusive == 0 {
                continue;
            }
            let mut line = |class: &str, events: usize| {
                let (low, high) = wilson_95(events, rate.conclusive);
                let share = if rate.conclusive == 0 {
                    0.0
                } else {
                    100.0 * events as f64 / rate.conclusive as f64
                };
                let _ = writeln!(
                    out,
                    "| {arm} | {class} | {events} | {} | {share:.1}% | {:.1}% to {:.1}% | {} |",
                    rate.conclusive,
                    100.0 * low,
                    100.0 * high,
                    rate.inconclusive
                );
            };
            line("any", rate.critical_trials);
            for class in CriticalFailure::ALL {
                line(
                    class.as_str(),
                    rate.by_class.get(&class).copied().unwrap_or(0),
                );
            }
        }

        let fresh: Vec<&CaseRow> = self
            .cases
            .iter()
            .filter(|row| row.scenario == Scenario::Freshness.name() && row.case != "session_close")
            .collect();
        if !fresh.is_empty() {
            let _ = writeln!(out, "\n## Freshness\n");
            let _ = writeln!(
                out,
                "Share of conclusive trials in which the next command saw the update.\n"
            );
            let _ = writeln!(
                out,
                "| Arm | Case | Saw update | Conclusive | Share | Inconclusive |"
            );
            let _ = writeln!(out, "|---|---|---|---|---|---|");
            for row in fresh {
                let share = if row.conclusive() == 0 {
                    "—".to_owned()
                } else {
                    format!("{:.0}%", 100.0 * row.pass as f64 / row.conclusive() as f64)
                };
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {share} | {} |",
                    row.arm,
                    row.case,
                    row.pass,
                    row.conclusive(),
                    row.inconclusive
                );
            }
        }
        out
    }
}

/// A latency sample counts when it exited 0 inside its deadline, both pipes
/// closed, and its effect check, if it had one, passed.
fn is_eligible(record: &Value) -> bool {
    record["exit"].as_i64() == Some(0)
        && record["timed_out"] != true
        && record["stdio_held_open"] != true
        && record["hang"].is_null()
        && record["effect_ok"] != false
}

fn case_row(
    arm: String,
    scenario: String,
    case: String,
    records: &[&Value],
    unknown: &mut usize,
) -> CaseRow {
    let mut row = CaseRow {
        arm,
        scenario,
        case,
        pass: 0,
        fail: 0,
        inconclusive: 0,
        critical: BTreeMap::new(),
        critical_trials: 0,
        tallies: BTreeMap::new(),
        medians: BTreeMap::new(),
    };
    let mut numbers: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for record in records {
        match record["verdict"].as_str().and_then(Verdict::parse) {
            Some(Verdict::Pass) => row.pass += 1,
            Some(Verdict::Fail) => row.fail += 1,
            Some(Verdict::Inconclusive) => row.inconclusive += 1,
            // A trial without a known verdict is not evidence of anything.
            None => {
                *unknown += 1;
                row.inconclusive += 1;
            }
        }
        let mut classes = BTreeSet::new();
        for name in record["critical"].as_array().into_iter().flatten() {
            match name.as_str().and_then(CriticalFailure::parse) {
                Some(class) => {
                    classes.insert(class);
                }
                None => *unknown += 1,
            }
        }
        if !classes.is_empty() {
            row.critical_trials += 1;
        }
        for class in classes {
            *row.critical.entry(class).or_default() += 1;
        }
        for (key, value) in record["observed"].as_object().into_iter().flatten() {
            match value {
                Value::Bool(flag) => {
                    *row.tallies.entry(key.clone()).or_default() += usize::from(*flag);
                }
                Value::Number(number) => {
                    numbers
                        .entry(key.clone())
                        .or_default()
                        .extend(number.as_f64());
                }
                _ => {}
            }
        }
    }
    row.medians = numbers
        .into_iter()
        .filter_map(|(key, values)| Some((key, Summary::of(&values)?.p50)))
        .collect();
    row
}

/// The change in p50 for one operation between two runs of the same arm.
#[derive(Debug, Clone, PartialEq)]
pub struct DriftRow {
    pub arm: String,
    pub scenario: String,
    pub label: String,
    pub baseline_p50: f64,
    pub current_p50: f64,
    /// Relative change as a fraction.
    pub drift: f64,
}

/// The result of comparing two runs for repeatability.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Comparison {
    pub rows: Vec<DriftRow>,
    /// Reasons the two runs are not a valid repeatability pair.
    pub problems: Vec<String>,
}

impl Comparison {
    pub fn worst(&self) -> f64 {
        self.rows.iter().map(|row| row.drift).fold(0.0, f64::max)
    }

    /// The pair is valid and no operation drifted by more than `limit`.
    pub fn passes(&self, limit: f64) -> bool {
        self.problems.is_empty() && !self.rows.is_empty() && self.worst() <= limit
    }
}

/// Compares p50 latency between two runs.
///
/// Gate G0 asks for every operation in two full runs. The comparison therefore
/// fails closed: both runs must be intact and complete, must have measured
/// exactly the same operations, and every operation must have at least
/// `min_samples` eligible samples in both. An operation present in only one
/// run is a problem, not a row to skip.
pub fn repeatability(baseline: &Report, current: &Report, min_samples: usize) -> Comparison {
    let mut out = Comparison::default();
    for (name, report) in [("baseline", baseline), ("current", current)] {
        for problem in report.integrity.problems() {
            out.problems.push(format!("{name}: {problem}"));
        }
    }
    let key = |row: &LatencyRow| (row.arm.clone(), row.scenario.clone(), row.label.clone());
    let before: BTreeMap<LatencyKey, &LatencyRow> =
        baseline.latency.iter().map(|row| (key(row), row)).collect();
    let after: BTreeMap<LatencyKey, &LatencyRow> =
        current.latency.iter().map(|row| (key(row), row)).collect();
    for ((arm, scenario, label), row) in &before {
        let name = format!("{arm} {scenario}/{label}");
        let Some(other) = after.get(&(arm.clone(), scenario.clone(), label.clone())) else {
            out.problems
                .push(format!("{name} is missing from the current run"));
            continue;
        };
        for (which, side) in [("baseline", row), ("current", other)] {
            if side.eligible() < min_samples.max(1) {
                out.problems.push(format!(
                    "{name} has {} eligible samples in the {which} run, needs {}",
                    side.eligible(),
                    min_samples.max(1)
                ));
            }
        }
        if let (Some(a), Some(b)) = (row.summary, other.summary) {
            out.rows.push(DriftRow {
                arm: arm.clone(),
                scenario: scenario.clone(),
                label: label.clone(),
                baseline_p50: a.p50,
                current_p50: b.p50,
                drift: drift(a.p50, b.p50),
            });
        }
    }
    for (arm, scenario, label) in after.keys() {
        if !before.contains_key(&(arm.clone(), scenario.clone(), label.clone())) {
            out.problems.push(format!(
                "{arm} {scenario}/{label} is missing from the baseline run"
            ));
        }
    }
    out
}

/// The metadata fields two runs must share to be compared, as `(name, value)`.
///
/// Paths inside the run's scratch directory differ between runs by design and
/// are not included.
fn comparable(metadata: &Value) -> Vec<(String, Value)> {
    let mut fields = vec![
        ("schema".to_owned(), metadata["schema"].clone()),
        ("profile".to_owned(), metadata["profile"].clone()),
        (
            "command ceiling".to_owned(),
            metadata["command_ceiling_ms"].clone(),
        ),
        ("host os".to_owned(), metadata["host"]["os"].clone()),
        (
            "host architecture".to_owned(),
            metadata["host"]["arch"].clone(),
        ),
        ("host kernel".to_owned(), metadata["host"]["kernel"].clone()),
        ("host cpu".to_owned(), metadata["host"]["cpu"].clone()),
        (
            "browser version".to_owned(),
            metadata["browser"]["version"].clone(),
        ),
        (
            "browser path".to_owned(),
            metadata["browser"]["path"].clone(),
        ),
        (
            "harness commit".to_owned(),
            metadata["harness"]["git_commit"].clone(),
        ),
        (
            "competitor lockfile".to_owned(),
            metadata["harness"]["competitor_lock_sha256"].clone(),
        ),
        (
            "scenarios and trial counts".to_owned(),
            scenario_counts(metadata),
        ),
    ];
    for arm in metadata["arms"].as_array().into_iter().flatten() {
        let name = arm["arm"].as_str().unwrap_or("?");
        fields.push((format!("{name} version"), arm["version"].clone()));
        fields.push((format!("{name} settings"), arm["config"].clone()));
        fields.push((
            format!("{name} environment"),
            arm["tool_environment"].clone(),
        ));
    }
    fields
}

fn scenario_counts(metadata: &Value) -> Value {
    metadata["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| serde_json::json!([s["scenario"], s["trials"]]))
        .collect()
}

/// Why two runs' metadata do not describe the same experiment.
pub fn metadata_mismatches(baseline: &Value, current: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let after: BTreeMap<String, Value> = comparable(current).into_iter().collect();
    let before = comparable(baseline);
    for (name, value) in &before {
        match after.get(name) {
            Some(other) if other == value => {}
            Some(other) => problems.push(format!("{name} differs: {value} against {other}")),
            None => problems.push(format!("{name} is missing from the current run")),
        }
    }
    let known: BTreeSet<&String> = before.iter().map(|(name, _)| name).collect();
    for name in after.keys().filter(|name| !known.contains(name)) {
        problems.push(format!("{name} is missing from the baseline run"));
    }
    for (which, metadata) in [("baseline", baseline), ("current", current)] {
        if metadata["harness"]["git_dirty"] != false {
            problems.push(format!("the {which} run was not made from a clean commit"));
        }
        if metadata["harness"]["git_commit"].is_null() {
            problems.push(format!(
                "the {which} run does not record its harness commit"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::SCHEMA;
    use serde_json::json;

    fn command(arm: &str, label: Option<&str>, wall: f64, exit: i64) -> Value {
        json!({"type": "command", "arm": arm, "scenario": "warm", "op": "eval", "label": label,
               "wall_ms": wall, "exit": exit, "timed_out": false, "stdio_held_open": false,
               "hang": null, "effect_ok": null, "stdout_bytes": 10})
    }

    fn trial(arm: &str, scenario: &str, case: &str, verdict: &str, critical: &[&str]) -> Value {
        json!({"type": "trial", "arm": arm, "scenario": scenario, "case": case, "trial": 0,
               "verdict": verdict, "critical": critical, "observed": {"handler_ran": verdict == "fail", "wall_ms": 8.0}})
    }

    fn records(mut list: Vec<Value>, complete: bool) -> Records {
        if complete {
            list.push(json!({"type": "complete"}));
        }
        Records {
            records: list,
            ..Records::default()
        }
    }

    fn report(list: Vec<Value>) -> Report {
        Report::from_records(&records(list, true))
    }

    #[test]
    fn latency_uses_only_samples_whose_work_is_verified() {
        let mut hung = command("a", Some("warm_eval"), 60_000.0, 0);
        hung["hang"] = json!("stated_deadline");
        let mut lied = command("a", Some("warm_eval"), 1.0, 0);
        lied["effect_ok"] = json!(false);
        let mut pipes = command("a", Some("warm_eval"), 2.0, 0);
        pipes["stdio_held_open"] = json!(true);
        let report = report(vec![
            command("a", Some("warm_eval"), 4.0, 0),
            command("a", Some("warm_eval"), 6.0, 0),
            // A fast failure must not make the operation look fast.
            command("a", Some("warm_eval"), 0.5, 1),
            hung,
            lied,
            pipes,
            // Setup commands carry no label and are never samples.
            command("a", None, 900.0, 0),
        ]);
        let row = &report.latency[0];
        assert_eq!(
            (row.samples, row.eligible(), row.failed, row.hung),
            (6, 2, 4, 1)
        );
        let summary = row.summary.expect("summary");
        assert_eq!((summary.p50, summary.max), (4.0, 6.0));
    }

    #[test]
    fn latency_is_kept_apart_by_scenario() {
        let mut parallel = command("a", Some("flow_click"), 900.0, 0);
        parallel["scenario"] = json!("parallel");
        let mut serial = command("a", Some("flow_click"), 100.0, 0);
        serial["scenario"] = json!("flow");
        let report = report(vec![parallel, serial]);
        assert_eq!(report.latency.len(), 2);
        let flow = report
            .latency
            .iter()
            .find(|r| r.scenario == "flow")
            .expect("flow row");
        assert_eq!(flow.summary.expect("summary").p50, 100.0);
    }

    #[test]
    fn cases_separate_pass_fail_and_inconclusive() {
        let report = report(vec![
            trial("a", "traps", "occluded", "pass", &[]),
            trial("a", "traps", "occluded", "fail", &["false_success"]),
            trial("a", "traps", "occluded", "fail", &["false_success", "hang"]),
            trial("a", "traps", "occluded", "inconclusive", &[]),
        ]);
        let row = &report.cases[0];
        assert_eq!(
            (row.pass, row.fail, row.inconclusive, row.critical_trials),
            (1, 2, 1, 2)
        );
        assert_eq!(row.critical[&CriticalFailure::FalseSuccess], 2);
        assert_eq!(row.critical[&CriticalFailure::Hang], 1);
        assert_eq!(row.tallies["handler_ran"], 2);
        assert_eq!(row.medians["wall_ms"], 8.0);
        assert!(report.integrity.problems().is_empty());
    }

    #[test]
    fn rate_counts_conclusive_trials_of_the_rate_scenarios_only() {
        let report = report(vec![
            trial("a", "traps", "occluded", "pass", &[]),
            trial(
                "a",
                "traps",
                "replaced_by_identical",
                "fail",
                &["wrong_target"],
            ),
            trial("a", "traps", "dialog", "inconclusive", &[]),
            // Not independent trials, so not in the rate.
            trial("a", "parallel", "signup_x4", "fail", &["hang"]),
            // A measurement, not a reliability trial.
            trial("a", "freshness", "timer_800ms", "fail", &[]),
            trial("b", "traps", "occluded", "pass", &[]),
        ]);
        let rate = report.rate("a");
        assert_eq!(
            (rate.conclusive, rate.inconclusive, rate.critical_trials),
            (2, 1, 1)
        );
        assert_eq!(rate.by_class[&CriticalFailure::WrongTarget], 1);
        assert!(!rate.by_class.contains_key(&CriticalFailure::Hang));
        let markdown = report.to_markdown();
        assert!(
            markdown.contains("| a | any | 1 | 2 | 50.0% |"),
            "{markdown}"
        );
        assert!(markdown.contains("| a | wrong_target | 1 | 2 | 50.0% |"));
        assert!(markdown.contains("| a | timer_800ms | 0 | 1 | 0% | 0 |"));
    }

    #[test]
    fn unknown_types_verdicts_and_classes_make_a_run_unusable() {
        let report = report(vec![
            json!({"type": "mystery"}),
            trial("a", "traps", "occluded", "clean", &[]),
            trial("a", "traps", "occluded", "fail", &["retargeted"]),
        ]);
        assert_eq!(report.integrity.unknown, 3);
        // An unknown verdict is never a pass and an unknown class is never zero.
        assert_eq!(report.cases[0].pass, 0);
        assert_eq!(report.cases[0].inconclusive, 1);
        assert!(report.integrity.problems()[0].contains("unknown"));
        assert!(report.to_markdown().contains("not usable for a gate"));
    }

    #[test]
    fn an_unfinished_or_damaged_run_is_reported() {
        let mut read = records(vec![trial("a", "traps", "occluded", "pass", &[])], false);
        read.corrupt_lines = vec![7];
        read.missing_seq = 2;
        let problems = Report::from_records(&read).integrity.problems();
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("did not record its completion"))
        );
    }

    #[test]
    fn coverage_gaps_name_missing_and_under_sampled_cases() {
        let report = report(vec![
            trial("a", "frozen", "frozen_page", "pass", &[]),
            trial("a", "frozen", "frozen_page", "inconclusive", &[]),
        ]);
        let gaps = report.coverage_gaps("a", 2);
        assert!(
            gaps.contains(&"a: frozen/frozen_page has 1 conclusive trials, needs 2".to_owned())
        );
        assert!(
            gaps.iter()
                .any(|gap| gap.contains("daemon-kill/daemon_killed has 0"))
        );
        assert!(
            gaps.iter()
                .any(|gap| gap.contains("traps/session_close has 0 conclusive trials, needs 1"))
        );
    }

    #[test]
    fn repeatability_fails_closed_on_a_missing_operation() {
        let first = report(vec![
            command("a", Some("eval"), 100.0, 0),
            command("a", Some("click"), 50.0, 0),
        ]);
        let second = report(vec![command("a", Some("eval"), 108.0, 0)]);
        let comparison = repeatability(&first, &second, 1);
        assert_eq!(comparison.rows.len(), 1);
        assert!((comparison.worst() - 0.08).abs() < 1e-9);
        assert_eq!(
            comparison.problems,
            ["a warm/click is missing from the current run"]
        );
        assert!(!comparison.passes(0.10));

        let reversed = repeatability(&second, &first, 1);
        assert_eq!(
            reversed.problems,
            ["a warm/click is missing from the baseline run"]
        );
    }

    #[test]
    fn repeatability_fails_closed_on_corrupt_incomplete_or_thin_runs() {
        let good = report(vec![command("a", Some("eval"), 100.0, 0)]);
        assert!(repeatability(&good, &good, 1).passes(0.10));

        let mut damaged = records(vec![command("a", Some("eval"), 100.0, 0)], false);
        damaged.corrupt_lines = vec![2];
        let comparison = repeatability(&good, &Report::from_records(&damaged), 1);
        assert_eq!(comparison.worst(), 0.0);
        assert!(!comparison.passes(0.10));
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("current: corrupt result lines"))
        );
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("did not record its completion"))
        );

        // One sample is not the sample size a gate asks for.
        let thin = repeatability(&good, &good, 100);
        assert!(thin.problems[0].contains("has 1 eligible samples in the baseline run, needs 100"));

        // Every sample failed, so there is nothing to compare.
        let failed = report(vec![command("a", Some("eval"), 1.0, 1)]);
        assert!(!repeatability(&failed, &failed, 1).passes(0.10));
    }

    fn metadata(version: &str, dirty: bool) -> Value {
        json!({
            "schema": SCHEMA, "profile": "g0", "command_ceiling_ms": 65000,
            "host": {"os": "linux", "arch": "x86_64", "kernel": "k", "cpu": "c"},
            "browser": {"version": "Chrome 1", "path": "/b"},
            "harness": {"git_commit": "abc", "git_dirty": dirty, "competitor_lock_sha256": "f00"},
            "scenarios": [{"scenario": "warm", "trials": 100}],
            "arms": [{"arm": "t/default", "version": version, "config": {}, "tool_environment": {}}],
        })
    }

    #[test]
    fn metadata_must_describe_the_same_experiment() {
        let base = metadata("1.0", false);
        assert!(metadata_mismatches(&base, &base).is_empty());

        let problems = metadata_mismatches(&base, &metadata("1.1", false));
        assert_eq!(
            problems,
            ["t/default version differs: \"1.0\" against \"1.1\""]
        );

        let mut other = metadata("1.0", false);
        other["scenarios"][0]["trials"] = json!(10);
        other["browser"]["version"] = json!("Chrome 2");
        other["arms"] = json!([]);
        let problems = metadata_mismatches(&base, &other);
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("browser version differs"))
        );
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("scenarios and trial counts differs"))
        );
        assert!(
            problems
                .iter()
                .any(|p| p == "t/default version is missing from the current run")
        );

        let problems = metadata_mismatches(&metadata("1.0", true), &base);
        assert_eq!(
            problems,
            ["the baseline run was not made from a clean commit"]
        );
    }
}
