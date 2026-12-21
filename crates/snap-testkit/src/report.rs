//! Turns raw result records into the tables the roadmap gates read.
//!
//! Reports are derived data. They can always be rebuilt from `results.jsonl`,
//! and they state sample counts beside every figure.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;

use crate::metrics::{CriticalFailure, Summary, drift, wilson_95};

/// Latency of one labeled operation for one arm.
#[derive(Debug, Clone, PartialEq)]
pub struct LatencyRow {
    pub arm: String,
    pub label: String,
    pub summary: Summary,
    /// Samples that exited non-zero or hit the harness deadline.
    pub failed: usize,
    /// Samples whose output pipes were still open after the process exited.
    pub stdio_held_open: usize,
    /// Median bytes written to stdout.
    pub stdout_bytes: f64,
}

/// Outcomes of one reliability or flow case for one arm.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseRow {
    pub arm: String,
    pub scenario: String,
    pub case: String,
    pub trials: usize,
    /// Trials that matched each critical failure class.
    pub critical: BTreeMap<CriticalFailure, usize>,
    /// Trials that matched at least one critical failure class.
    pub critical_trials: usize,
    /// For each boolean field in the observation, how many trials had it true.
    pub tallies: BTreeMap<String, usize>,
    /// For each numeric field in the observation, its median.
    pub medians: BTreeMap<String, f64>,
}

/// Everything derived from one run's records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub latency: Vec<LatencyRow>,
    pub cases: Vec<CaseRow>,
    /// `(arm, scenario, case, reason)` for cases that could not run.
    pub skipped: Vec<(String, String, String, String)>,
}

impl Report {
    /// Builds a report from the records of one run.
    pub fn from_records(records: &[Value]) -> Self {
        let mut samples: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
        let mut trials: BTreeMap<(String, String, String), Vec<&Value>> = BTreeMap::new();
        let mut skipped = Vec::new();
        for record in records {
            let field = |name: &str| record[name].as_str().unwrap_or_default().to_owned();
            match record["type"].as_str() {
                Some("command") => {
                    if let Some(label) = record["label"].as_str() {
                        samples
                            .entry((field("arm"), label.to_owned()))
                            .or_default()
                            .push(record);
                    }
                }
                Some("trial") => trials
                    .entry((field("arm"), field("scenario"), field("case")))
                    .or_default()
                    .push(record),
                Some("skipped") => {
                    skipped.push((
                        field("arm"),
                        field("scenario"),
                        field("case"),
                        field("reason"),
                    ));
                }
                _ => {}
            }
        }

        let latency = samples
            .into_iter()
            .filter_map(|((arm, label), records)| {
                let walls: Vec<f64> = records
                    .iter()
                    .filter_map(|r| r["wall_ms"].as_f64())
                    .collect();
                let bytes: Vec<f64> = records
                    .iter()
                    .filter_map(|r| r["stdout_bytes"].as_f64())
                    .collect();
                Some(LatencyRow {
                    arm,
                    label,
                    summary: Summary::of(&walls)?,
                    failed: records
                        .iter()
                        .filter(|r| r["exit"].as_i64() != Some(0) || r["timed_out"] == true)
                        .count(),
                    stdio_held_open: records
                        .iter()
                        .filter(|r| r["stdio_held_open"] == true)
                        .count(),
                    stdout_bytes: Summary::of(&bytes).map_or(0.0, |s| s.p50),
                })
            })
            .collect();

        let cases = trials
            .into_iter()
            .map(|((arm, scenario, case), records)| case_row(arm, scenario, case, &records))
            .collect();

        Self {
            latency,
            cases,
            skipped,
        }
    }

    /// Critical failures and trials for one arm, summed over every case.
    pub fn critical_totals(&self, arm: &str) -> (usize, usize) {
        self.cases
            .iter()
            .filter(|row| row.arm == arm)
            .fold((0, 0), |(failures, trials), row| {
                (failures + row.critical_trials, trials + row.trials)
            })
    }

    /// The arms present in this report, in name order.
    pub fn arms(&self) -> Vec<String> {
        let mut arms: Vec<String> = self
            .latency
            .iter()
            .map(|row| row.arm.clone())
            .chain(self.cases.iter().map(|row| row.arm.clone()))
            .collect();
        arms.sort();
        arms.dedup();
        arms
    }

    /// Renders the report as Markdown tables.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "## Latency\n");
        let _ = writeln!(
            out,
            "| Arm | Operation | n | p50 ms | p95 ms | min ms | max ms | Failed | Pipes held open | Median stdout bytes |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|---|");
        for row in &self.latency {
            let s = &row.summary;
            let _ = writeln!(
                out,
                "| {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} | {:.0} |",
                row.arm,
                row.label,
                s.n,
                s.p50,
                s.p95,
                s.min,
                s.max,
                row.failed,
                row.stdio_held_open,
                row.stdout_bytes
            );
        }

        let _ = writeln!(out, "\n## Cases\n");
        let _ = writeln!(
            out,
            "| Arm | Scenario | Case | Trials | Critical trials | Critical classes | Observed |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|");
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
            let mut observed: Vec<String> = row
                .tallies
                .iter()
                .map(|(key, count)| format!("{key} {count}/{}", row.trials))
                .collect();
            observed.extend(
                row.medians
                    .iter()
                    .map(|(key, median)| format!("{key} median {median:.1}")),
            );
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                row.arm,
                row.scenario,
                row.case,
                row.trials,
                row.critical_trials,
                classes,
                observed.join("; ")
            );
        }

        let _ = writeln!(out, "\n## Critical failure rate by arm\n");
        let _ = writeln!(
            out,
            "| Arm | Critical trials | Trials | Rate | Wilson 95% interval |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|");
        for arm in self.arms() {
            let (failures, trials) = self.critical_totals(&arm);
            if trials == 0 {
                continue;
            }
            let (low, high) = wilson_95(failures, trials);
            let _ = writeln!(
                out,
                "| {arm} | {failures} | {trials} | {:.1}% | {:.1}% to {:.1}% |",
                100.0 * failures as f64 / trials as f64,
                100.0 * low,
                100.0 * high
            );
        }

        if !self.skipped.is_empty() {
            let _ = writeln!(out, "\n## Skipped\n");
            let _ = writeln!(out, "| Arm | Scenario | Case | Reason |");
            let _ = writeln!(out, "|---|---|---|---|");
            for (arm, scenario, case, reason) in &self.skipped {
                let _ = writeln!(out, "| {arm} | {scenario} | {case} | {reason} |");
            }
        }
        out
    }
}

fn case_row(arm: String, scenario: String, case: String, records: &[&Value]) -> CaseRow {
    let mut critical: BTreeMap<CriticalFailure, usize> = BTreeMap::new();
    let mut critical_trials = 0;
    let mut tallies: BTreeMap<String, usize> = BTreeMap::new();
    let mut numbers: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for record in records {
        let classes: Vec<CriticalFailure> = record["critical"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| CriticalFailure::parse(name.as_str()?))
            .collect();
        if !classes.is_empty() {
            critical_trials += 1;
        }
        for class in classes {
            *critical.entry(class).or_default() += 1;
        }
        for (key, value) in record["observed"].as_object().into_iter().flatten() {
            match value {
                Value::Bool(flag) => *tallies.entry(key.clone()).or_default() += usize::from(*flag),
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
    let medians = numbers
        .into_iter()
        .filter_map(|(key, values)| Some((key, Summary::of(&values)?.p50)))
        .collect();
    CaseRow {
        arm,
        scenario,
        case,
        trials: records.len(),
        critical,
        critical_trials,
        tallies,
        medians,
    }
}

/// The change in p50 for one operation between two runs of the same arm.
#[derive(Debug, Clone, PartialEq)]
pub struct DriftRow {
    pub arm: String,
    pub label: String,
    pub baseline_p50: f64,
    pub current_p50: f64,
    /// Relative change as a fraction.
    pub drift: f64,
}

/// Compares p50 latency between two runs for every operation both measured.
pub fn repeatability(baseline: &Report, current: &Report) -> Vec<DriftRow> {
    baseline
        .latency
        .iter()
        .filter_map(|before| {
            let after = current
                .latency
                .iter()
                .find(|row| row.arm == before.arm && row.label == before.label)?;
            Some(DriftRow {
                arm: before.arm.clone(),
                label: before.label.clone(),
                baseline_p50: before.summary.p50,
                current_p50: after.summary.p50,
                drift: drift(before.summary.p50, after.summary.p50),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(arm: &str, label: Option<&str>, wall: f64, exit: i64) -> Value {
        json!({"type": "command", "arm": arm, "scenario": "warm", "op": "eval", "label": label,
               "wall_ms": wall, "exit": exit, "timed_out": false, "stdio_held_open": false, "stdout_bytes": 10})
    }

    fn trial(arm: &str, case: &str, critical: &[&str], observed: Value) -> Value {
        json!({"type": "trial", "arm": arm, "scenario": "traps", "case": case, "trial": 0,
               "critical": critical, "observed": observed})
    }

    #[test]
    fn latency_rows_use_only_labeled_commands() {
        let records = vec![
            command("a", Some("eval"), 4.0, 0),
            command("a", Some("eval"), 6.0, 0),
            command("a", Some("eval"), 5.0, 1),
            command("a", None, 900.0, 0),
            command("b", Some("eval"), 100.0, 0),
        ];
        let report = Report::from_records(&records);
        assert_eq!(report.latency.len(), 2);
        let a = &report.latency[0];
        assert_eq!((a.arm.as_str(), a.label.as_str()), ("a", "eval"));
        assert_eq!((a.summary.n, a.summary.p50, a.summary.max), (3, 5.0, 6.0));
        assert_eq!(a.failed, 1);
        assert_eq!(a.stdout_bytes, 10.0);
    }

    #[test]
    fn cases_count_critical_classes_and_tally_observations() {
        let records = vec![
            trial(
                "a",
                "occluded",
                &[],
                json!({"handler_ran": false, "wall_ms": 7.0}),
            ),
            trial(
                "a",
                "occluded",
                &["false_success"],
                json!({"handler_ran": false, "wall_ms": 9.0}),
            ),
            trial(
                "a",
                "occluded",
                &["false_success", "hang"],
                json!({"handler_ran": true, "wall_ms": 8.0}),
            ),
            trial("a", "other", &["not_a_class"], json!({})),
            json!({"type": "skipped", "arm": "a", "scenario": "traps", "case": "dialog", "reason": "no ref"}),
        ];
        let report = Report::from_records(&records);
        let row = &report.cases[0];
        assert_eq!(
            (row.case.as_str(), row.trials, row.critical_trials),
            ("occluded", 3, 2)
        );
        assert_eq!(row.critical[&CriticalFailure::FalseSuccess], 2);
        assert_eq!(row.critical[&CriticalFailure::Hang], 1);
        assert_eq!(row.tallies["handler_ran"], 1);
        assert_eq!(row.medians["wall_ms"], 8.0);
        assert_eq!(report.cases[1].critical_trials, 0);
        assert_eq!(report.critical_totals("a"), (2, 4));
        assert_eq!(report.skipped.len(), 1);

        let markdown = report.to_markdown();
        assert!(markdown.contains("| a | traps | occluded | 3 | 2 | false_success 2, hang 1 |"));
        assert!(markdown.contains("| a | 2 | 4 | 50.0% |"));
        assert!(markdown.contains("| a | traps | dialog | no ref |"));
    }

    #[test]
    fn repeatability_compares_matching_operations_only() {
        let first = Report::from_records(&[
            command("a", Some("eval"), 100.0, 0),
            command("a", Some("click"), 50.0, 0),
        ]);
        let second = Report::from_records(&[command("a", Some("eval"), 108.0, 0)]);
        let rows = repeatability(&first, &second);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "eval");
        assert!((rows[0].drift - 0.08).abs() < 1e-9);
    }
}
