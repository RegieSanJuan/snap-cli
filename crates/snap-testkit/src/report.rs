//! Turns raw result records into the tables the roadmap gates read.
//!
//! Reports are derived data and can always be rebuilt from `results.jsonl`.
//! This module also decides whether a run may be used for a gate at all. It
//! fails closed, and it does not take a run's word for anything: every record
//! is checked for its shape, and the whole run is checked against the
//! [`Manifest`] of what a complete run records. An empty file, a missing or
//! repeated trial, a sample without a trial, an unverified session, or an arm
//! that was not confirmed clean makes the run ineligible, and the report says
//! why.
//!
//! The aggregation contract, which `PLAN.md` §6 repeats:
//!
//! - **Latency** is summarized per arm, scenario, and operation, over samples
//!   that exited 0 inside their deadline and whose effect the trial they
//!   belong to confirmed from evidence other than the exit status. Failed,
//!   hung, and unconfirmed samples are counted beside the summary and never
//!   inside it.
//! - **Probes** are commands that are expected to be refused. They are
//!   summarized over the samples that ended by themselves, whatever their
//!   exit status, and are shown apart from latency.
//! - **Critical failure rate** is trials with at least one critical class,
//!   divided by conclusive trials, over the cases of [`RATE_SCENARIOS`] other
//!   than the per-session close. Every such case has the same number of
//!   trials in a complete run, so each weighs the same. Inconclusive trials
//!   are in neither number and are shown separately.
//! - **Every critical outcome is listed**, in or out of that rate.
//! - **Freshness** is passes divided by conclusive trials, per case.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::metrics::{CriticalFailure, Summary, Verdict, drift, wilson_95};
use crate::record::Records;
use crate::scenario::{Count, SESSION_CLOSE, Scenario};

/// The scenarios whose cases make up the critical failure rate.
///
/// The parallel scenario is left out because the flows of one round share a
/// machine and are not independent trials. The warm batches and the freshness
/// cases are measurements, reported in their own tables. Their critical
/// outcomes are still listed.
pub const RATE_SCENARIOS: [Scenario; 6] = [
    Scenario::Cold,
    Scenario::Flow,
    Scenario::Traps,
    Scenario::Frames,
    Scenario::Frozen,
    Scenario::DaemonKill,
];

/// The ways a command record may say it broke a deadline.
const HANG_KINDS: [&str; 4] = [
    "ceiling",
    "stated_deadline",
    "unstated_limit",
    "stdio_held_open",
];
/// Most structural faults listed one by one. The rest are counted.
const FAULTS_LISTED: usize = 20;

/// Whether `scenario`/`case` is one of the equally weighted rate cases.
fn in_rate(scenario: &str, case: &str) -> bool {
    case != SESSION_CLOSE && RATE_SCENARIOS.iter().any(|s| s.name() == scenario)
}

/// Latency of one operation in one scenario for one arm.
#[derive(Debug, Clone, PartialEq)]
pub struct LatencyRow {
    pub arm: String,
    pub scenario: String,
    pub label: String,
    /// The operation is a probe: a command expected to be refused.
    pub probe: bool,
    /// Order statistics over the eligible samples. `None` when there are none.
    pub summary: Option<Summary>,
    /// Every sample taken, eligible or not.
    pub samples: usize,
    /// Samples that exited non-zero, failed their output check, or hung.
    /// Always zero for a probe, whose samples are expected to be refused.
    pub failed: usize,
    /// Samples that broke a deadline or left the caller's pipes open.
    pub hung: usize,
    /// Samples whose effect no trial confirmed. They may look clean.
    pub unconfirmed: usize,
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

    /// Every trial recorded, whatever its verdict.
    pub fn attempted(&self) -> usize {
        self.conclusive() + self.inconclusive
    }
}

/// What an arm's end-of-run look for leftover processes found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArmEnd {
    /// The process table was read and the count below is known.
    pub verified: bool,
    /// Processes the arm proved it owned that were still running.
    pub still_alive: usize,
}

/// What is wrong with a run's records, if anything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Integrity {
    pub corrupt_lines: Vec<usize>,
    pub truncated_tail: bool,
    pub out_of_sequence: Vec<usize>,
    /// Records that are not shaped as this version writes them, or that
    /// contradict themselves or each other. The first few are described.
    pub faults: Vec<String>,
    /// How many structural faults there are in all.
    pub fault_count: usize,
    /// The run wrote exactly one completion record, as its last record.
    pub complete: bool,
    /// Sessions that had to be closed by an error path.
    pub cleanup_events: usize,
    /// Sessions opened, and how many of them had no verified daemon or did
    /// not run the shared browser.
    pub sessions: usize,
    pub unverified_sessions: usize,
    pub wrong_browser: usize,
    /// The end-of-run look for leftovers, per arm.
    pub arm_ends: BTreeMap<String, ArmEnd>,
    /// Trials in which a process started under the session was not provably
    /// the session's own. It was left running and the trial is inconclusive.
    pub unattributed: usize,
    /// The hash of the browser executable when the run completed.
    pub browser_sha256_at_end: Option<String>,
    /// Whether the run, as it completed, confirmed that every arm was clean
    /// and nothing was still using its scratch directory.
    pub cleanup_confirmed: Option<bool>,
    /// Arms after which a system credential prompt helper was running.
    pub credential_prompts_suspected: usize,
}

impl Integrity {
    fn fault(&mut self, what: String) {
        self.fault_count += 1;
        if self.faults.len() < FAULTS_LISTED {
            self.faults.push(what);
        }
    }

    /// The reasons the records cannot be trusted as the record of a run.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.corrupt_lines.is_empty() {
            problems.push(format!("corrupt result lines: {:?}", self.corrupt_lines));
        }
        if self.truncated_tail {
            problems.push("the results file ends in a partial line".to_owned());
        }
        if !self.out_of_sequence.is_empty() {
            problems.push(format!(
                "records are missing, repeated, or out of order at lines {:?}",
                self.out_of_sequence
            ));
        }
        for fault in &self.faults {
            problems.push(fault.clone());
        }
        if self.fault_count > self.faults.len() {
            problems.push(format!(
                "{} more malformed records",
                self.fault_count - self.faults.len()
            ));
        }
        if !self.complete {
            problems.push(
                "the run did not record its completion, exactly once, as its last record"
                    .to_owned(),
            );
        }
        problems
    }

    /// The reasons the run's sessions and cleanup cannot be vouched for.
    ///
    /// These do not make the records unreadable, but a gate must not rest on
    /// a run with any of them.
    pub fn evidence_problems(&self, arms: &[String]) -> Vec<String> {
        let mut problems = Vec::new();
        if self.unverified_sessions > 0 {
            problems.push(format!(
                "{} of {} sessions had no verified daemon",
                self.unverified_sessions, self.sessions
            ));
        }
        if self.wrong_browser > 0 {
            problems.push(format!(
                "{} of {} sessions were not shown to run the shared browser",
                self.wrong_browser, self.sessions
            ));
        }
        if self.cleanup_events > 0 {
            problems.push(format!(
                "{} sessions had to be closed on an error path",
                self.cleanup_events
            ));
        }
        for arm in arms {
            match self.arm_ends.get(arm) {
                None => problems.push(format!("{arm}: no end-of-run check for leftovers")),
                Some(end) if !end.verified => {
                    problems.push(format!("{arm}: the end-of-run check could not be made"));
                }
                Some(end) if end.still_alive > 0 => problems.push(format!(
                    "{arm}: {} owned processes were still running at the end",
                    end.still_alive
                )),
                Some(_) => {}
            }
        }
        if self.credential_prompts_suspected > 0 {
            problems.push(format!(
                "a system credential prompt helper was running after {} arm(s)",
                self.credential_prompts_suspected
            ));
        }
        if self.cleanup_confirmed != Some(true) {
            problems.push(
                "the run did not confirm, as it completed, that nothing of it was left running"
                    .to_owned(),
            );
        }
        problems
    }
}

/// One arm's share of a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmPlan {
    pub arm: String,
    /// Each scenario the arm runs and its trial count.
    pub scenarios: Vec<(Scenario, usize)>,
}

/// What a complete run records: every arm, scenario, case, and latency
/// operation, with how often. A run is checked against this, so missing,
/// repeated, or unplanned evidence is noticed whatever the run says of itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub arms: Vec<ArmPlan>,
}

impl Manifest {
    /// The same `scenarios` for each of `arms`.
    pub fn uniform(arms: &[String], scenarios: &[(Scenario, usize)]) -> Self {
        Self {
            arms: arms
                .iter()
                .map(|arm| ArmPlan {
                    arm: arm.clone(),
                    scenarios: scenarios.to_vec(),
                })
                .collect(),
        }
    }

    pub fn to_json(&self) -> Value {
        self.arms
            .iter()
            .map(|plan| {
                let scenarios: Vec<Value> = plan
                    .scenarios
                    .iter()
                    .map(
                        |(scenario, trials)| json!({"scenario": scenario.name(), "trials": trials}),
                    )
                    .collect();
                json!({"arm": plan.arm, "scenarios": scenarios})
            })
            .collect()
    }

    /// Reads what [`Manifest::to_json`] wrote. `None` when any part of it is
    /// missing or unknown.
    pub fn from_json(value: &Value) -> Option<Self> {
        let arms = value
            .as_array()?
            .iter()
            .map(|plan| {
                let scenarios = plan["scenarios"]
                    .as_array()?
                    .iter()
                    .map(|entry| {
                        let scenario = Scenario::parse(entry["scenario"].as_str()?)?;
                        Some((scenario, usize::try_from(entry["trials"].as_u64()?).ok()?))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(ArmPlan {
                    arm: plan["arm"].as_str()?.to_owned(),
                    scenarios,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { arms })
    }
}

/// Everything derived from one run's records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub integrity: Integrity,
    pub latency: Vec<LatencyRow>,
    pub cases: Vec<CaseRow>,
}

/// The critical failure rate of one arm over the rate cases.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmRate {
    pub arm: String,
    pub conclusive: usize,
    pub inconclusive: usize,
    pub critical_trials: usize,
    pub by_class: BTreeMap<CriticalFailure, usize>,
}

type LatencyKey = (String, String, String);

/// A string field that must be present.
fn text<'a>(record: &'a Value, name: &str) -> Option<&'a str> {
    record[name].as_str().filter(|value| !value.is_empty())
}

/// Why a command record is not shaped as this version writes it.
fn command_fault(record: &Value) -> Option<&'static str> {
    if text(record, "arm").is_none() || text(record, "op").is_none() {
        return Some("has no arm or operation");
    }
    if text(record, "scenario").and_then(Scenario::parse).is_none() {
        return Some("names no known scenario");
    }
    if !record["wall_ms"].is_number() {
        return Some("has no wall time");
    }
    if !(record["exit"].is_null() || record["exit"].is_i64()) {
        return Some("has an exit status that is not a number");
    }
    let flags = ["timed_out", "stdio_held_open", "probe"];
    if flags.iter().any(|flag| !record[*flag].is_boolean()) {
        return Some("lacks an outcome flag");
    }
    if !(record["label"].is_null() || text(record, "label").is_some()) {
        return Some("has a label that is not a name");
    }
    if !(record["trial_id"].is_null() || text(record, "trial_id").is_some()) {
        return Some("has a trial ID that is not a name");
    }
    match &record["hang"] {
        Value::Null => None,
        Value::String(kind) if HANG_KINDS.contains(&kind.as_str()) => None,
        _ => Some("has an unknown hang kind"),
    }
}

/// Why a trial record is not shaped as this version writes it, or
/// contradicts itself.
fn trial_fault(record: &Value) -> Option<&'static str> {
    if text(record, "arm").is_none() || text(record, "trial_id").is_none() {
        return Some("has no arm or trial ID");
    }
    let Some(scenario) = text(record, "scenario").and_then(Scenario::parse) else {
        return Some("names no known scenario");
    };
    if !text(record, "case").is_some_and(|case| scenario.cases().contains(&case)) {
        return Some("names a case its scenario does not have");
    }
    let Some(verdict) = text(record, "verdict").and_then(Verdict::parse) else {
        return Some("has no known verdict");
    };
    let Some(critical) = record["critical"].as_array() else {
        return Some("has no list of critical classes");
    };
    let known = |name: &Value| name.as_str().and_then(CriticalFailure::parse).is_some();
    if !critical.iter().all(known) {
        return Some("has an unknown critical class");
    }
    if !critical.is_empty() && verdict != Verdict::Fail {
        return Some("has a critical class without a verdict of fail");
    }
    if !record["observed"].is_object() {
        return Some("has no observation");
    }
    match record["effects_confirmed"].as_object() {
        Some(effects) if effects.values().all(Value::is_boolean) => None,
        _ => Some("does not say which effects were confirmed"),
    }
}

impl Report {
    /// Builds a report from the records of one run, checking each record's
    /// shape and how the records fit together.
    pub fn from_records(read: &Records) -> Self {
        let mut integrity = Integrity {
            corrupt_lines: read.corrupt_lines.clone(),
            truncated_tail: read.truncated_tail,
            out_of_sequence: read.out_of_sequence.clone(),
            ..Integrity::default()
        };
        let mut samples: BTreeMap<LatencyKey, Vec<&Value>> = BTreeMap::new();
        let mut trials: BTreeMap<LatencyKey, Vec<&Value>> = BTreeMap::new();
        // Trial ID to the trial's arm, scenario, and confirmed effects.
        let mut by_id: BTreeMap<&str, &Value> = BTreeMap::new();
        let mut referenced: Vec<(usize, &Value)> = Vec::new();
        let mut completions = Vec::new();
        for (index, record) in read.records.iter().enumerate() {
            let field = |name: &str| record[name].as_str().unwrap_or_default().to_owned();
            let line = index + 1;
            match record["type"].as_str() {
                Some("command") => {
                    if let Some(fault) = command_fault(record) {
                        integrity.fault(format!("record {line}: a command {fault}"));
                        continue;
                    }
                    if !record["trial_id"].is_null() {
                        referenced.push((line, record));
                    }
                    if let Some(label) = record["label"].as_str() {
                        if record["trial_id"].is_null() {
                            integrity.fault(format!(
                                "record {line}: the sample `{label}` belongs to no trial"
                            ));
                        }
                        samples
                            .entry((field("arm"), field("scenario"), label.to_owned()))
                            .or_default()
                            .push(record);
                    }
                }
                Some("trial") => {
                    if let Some(fault) = trial_fault(record) {
                        integrity.fault(format!("record {line}: a trial {fault}"));
                        continue;
                    }
                    let id = record["trial_id"].as_str().unwrap_or_default();
                    if by_id.insert(id, record).is_some() {
                        integrity.fault(format!("record {line}: trial `{id}` is recorded twice"));
                        continue;
                    }
                    integrity.unattributed +=
                        usize::from(mentions_unattributed(&record["observed"]));
                    trials
                        .entry((field("arm"), field("scenario"), field("case")))
                        .or_default()
                        .push(record);
                }
                Some("complete") => {
                    completions.push(index);
                    integrity.browser_sha256_at_end =
                        record["browser_sha256"].as_str().map(str::to_owned);
                    integrity.cleanup_confirmed = record["cleanup_confirmed"].as_bool();
                }
                Some("cleanup") => integrity.cleanup_events += 1,
                Some("arm_end") => match (text(record, "arm"), record["verified"].as_bool()) {
                    (Some(arm), Some(verified)) => {
                        let still_alive = record["still_alive"].as_u64();
                        let end = ArmEnd {
                            verified: verified && still_alive.is_some(),
                            still_alive: still_alive.unwrap_or(0) as usize,
                        };
                        if integrity.arm_ends.insert(arm.to_owned(), end).is_some() {
                            integrity.fault(format!("record {line}: `{arm}` ended twice"));
                        }
                        integrity.credential_prompts_suspected +=
                            usize::from(record["credential_prompt_helper_running"] == true);
                    }
                    _ => integrity.fault(format!("record {line}: a malformed end-of-arm record")),
                },
                Some("owned") => {
                    integrity.sessions += 1;
                    integrity.unverified_sessions += usize::from(record["verified"] != true);
                    integrity.wrong_browser += usize::from(record["runs_shared_browser"] != true);
                }
                other => integrity.fault(format!(
                    "record {line}: unknown record type {}",
                    other.unwrap_or("(none)")
                )),
            }
        }
        // One completion record, and nothing after it.
        integrity.complete = completions == [read.records.len().wrapping_sub(1)];
        // A command may only name a trial that exists, in its own arm and
        // scenario. The trial is written after its commands.
        for (line, command) in referenced {
            let id = command["trial_id"].as_str().unwrap_or_default();
            let known = by_id.get(id).is_some_and(|trial| {
                trial["arm"] == command["arm"] && trial["scenario"] == command["scenario"]
            });
            if !known {
                integrity.fault(format!(
                    "record {line}: a command names trial `{id}`, which its arm and scenario do not have"
                ));
            }
        }

        let latency = samples
            .into_iter()
            .map(|((arm, scenario, label), records)| {
                let probe = records.iter().any(|r| r["probe"] == true);
                let confirmed = |record: &&&Value| {
                    record["trial_id"]
                        .as_str()
                        .and_then(|id| by_id.get(id))
                        .is_some_and(|trial| trial["effects_confirmed"][&label] == true)
                };
                let eligible: Vec<&&Value> = records
                    .iter()
                    .filter(|r| {
                        if probe {
                            ended_by_itself(r)
                        } else {
                            succeeded(r) && confirmed(r)
                        }
                    })
                    .collect();
                let walls: Vec<f64> = eligible
                    .iter()
                    .filter_map(|r| r["wall_ms"].as_f64())
                    .collect();
                let bytes: Vec<f64> = eligible
                    .iter()
                    .filter_map(|r| r["stdout_bytes"].as_f64())
                    .collect();
                let count = |test: &dyn Fn(&&&Value) -> bool| records.iter().filter(test).count();
                LatencyRow {
                    arm,
                    scenario,
                    label: label.clone(),
                    probe,
                    summary: Summary::of(&walls),
                    samples: records.len(),
                    failed: if probe { 0 } else { count(&|r| !succeeded(r)) },
                    hung: count(&|r| !r["hang"].is_null()),
                    unconfirmed: if probe { 0 } else { count(&|r| !confirmed(r)) },
                    stdout_bytes: Summary::of(&bytes).map_or(0.0, |s| s.p50),
                }
            })
            .collect();

        let cases = trials
            .into_iter()
            .map(|((arm, scenario, case), records)| case_row(arm, scenario, case, &records))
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

    /// The critical failure rate of `arm` over the rate cases.
    pub fn rate(&self, arm: &str) -> ArmRate {
        let mut rate = ArmRate {
            arm: arm.to_owned(),
            conclusive: 0,
            inconclusive: 0,
            critical_trials: 0,
            by_class: BTreeMap::new(),
        };
        let counted = |row: &&CaseRow| row.arm == arm && in_rate(&row.scenario, &row.case);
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

    /// Every case of `arm` with a critical outcome, in or out of the rate.
    pub fn critical_cases(&self, arm: &str) -> Vec<&CaseRow> {
        self.cases
            .iter()
            .filter(|row| row.arm == arm && row.critical_trials > 0)
            .collect()
    }

    /// How this run differs from what `manifest` says a complete run records.
    ///
    /// Trial counts must match the plan. A case needs `conclusive` conclusive
    /// trials and a latency operation `eligible` eligible samples, or all the
    /// plan has when it has fewer. Anything recorded that the plan does not
    /// have is a problem too.
    pub fn manifest_problems(
        &self,
        manifest: &Manifest,
        conclusive: usize,
        eligible: usize,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        if manifest.arms.is_empty() {
            problems.push("the plan names no arms".to_owned());
        }
        let mut planned_cases = BTreeSet::new();
        let mut planned_samples = BTreeSet::new();
        for arm in &manifest.arms {
            if arm.scenarios.is_empty() {
                problems.push(format!("{}: the plan names no scenarios", arm.arm));
            }
            for (scenario, trials) in &arm.scenarios {
                let plan = scenario.plan(*trials);
                let name = scenario.name();
                for (case, count) in plan.cases {
                    let row = self
                        .cases
                        .iter()
                        .find(|row| row.arm == arm.arm && row.scenario == name && row.case == case);
                    let attempted = row.map_or(0, CaseRow::attempted);
                    let (planned, fits) = match count {
                        Count::Exactly(n) => (n, attempted == n),
                        Count::AtLeast(n) => (n, attempted >= n),
                    };
                    let at = format!("{}: {name}/{case}", arm.arm);
                    if !fits {
                        let bound = match count {
                            Count::Exactly(_) => "exactly",
                            Count::AtLeast(_) => "at least",
                        };
                        problems.push(format!(
                            "{at} has {attempted} trials, the plan has {bound} {planned}"
                        ));
                    }
                    let needed = planned.min(conclusive);
                    let got = row.map_or(0, CaseRow::conclusive);
                    if got < needed {
                        problems.push(format!("{at} has {got} conclusive trials, needs {needed}"));
                    }
                    planned_cases.insert((arm.arm.clone(), name, case));
                }
                for (label, attempts, probe) in plan.samples {
                    let row = self.latency.iter().find(|row| {
                        row.arm == arm.arm && row.scenario == name && row.label == label
                    });
                    let at = format!("{}: {name}/{label}", arm.arm);
                    let taken = row.map_or(0, |row| row.samples);
                    if taken > attempts {
                        problems.push(format!("{at} has {taken} samples, the plan has {attempts}"));
                    }
                    let needed = attempts.min(eligible);
                    // A probe is expected to be refused, so it only has to
                    // have been run. A latency operation has to have worked.
                    let got = match (row, probe) {
                        (Some(row), true) => row.samples,
                        (Some(row), false) => row.eligible(),
                        (None, _) => 0,
                    };
                    if got < needed {
                        let kind = if probe { "samples" } else { "eligible samples" };
                        problems.push(format!("{at} has {got} {kind}, needs {needed}"));
                    }
                    if row.is_some_and(|row| row.probe != probe) {
                        problems.push(format!("{at} is recorded as the wrong kind of sample"));
                    }
                    planned_samples.insert((arm.arm.clone(), name, label));
                }
            }
        }
        for row in &self.cases {
            let key = (row.arm.clone(), row.scenario.as_str(), row.case.clone());
            if !planned_cases
                .iter()
                .any(|(a, s, c)| (a, *s, c) == (&key.0, key.1, &key.2))
            {
                problems.push(format!(
                    "{}: {}/{} is recorded but not planned",
                    row.arm, row.scenario, row.case
                ));
            }
        }
        for row in &self.latency {
            let planned = planned_samples
                .iter()
                .any(|(a, s, l)| a == &row.arm && *s == row.scenario && l == &row.label);
            if !planned {
                problems.push(format!(
                    "{}: {}/{} is measured but not planned",
                    row.arm, row.scenario, row.label
                ));
            }
        }
        problems
    }

    /// Renders the report as Markdown tables.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let problems = self.integrity.problems();
        let _ = writeln!(out, "## Integrity\n");
        if problems.is_empty() {
            let _ = writeln!(
                out,
                "Every record is well formed and in sequence, and the run recorded its completion. This says nothing yet about whether the run may be used for a gate, which `bench-report --gate` decides."
            );
        } else {
            let _ = writeln!(out, "**These results are not usable for a gate:**\n");
            for problem in &problems {
                let _ = writeln!(out, "- {problem}");
            }
        }
        let evidence = self.integrity.evidence_problems(&self.arms());
        if !evidence.is_empty() {
            let _ = writeln!(out, "\n**Sessions and cleanup:**\n");
            for problem in &evidence {
                let _ = writeln!(out, "- {problem}");
            }
        }
        if self.integrity.unattributed > 0 {
            let _ = writeln!(
                out,
                "\n{} trial(s) saw a process started under the session that is not provably the session's own, such as an updater the browser's vendor installed. It was left running, the name of its executable is in the trial record, and the leak check is inconclusive.",
                self.integrity.unattributed
            );
        }

        for probe in [false, true] {
            let rows: Vec<&LatencyRow> = self
                .latency
                .iter()
                .filter(|row| row.probe == probe)
                .collect();
            if rows.is_empty() {
                continue;
            }
            if probe {
                let _ = writeln!(out, "\n## Probes\n");
                let _ = writeln!(
                    out,
                    "Commands that are expected to be refused. Summaries cover the samples that ended by themselves, whatever their exit status. A sample that had to be killed is counted as hung.\n"
                );
            } else {
                let _ = writeln!(out, "\n## Latency\n");
                let _ = writeln!(
                    out,
                    "Summaries cover samples that exited 0 inside their deadline and whose effect was confirmed by evidence other than the exit status.\n"
                );
            }
            let _ = writeln!(
                out,
                "| Arm | Scenario | Operation | Eligible | p50 ms | p95 ms | min ms | max ms | Failed | Hung | Unconfirmed | Median stdout bytes |"
            );
            let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|---|---|---|");
            for row in rows {
                let figures = match row.summary {
                    Some(s) => format!("{:.1} | {:.1} | {:.1} | {:.1}", s.p50, s.p95, s.min, s.max),
                    None => "— | — | — | —".to_owned(),
                };
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} of {} | {figures} | {} | {} | {} | {:.0} |",
                    row.arm,
                    row.scenario,
                    row.label,
                    row.eligible(),
                    row.samples,
                    row.failed,
                    row.hung,
                    row.unconfirmed,
                    row.stdout_bytes
                );
            }
        }

        let _ = writeln!(out, "\n## Cases\n");
        let _ = writeln!(
            out,
            "| Arm | Scenario | Case | Pass | Fail | Inconclusive | Critical trials | Critical classes | Observed |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|");
        for row in &self.cases {
            let attempted = row.attempted();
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
                classes(row),
                observed.join("; ")
            );
        }

        let scenarios: Vec<&str> = RATE_SCENARIOS.iter().map(|s| s.name()).collect();
        let _ = writeln!(out, "\n## Critical failure rate\n");
        let _ = writeln!(
            out,
            "Trials with at least one critical class, over conclusive trials of the cases of: {}. Each case has the same number of trials in a complete run. The per-session close is not one of these cases, and the parallel scenario is excluded because its flows are not independent. Inconclusive trials are in neither number.\n",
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

        let _ = writeln!(out, "\n## Every critical outcome\n");
        let _ = writeln!(
            out,
            "All cases with a critical outcome, including those outside the rate above. A requirement of zero wrong targets, false successes, hangs, or leaks is read from this table.\n"
        );
        let critical: Vec<&CaseRow> = self
            .arms()
            .iter()
            .flat_map(|arm| self.critical_cases(arm))
            .collect();
        if critical.is_empty() {
            let _ = writeln!(out, "None recorded.");
        } else {
            let _ = writeln!(
                out,
                "| Arm | Scenario | Case | Critical trials | Conclusive | Classes | In the rate |"
            );
            let _ = writeln!(out, "|---|---|---|---|---|---|---|");
            for row in critical {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} | {} |",
                    row.arm,
                    row.scenario,
                    row.case,
                    row.critical_trials,
                    row.conclusive(),
                    classes(row),
                    if in_rate(&row.scenario, &row.case) {
                        "yes"
                    } else {
                        "no"
                    }
                );
            }
        }

        let fresh: Vec<&CaseRow> = self
            .cases
            .iter()
            .filter(|row| row.scenario == Scenario::Freshness.name() && row.case != SESSION_CLOSE)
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

/// The critical classes of `row` with their counts, for a table.
fn classes(row: &CaseRow) -> String {
    if row.critical.is_empty() {
        return "none".to_owned();
    }
    row.critical
        .iter()
        .map(|(class, count)| format!("{} {count}", class.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether an observation, or a close report nested in it, lists a process
/// that could not be attributed.
fn mentions_unattributed(observed: &Value) -> bool {
    observed["unattributed_descendants"].is_array()
        || observed.as_object().is_some_and(|map| {
            map.values()
                .any(|v| v["unattributed_descendants"].is_array())
        })
}

/// The command exited 0 inside its deadline, both pipes closed and were read,
/// and its own output check, if it had one, passed.
fn succeeded(record: &Value) -> bool {
    record["exit"].as_i64() == Some(0) && ended_by_itself(record) && record["effect_ok"] != false
}

/// The command ended without being killed and without breaking a deadline,
/// whatever its exit status.
fn ended_by_itself(record: &Value) -> bool {
    record["exit"].is_i64()
        && record["timed_out"] != true
        && record["stdio_held_open"] != true
        && record["read_failed"] != true
        && record["hang"].is_null()
}

fn case_row(arm: String, scenario: String, case: String, records: &[&Value]) -> CaseRow {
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
            // Records were checked on the way in, so a verdict is known.
            Some(Verdict::Inconclusive) | None => row.inconclusive += 1,
        }
        let classes: BTreeSet<CriticalFailure> = record["critical"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().and_then(CriticalFailure::parse))
            .collect();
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
    pub probe: bool,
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
    /// Probes that neither run could time often enough, because the command
    /// did not end by itself. These are reliability findings, reported in the
    /// critical tables, and are not a failure of repeatability.
    pub not_timed: Vec<String>,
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
/// exactly the same operations, and every latency operation must have at
/// least `min_samples` eligible samples in both. An operation present in only
/// one run is a problem, not a row to skip.
///
/// A probe is compared the same way when both runs timed it `min_samples`
/// times. When neither did, because the tool's command did not end by itself
/// in either run, there is nothing to compare and the two runs agree: that is
/// noted and is not a problem. When only one did, the runs disagree, and that
/// is a problem.
pub fn repeatability(baseline: &Report, current: &Report, min_samples: usize) -> Comparison {
    let mut out = Comparison::default();
    let needed = min_samples.max(1);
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
        if row.probe != other.probe {
            out.problems
                .push(format!("{name} is a probe in one run and not in the other"));
            continue;
        }
        let enough = (row.eligible() >= needed, other.eligible() >= needed);
        if row.probe && enough == (false, false) {
            out.not_timed.push(format!(
                "{name}: {} of {} and {} of {} samples ended by themselves",
                row.eligible(),
                row.samples,
                other.eligible(),
                other.samples
            ));
            continue;
        }
        for (which, side, ok) in [("baseline", row, enough.0), ("current", other, enough.1)] {
            if !ok {
                out.problems.push(format!(
                    "{name} has {} eligible samples in the {which} run, needs {needed}",
                    side.eligible()
                ));
            }
        }
        if let (Some(a), Some(b)) = (row.summary, other.summary) {
            out.rows.push(DriftRow {
                arm: arm.clone(),
                scenario: scenario.clone(),
                label: label.clone(),
                probe: row.probe,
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
    let field = |name: &str, value: &Value| (name.to_owned(), value.clone());
    let mut fields = vec![
        field("schema", &metadata["schema"]),
        field("profile", &metadata["profile"]),
        field("lifecycle", &metadata["lifecycle"]),
        field("plan", &metadata["manifest"]),
        field("command ceiling", &metadata["command_ceiling_ms"]),
        field("host os", &metadata["host"]["os"]),
        field("host architecture", &metadata["host"]["arch"]),
        field("host kernel", &metadata["host"]["kernel"]),
        field("host cpu", &metadata["host"]["cpu"]),
        field("host logical cpus", &metadata["host"]["logical_cpus"]),
        field("node version", &metadata["node"]["version"]),
        field("browser version", &metadata["browser"]["version"]),
        field("browser path", &metadata["browser"]["path"]),
        field("browser hash", &metadata["browser"]["sha256"]),
        field("browser pin", &metadata["browser"]["pinned_sha256"]),
        field("harness commit", &metadata["harness"]["git_commit"]),
        field(
            "competitor lockfile",
            &metadata["harness"]["competitor_lock_sha256"],
        ),
    ];
    for arm in metadata["arms"].as_array().into_iter().flatten() {
        let name = arm["arm"].as_str().unwrap_or("?");
        fields.push((format!("{name} version"), arm["version"].clone()));
        fields.push((format!("{name} role"), arm["role"].clone()));
        fields.push((format!("{name} settings"), arm["config"].clone()));
        fields.push((format!("{name} installed files"), arm["install"].clone()));
        fields.push((
            format!("{name} environment"),
            arm["tool_environment"].clone(),
        ));
    }
    fields
}

/// Why two runs' metadata do not describe the same experiment.
///
/// A field neither run records counts against both. Two runs cannot be shown
/// to agree on something neither wrote down.
pub fn metadata_mismatches(baseline: &Value, current: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let after: BTreeMap<String, Value> = comparable(current).into_iter().collect();
    let before = comparable(baseline);
    for (name, value) in &before {
        match after.get(name) {
            Some(other) if other == value && !value.is_null() => {}
            Some(other) if other == value => {
                problems.push(format!("neither run records its {name}"));
            }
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
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::SCHEMA;

    fn command(arm: &str, label: Option<&str>, trial: Option<&str>, wall: f64, exit: i64) -> Value {
        json!({"type": "command", "arm": arm, "scenario": "warm", "op": "eval", "label": label,
               "trial_id": trial, "probe": false, "wall_ms": wall, "exit": exit,
               "timed_out": false, "stdio_held_open": false, "read_failed": false,
               "hang": null, "effect_ok": null, "stdout_bytes": 10})
    }

    fn trial(id: &str, arm: &str, scenario: &str, case: &str, verdict: &str) -> Value {
        json!({"type": "trial", "arm": arm, "scenario": scenario, "case": case, "trial": 0,
               "trial_id": id, "verdict": verdict, "critical": [], "effects_confirmed": {},
               "observed": {"handler_ran": verdict == "fail", "wall_ms": 8.0}})
    }

    fn critical(mut record: Value, classes: &[&str]) -> Value {
        record["critical"] = json!(classes);
        record
    }

    /// A warm batch trial that does or does not confirm the effects of its
    /// `warm_eval` samples.
    fn batch(id: &str, arm: &str, verdict: &str, confirmed: Option<bool>) -> Value {
        let mut record = trial(id, arm, "warm", "warm_eval", verdict);
        if let Some(confirmed) = confirmed {
            record["effects_confirmed"] = json!({"warm_eval": confirmed});
        }
        record
    }

    fn records(mut list: Vec<Value>, complete: bool) -> Records {
        if complete {
            list.push(json!({"type": "complete", "cleanup_confirmed": true}));
        }
        Records {
            records: list,
            ..Records::default()
        }
    }

    fn report(list: Vec<Value>) -> Report {
        Report::from_records(&records(list, true))
    }

    fn row<'a>(report: &'a Report, label: &str) -> &'a LatencyRow {
        report
            .latency
            .iter()
            .find(|row| row.label == label)
            .expect("latency row")
    }

    #[test]
    fn latency_uses_only_samples_whose_work_is_confirmed() {
        let sample = |wall, exit| command("a", Some("warm_eval"), Some("t1"), wall, exit);
        let mut hung = sample(60_000.0, 0);
        hung["hang"] = json!("stated_deadline");
        let mut wrong = sample(1.0, 0);
        wrong["effect_ok"] = json!(false);
        let mut unread = sample(1.0, 0);
        unread["read_failed"] = json!(true);
        let report = report(vec![
            sample(10.0, 0),
            sample(30.0, 0),
            sample(20.0, 0),
            sample(5.0, 1),
            hung,
            wrong,
            unread,
            // A setup command of the same trial is not a sample.
            command("a", None, Some("t1"), 999.0, 0),
            batch("t1", "a", "pass", Some(true)),
        ]);
        let row = row(&report, "warm_eval");
        assert_eq!(
            (row.samples, row.eligible(), row.failed, row.hung),
            (7, 3, 4, 1)
        );
        assert_eq!(row.unconfirmed, 0);
        assert_eq!(row.summary.expect("summary").p50, 20.0);
        assert!(report.integrity.problems().is_empty());
    }

    #[test]
    fn clean_looking_samples_of_an_unconfirmed_batch_are_not_latency() {
        // Every command exited 0 inside its deadline. What decides is whether
        // the trial they belong to confirmed their effect.
        for (verdict, confirmed) in [
            ("fail", Some(false)),
            ("inconclusive", Some(false)),
            // The trial does not mention the operation at all.
            ("pass", None),
        ] {
            let report = report(vec![
                command("a", Some("warm_eval"), Some("t1"), 10.0, 0),
                command("a", Some("warm_eval"), Some("t1"), 12.0, 0),
                batch("t1", "a", verdict, confirmed),
            ]);
            let row = row(&report, "warm_eval");
            assert_eq!(
                (row.samples, row.eligible(), row.failed, row.unconfirmed),
                (2, 0, 0, 2),
                "{verdict} {confirmed:?}"
            );
            assert_eq!(row.summary, None);
        }
        // A sample that names no trial is a fault and is never eligible.
        let orphan = report(vec![command("a", Some("warm_eval"), None, 10.0, 0)]);
        assert_eq!(row(&orphan, "warm_eval").eligible(), 0);
        assert!(orphan.integrity.problems()[0].contains("belongs to no trial"));
        // So is one that names a trial of another arm.
        let borrowed = report(vec![
            command("a", Some("warm_eval"), Some("t1"), 10.0, 0),
            batch("t1", "b", "pass", Some(true)),
        ]);
        assert!(borrowed.integrity.problems()[0].contains("names trial `t1`"));
    }

    #[test]
    fn a_probe_is_timed_over_the_samples_that_ended_by_themselves() {
        let probe = |wall: f64, exit: Option<i64>, hang: Option<&str>| {
            json!({"type": "command", "arm": "a", "scenario": "frozen", "op": "eval",
                   "label": "frozen_eval", "trial_id": "t1", "probe": true, "wall_ms": wall,
                   "exit": exit, "timed_out": hang == Some("ceiling"), "stdio_held_open": false,
                   "hang": hang, "effect_ok": null, "stdout_bytes": 0})
        };
        let report = report(vec![
            // Refused in bounded time: what a probe is for.
            probe(900.0, Some(1), None),
            probe(1_100.0, Some(1), None),
            // Killed at the ceiling: a hang, and not a time to compare.
            probe(65_000.0, None, Some("ceiling")),
            trial("t1", "a", "frozen", "frozen_page", "fail"),
        ]);
        let row = row(&report, "frozen_eval");
        assert!(row.probe);
        assert_eq!(
            (row.samples, row.eligible(), row.failed, row.hung),
            (3, 2, 0, 1)
        );
        assert_eq!(row.unconfirmed, 0);
        assert!(report.to_markdown().contains("## Probes"));
    }

    #[test]
    fn cases_count_verdicts_and_critical_classes_per_trial() {
        let report = report(vec![
            trial("t1", "a", "traps", "occluded", "pass"),
            critical(
                trial("t2", "a", "traps", "occluded", "fail"),
                &["wrong_target"],
            ),
            // One trial with two classes is still one critical trial.
            critical(
                trial("t3", "a", "traps", "occluded", "fail"),
                &["wrong_target", "hang"],
            ),
            trial("t4", "a", "traps", "occluded", "inconclusive"),
        ]);
        let row = &report.cases[0];
        assert_eq!((row.pass, row.fail, row.inconclusive), (1, 2, 1));
        assert_eq!((row.conclusive(), row.attempted()), (3, 4));
        assert_eq!(row.critical_trials, 2);
        assert_eq!(row.critical[&CriticalFailure::WrongTarget], 2);
        assert_eq!(row.critical[&CriticalFailure::Hang], 1);
        assert_eq!(row.tallies["handler_ran"], 2);
        assert_eq!(row.medians["wall_ms"], 8.0);
    }

    #[test]
    fn the_rate_covers_equally_weighted_cases_and_every_critical_outcome_is_listed() {
        let report = report(vec![
            critical(
                trial("t1", "a", "traps", "disabled", "fail"),
                &["false_success"],
            ),
            trial("t2", "a", "traps", "disabled", "pass"),
            trial("t3", "a", "traps", "no_op", "inconclusive"),
            // A leak at a per-session close, a false success in a warm batch,
            // and a hang in a parallel flow: none is in the rate.
            critical(trial("t4", "a", "traps", SESSION_CLOSE, "fail"), &["leak"]),
            critical(
                trial("t5", "a", "warm", "warm_click", "fail"),
                &["false_success"],
            ),
            critical(trial("t6", "a", "parallel", "signup_x4", "fail"), &["hang"]),
            trial("t7", "b", "cold", "close_leaves_nothing", "pass"),
        ]);
        let rate = report.rate("a");
        assert_eq!((rate.conclusive, rate.inconclusive), (2, 1));
        assert_eq!(rate.critical_trials, 1);
        assert_eq!(rate.by_class[&CriticalFailure::FalseSuccess], 1);
        assert_eq!(report.rate("b").critical_trials, 0);
        // All four are listed, so a zero requirement cannot miss them.
        let listed: Vec<&str> = report
            .critical_cases("a")
            .iter()
            .map(|row| row.case.as_str())
            .collect();
        assert_eq!(
            listed,
            ["signup_x4", "disabled", SESSION_CLOSE, "warm_click"]
        );
        let markdown = report.to_markdown();
        assert!(markdown.contains("| a | any | 1 | 2 | 50.0% |"));
        assert!(markdown.contains("| a | traps | session_close | 1 | 1 | leak 1 | no |"));
    }

    #[test]
    fn records_that_are_malformed_or_contradict_themselves_are_faults() {
        let faults = |record: Value| report(vec![record]).integrity.problems();
        let mut no_critical = trial("t1", "a", "traps", "occluded", "pass");
        no_critical
            .as_object_mut()
            .expect("object")
            .remove("critical");
        let mut no_effects = trial("t1", "a", "traps", "occluded", "pass");
        no_effects["effects_confirmed"] = Value::Null;
        let mut no_verdict = trial("t1", "a", "traps", "occluded", "maybe");
        no_verdict["observed"] = json!({});
        for (record, expected) in [
            (json!({"type": "mystery"}), "unknown record type mystery"),
            (json!({"no": "type"}), "unknown record type (none)"),
            (no_critical, "no list of critical classes"),
            (no_effects, "does not say which effects"),
            (no_verdict, "no known verdict"),
            (
                critical(trial("t1", "a", "traps", "occluded", "fail"), &["meteor"]),
                "unknown critical class",
            ),
            // A critical failure cannot be a pass or go unjudged.
            (
                critical(trial("t1", "a", "traps", "occluded", "pass"), &["leak"]),
                "without a verdict of fail",
            ),
            (
                critical(
                    trial("t1", "a", "traps", "occluded", "inconclusive"),
                    &["hang"],
                ),
                "without a verdict of fail",
            ),
            (
                trial("t1", "a", "traps", "warm_click", "pass"),
                "a case its scenario does not have",
            ),
            (
                trial("t1", "a", "nowhere", "occluded", "pass"),
                "no known scenario",
            ),
            (
                trial("", "a", "traps", "occluded", "pass"),
                "no arm or trial ID",
            ),
            (
                json!({"type": "command", "arm": "a"}),
                "no arm or operation",
            ),
            (
                json!({"type": "arm_end", "arm": "a"}),
                "malformed end-of-arm",
            ),
        ] {
            let problems = faults(record);
            assert!(
                problems.iter().any(|problem| problem.contains(expected)),
                "{expected}: {problems:?}"
            );
        }
        let mut odd_hang = command("a", None, None, 1.0, 0);
        odd_hang["hang"] = json!("tired");
        assert!(faults(odd_hang)[0].contains("unknown hang kind"));
        // The same trial twice, as a replayed file would have.
        let twice = report(vec![
            trial("t1", "a", "traps", "occluded", "pass"),
            trial("t1", "a", "traps", "occluded", "pass"),
        ]);
        assert!(twice.integrity.problems()[0].contains("recorded twice"));
        assert_eq!(twice.cases[0].attempted(), 1);
    }

    #[test]
    fn many_faults_are_counted_not_listed_forever() {
        let list: Vec<Value> = (0..FAULTS_LISTED + 7)
            .map(|_| json!({"type": "x"}))
            .collect();
        let report = report(list);
        assert_eq!(report.integrity.fault_count, FAULTS_LISTED + 7);
        let problems = report.integrity.problems();
        assert!(problems.contains(&"7 more malformed records".to_owned()));
    }

    #[test]
    fn completion_must_be_recorded_once_and_last() {
        let one = trial("t1", "a", "traps", "occluded", "pass");
        let done = json!({"type": "complete"});
        let complete = |list: Vec<Value>| {
            Report::from_records(&records(list, false))
                .integrity
                .complete
        };
        assert!(complete(vec![one.clone(), done.clone()]));
        assert!(complete(vec![done.clone()]));
        assert!(!complete(vec![one.clone()]));
        assert!(!complete(vec![]));
        // Twice, or followed by more records.
        assert!(!complete(vec![one.clone(), done.clone(), done.clone()]));
        assert!(!complete(vec![done.clone(), one.clone()]));
        assert!(!complete(vec![done.clone(), one, done]));
    }

    #[test]
    fn damage_to_the_file_is_carried_into_the_report() {
        let mut read = records(vec![trial("t1", "a", "traps", "occluded", "pass")], true);
        read.corrupt_lines = vec![4];
        read.out_of_sequence = vec![9];
        read.truncated_tail = true;
        let problems = Report::from_records(&read).integrity.problems();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("corrupt result lines: [4]"))
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("out of order at lines [9]"))
        );
        assert!(problems.iter().any(|p| p.contains("partial line")));
    }

    #[test]
    fn sessions_and_cleanup_must_be_vouched_for() {
        let arms = ["a".to_owned(), "b".to_owned()];
        let owned = |verified: Value, shared: Value| {
            json!({"type": "owned", "arm": "a", "session": "s", "verified": verified,
                   "runs_shared_browser": shared})
        };
        let end = |arm: &str, verified: bool, still_alive: Value, prompt: bool| {
            json!({"type": "arm_end", "arm": arm, "verified": verified,
                   "still_alive": still_alive, "credential_prompt_helper_running": prompt})
        };
        let clean = report(vec![
            owned(json!(true), json!(true)),
            end("a", true, json!(0), false),
            end("b", true, json!(0), false),
        ]);
        assert_eq!(
            clean.integrity.evidence_problems(&arms),
            Vec::<String>::new()
        );

        let dirty = report(vec![
            owned(json!(true), json!(true)),
            // No verified daemon. Whether it ran the shared browser is unknown.
            owned(json!(false), Value::Null),
            owned(json!(true), json!(false)),
            json!({"type": "cleanup", "arm": "a"}),
            end("a", true, json!(3), true),
            // "b" has no end-of-run check at all.
        ]);
        let problems = dirty.integrity.evidence_problems(&arms);
        for expected in [
            "1 of 3 sessions had no verified daemon",
            "2 of 3 sessions were not shown to run the shared browser",
            "1 sessions had to be closed on an error path",
            "a: 3 owned processes were still running at the end",
            "b: no end-of-run check for leftovers",
            "credential prompt helper",
        ] {
            assert!(
                problems.iter().any(|p| p.contains(expected)),
                "{expected}: {problems:?}"
            );
        }
        // A run that ended without confirming its cleanup.
        let unconfirmed = Report::from_records(&records(
            vec![
                end("a", true, json!(0), false),
                end("b", true, json!(0), false),
                json!({"type": "complete", "cleanup_confirmed": false}),
            ],
            false,
        ));
        assert_eq!(
            unconfirmed.integrity.evidence_problems(&arms),
            ["the run did not confirm, as it completed, that nothing of it was left running"]
        );
        // A check that could not be made is not a clean one.
        let blind = report(vec![
            end("a", false, Value::Null, false),
            end("b", true, Value::Null, false),
        ]);
        let problems = blind.integrity.evidence_problems(&arms);
        assert_eq!(
            problems
                .iter()
                .filter(|p| p.contains("could not be made"))
                .count(),
            2
        );
        // The same arm ending twice is a fault in the records.
        let twice = report(vec![
            end("a", true, json!(0), false),
            end("a", true, json!(0), false),
        ]);
        assert!(twice.integrity.problems()[0].contains("ended twice"));
    }

    /// A plan of one arm running the cold scenario for two trials.
    fn cold_plan() -> Manifest {
        Manifest::uniform(&["a".to_owned()], &[(Scenario::Cold, 2)])
    }

    fn cold_run(trials: usize, confirmed: bool) -> Vec<Value> {
        let mut list = Vec::new();
        for index in 0..trials {
            let id = format!("t{index}");
            for label in ["cold_open", "close"] {
                let mut sample = command("a", Some(label), Some(&id), 10.0, 0);
                sample["scenario"] = json!("cold");
                list.push(sample);
            }
            let mut record = trial(&id, "a", "cold", "close_leaves_nothing", "pass");
            record["effects_confirmed"] = json!({"cold_open": confirmed, "close": confirmed});
            list.push(record);
        }
        list
    }

    #[test]
    fn a_run_that_matches_its_plan_has_no_manifest_problems() {
        let report = report(cold_run(2, true));
        assert_eq!(
            report.manifest_problems(&cold_plan(), 200, 100),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_empty_run_does_not_satisfy_a_plan_and_an_empty_plan_satisfies_nothing() {
        let empty = report(vec![]);
        assert!(empty.integrity.problems().is_empty(), "structurally fine");
        let problems = empty.manifest_problems(&cold_plan(), 200, 100);
        for expected in [
            "a: cold/close_leaves_nothing has 0 trials, the plan has exactly 2",
            "a: cold/close_leaves_nothing has 0 conclusive trials, needs 2",
            "a: cold/cold_open has 0 eligible samples, needs 2",
            "a: cold/close has 0 eligible samples, needs 2",
        ] {
            assert!(
                problems.contains(&expected.to_owned()),
                "{expected}: {problems:?}"
            );
        }
        assert_eq!(
            empty.manifest_problems(&Manifest::default(), 200, 100),
            ["the plan names no arms"]
        );
        let no_scenarios = Manifest::uniform(&["a".to_owned()], &[]);
        assert_eq!(
            empty.manifest_problems(&no_scenarios, 200, 100),
            ["a: the plan names no scenarios"]
        );
    }

    #[test]
    fn missing_extra_and_unplanned_evidence_are_all_problems() {
        let problems = |list: Vec<Value>| report(list).manifest_problems(&cold_plan(), 200, 100);
        // One trial short.
        assert!(problems(cold_run(1, true)).contains(
            &"a: cold/close_leaves_nothing has 1 trials, the plan has exactly 2".to_owned()
        ));
        // One trial too many, which also means more samples than planned.
        let extra = problems(cold_run(3, true));
        assert!(extra.contains(
            &"a: cold/close_leaves_nothing has 3 trials, the plan has exactly 2".to_owned()
        ));
        assert!(extra.contains(&"a: cold/cold_open has 3 samples, the plan has 2".to_owned()));
        // All trials present, but their samples are not confirmed.
        assert!(
            problems(cold_run(2, false))
                .contains(&"a: cold/close has 0 eligible samples, needs 2".to_owned())
        );
        // Trials that are present but inconclusive are not evidence.
        let mut unjudged = cold_run(2, true);
        unjudged[2]["verdict"] = json!("inconclusive");
        assert!(
            problems(unjudged).contains(
                &"a: cold/close_leaves_nothing has 1 conclusive trials, needs 2".to_owned()
            )
        );
        // Evidence nobody planned: another arm, another case, another label.
        let mut stray = cold_run(2, true);
        stray.push(trial("x1", "b", "cold", "close_leaves_nothing", "pass"));
        stray.push(trial("x2", "a", "traps", "occluded", "pass"));
        stray.push(command("a", Some("warm_eval"), Some("x2"), 1.0, 0));
        let stray = report(stray).manifest_problems(&cold_plan(), 200, 100);
        assert!(
            stray.contains(&"b: cold/close_leaves_nothing is recorded but not planned".to_owned())
        );
        assert!(stray.contains(&"a: traps/occluded is recorded but not planned".to_owned()));
        assert!(
            stray
                .iter()
                .any(|p| p.contains("is measured but not planned"))
        );
    }

    #[test]
    fn thresholds_apply_to_cases_that_have_enough_planned_trials() {
        // A plan of 300 trials needs 200 conclusive and 100 eligible.
        let plan = Manifest::uniform(&["a".to_owned()], &[(Scenario::Cold, 300)]);
        let problems = report(cold_run(2, true)).manifest_problems(&plan, 200, 100);
        assert!(problems.contains(
            &"a: cold/close_leaves_nothing has 2 conclusive trials, needs 200".to_owned()
        ));
        assert!(
            problems.contains(&"a: cold/cold_open has 2 eligible samples, needs 100".to_owned())
        );
        // Traps may close more sessions than one, never fewer.
        let traps = Manifest::uniform(&["a".to_owned()], &[(Scenario::Traps, 1)]);
        let none = report(vec![]).manifest_problems(&traps, 200, 100);
        assert!(
            none.contains(
                &"a: traps/session_close has 0 trials, the plan has at least 1".to_owned()
            )
        );
    }

    #[test]
    fn a_manifest_round_trips_and_rejects_what_it_does_not_know() {
        let manifest = Manifest::uniform(
            &["a".to_owned(), "b".to_owned()],
            &[(Scenario::Cold, 200), (Scenario::DaemonKill, 200)],
        );
        assert_eq!(Manifest::from_json(&manifest.to_json()), Some(manifest));
        for bad in [
            json!(null),
            json!([{"arm": "a"}]),
            json!([{"arm": "a", "scenarios": [{"scenario": "nope", "trials": 1}]}]),
            json!([{"arm": "a", "scenarios": [{"scenario": "cold"}]}]),
            json!([{"scenarios": []}]),
        ] {
            assert_eq!(Manifest::from_json(&bad), None, "{bad}");
        }
    }

    fn timed(label: &str, probe: bool, walls: &[f64], ended: bool) -> Vec<Value> {
        let mut list: Vec<Value> = walls
            .iter()
            .map(|wall| {
                let mut sample = command("a", Some(label), Some("t1"), *wall, i64::from(probe));
                sample["probe"] = json!(probe);
                if !ended {
                    sample["exit"] = Value::Null;
                    sample["timed_out"] = json!(true);
                    sample["hang"] = json!("ceiling");
                }
                sample
            })
            .collect();
        let mut record = trial("t1", "a", "warm", "warm_eval", "pass");
        record["effects_confirmed"] = json!({label: true});
        list.push(record);
        list
    }

    #[test]
    fn repeatability_reports_drift_per_operation() {
        let baseline = report(timed("warm_eval", false, &[100.0, 100.0, 100.0], true));
        let current = report(timed("warm_eval", false, &[108.0, 108.0, 108.0], true));
        let comparison = repeatability(&baseline, &current, 3);
        assert!(comparison.problems.is_empty(), "{:?}", comparison.problems);
        assert!((comparison.worst() - 0.08).abs() < 1e-9);
        assert!(comparison.passes(0.10) && !comparison.passes(0.05));
    }

    #[test]
    fn repeatability_fails_closed_on_missing_thin_or_damaged_runs() {
        let baseline = report(timed("warm_eval", false, &[100.0, 100.0, 100.0], true));
        // An operation only one run measured.
        let other = report(timed("warm_click", false, &[100.0, 100.0, 100.0], true));
        let comparison = repeatability(&baseline, &other, 3);
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("warm_eval is missing from the current"))
        );
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("warm_click is missing from the baseline"))
        );
        // Too few eligible samples on one side.
        let thin = report(timed("warm_eval", false, &[100.0], true));
        let comparison = repeatability(&baseline, &thin, 3);
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("1 eligible samples in the current run, needs 3"))
        );
        assert!(!comparison.passes(1.0));
        // An unfinished run.
        let unfinished = Report::from_records(&records(
            timed("warm_eval", false, &[100.0, 100.0, 100.0], true),
            false,
        ));
        assert!(!repeatability(&baseline, &unfinished, 3).passes(1.0));
        // Nothing measured at all is not a pass either.
        assert!(!repeatability(&report(vec![]), &report(vec![]), 3).passes(1.0));
    }

    #[test]
    fn a_probe_that_never_ends_by_itself_is_noted_not_failed_when_both_runs_agree() {
        let refused = |walls: &[f64]| report(timed("warm_eval", true, walls, true));
        let hung = || {
            report(timed(
                "warm_eval",
                true,
                &[65_000.0, 65_000.0, 65_000.0],
                false,
            ))
        };
        // Both runs timed the refusal: compared like any operation.
        let comparison = repeatability(&refused(&[900.0; 3]), &refused(&[950.0; 3]), 3);
        assert!(comparison.problems.is_empty() && comparison.rows[0].probe);
        assert!(comparison.passes(0.10));
        // The tool hung every time in both runs. There is no time to compare,
        // and that is the same finding twice, not a drift.
        let comparison = repeatability(&hung(), &hung(), 3);
        assert!(comparison.problems.is_empty(), "{:?}", comparison.problems);
        assert_eq!(comparison.not_timed.len(), 1);
        assert!(comparison.rows.is_empty());
        // It hung in one run and was refused in the other: the runs disagree.
        let comparison = repeatability(&refused(&[900.0; 3]), &hung(), 3);
        assert!(
            comparison
                .problems
                .iter()
                .any(|p| p.contains("0 eligible samples in the current run"))
        );
    }

    fn metadata() -> Value {
        json!({
            "schema": SCHEMA, "profile": "g0", "lifecycle": "disposable",
            "manifest": [{"arm": "a", "scenarios": [{"scenario": "cold", "trials": 200}]}],
            "command_ceiling_ms": 65_000,
            "host": {"os": "linux", "arch": "x86_64", "kernel": "6.8", "cpu": "cpu", "logical_cpus": 4},
            "node": {"version": "v22.1.0"},
            "browser": {"version": "Chrome 140", "path": "/opt/chrome/chrome", "sha256": "aa", "pinned_sha256": "aa"},
            "harness": {"git_commit": "abc", "git_dirty": false, "competitor_lock_sha256": "ff"},
            "arms": [{"arm": "a", "role": "primary", "version": "1.0", "config": {},
                      "install": {"sha256": "11"}, "tool_environment": [["K", "V"]]}],
        })
    }

    #[test]
    fn runs_are_comparable_only_when_they_describe_the_same_experiment() {
        assert_eq!(
            metadata_mismatches(&metadata(), &metadata()),
            Vec::<String>::new()
        );
        let changed = |pointer: &str, value: Value| {
            let mut other = metadata();
            *other.pointer_mut(pointer).expect("field") = value;
            metadata_mismatches(&metadata(), &other)
        };
        for (pointer, value, expected) in [
            ("/browser/sha256", json!("bb"), "browser hash differs"),
            (
                "/browser/version",
                json!("Chrome 141"),
                "browser version differs",
            ),
            ("/node/version", json!("v24.0.0"), "node version differs"),
            ("/host/logical_cpus", json!(8), "host logical cpus differs"),
            ("/host/kernel", json!("6.9"), "host kernel differs"),
            ("/lifecycle", json!("observe"), "lifecycle differs"),
            (
                "/harness/git_commit",
                json!("def"),
                "harness commit differs",
            ),
            (
                "/harness/competitor_lock_sha256",
                json!("00"),
                "competitor lockfile differs",
            ),
            ("/arms/0/version", json!("1.1"), "a version differs"),
            (
                "/arms/0/install",
                json!({"sha256": "22"}),
                "a installed files differs",
            ),
            (
                "/arms/0/tool_environment",
                json!([["K", "W"]]),
                "a environment differs",
            ),
            ("/manifest/0/scenarios/0/trials", json!(100), "plan differs"),
        ] {
            let problems = changed(pointer, value);
            assert!(
                problems.iter().any(|p| p.contains(expected)),
                "{expected}: {problems:?}"
            );
        }
        assert!(
            changed("/harness/git_dirty", json!(true))
                .contains(&"the current run was not made from a clean commit".to_owned())
        );
    }

    #[test]
    fn two_runs_cannot_agree_on_what_neither_recorded() {
        let mut bare = metadata();
        bare["browser"]["sha256"] = Value::Null;
        bare.as_object_mut().expect("object").remove("node");
        let problems = metadata_mismatches(&bare, &bare);
        assert!(problems.contains(&"neither run records its browser hash".to_owned()));
        assert!(problems.contains(&"neither run records its node version".to_owned()));
        // Nothing recorded at all.
        assert!(metadata_mismatches(&json!({}), &json!({})).len() > 10);
    }
}
