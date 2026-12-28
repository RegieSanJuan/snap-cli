//! Metric definitions shared by the benchmark runner and its reports.
//!
//! The definitions here are the ones `PLAN.md` gates on. Changing one changes
//! what a published result means, so each has a test that pins its behavior.

use std::time::Duration;

/// Slack added to a tool's stated timeout before an overrun counts as a hang.
pub const DEADLINE_SLACK: Duration = Duration::from_secs(2);
/// How long a command may run when its tool states no timeout for it.
pub const UNSTATED_LIMIT: Duration = Duration::from_secs(60);

/// The wall time beyond which a command counts as a hang.
///
/// This is the tool's own stated timeout plus two seconds, or sixty seconds
/// when the tool states none.
pub fn hang_threshold(stated: Option<Duration>) -> Duration {
    stated.map_or(UNSTATED_LIMIT, |timeout| timeout + DEADLINE_SLACK)
}

/// Outcomes that count against a tool's reliability, per `PLAN.md` §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CriticalFailure {
    /// An action landed on an element other than the one its ref was issued
    /// for. A tool cannot know that a replacement stands for the same thing,
    /// so a click that lands on an identical-looking replacement counts too.
    WrongTarget,
    /// The command exited 0 although the action did not happen.
    FalseSuccess,
    /// The command outlived [`hang_threshold`], was killed at the harness
    /// ceiling, or left the caller's pipes open after it exited.
    Hang,
    /// A session process or profile directory was still present five seconds
    /// after `close`, or after the daemon was killed and one further command
    /// had run.
    Leak,
    /// Three consecutive commands failed and the tool's own close and reopen
    /// did not restore the session.
    UnrecoverableSession,
}

/// The outcome of one trial against the behavior the case expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    /// The expected behavior was observed, with independent evidence.
    Pass,
    /// The tool did something other than the expected behavior.
    Fail,
    /// The trial could not be judged: a precondition failed, or the evidence
    /// needed for a verdict was not available. Never counted as a pass.
    Inconclusive,
}

impl Verdict {
    pub const ALL: [Self; 3] = [Self::Pass, Self::Fail, Self::Inconclusive];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Inconclusive => "inconclusive",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|verdict| verdict.as_str() == name)
    }
}

impl CriticalFailure {
    pub const ALL: [Self; 5] = [
        Self::WrongTarget,
        Self::FalseSuccess,
        Self::Hang,
        Self::Leak,
        Self::UnrecoverableSession,
    ];

    /// The name used in result records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WrongTarget => "wrong_target",
            Self::FalseSuccess => "false_success",
            Self::Hang => "hang",
            Self::Leak => "leak",
            Self::UnrecoverableSession => "unrecoverable_session",
        }
    }

    /// Parses a name written by [`CriticalFailure::as_str`].
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.as_str() == name)
    }
}

/// Order statistics for a set of latency samples in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub min: f64,
    pub max: f64,
}

impl Summary {
    /// Summarizes `samples`. Returns `None` for an empty set.
    pub fn of(samples: &[f64]) -> Option<Self> {
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        Some(Self {
            n: sorted.len(),
            p50: percentile(&sorted, 50.0),
            p95: percentile(&sorted, 95.0),
            min: sorted[0],
            max: sorted[sorted.len() - 1],
        })
    }
}

/// The nearest-rank percentile of an ascending, non-empty slice.
///
/// Nearest rank always returns an observed sample, which keeps a p95 honest
/// for the small sample counts a smoke run uses.
pub fn percentile(sorted: &[f64], percent: f64) -> f64 {
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The Wilson score interval for `events` out of `trials` at 95% confidence.
///
/// Returns the lower and upper bound of the underlying rate. With no trials
/// nothing is known, so the interval is the whole range.
pub fn wilson_95(events: usize, trials: usize) -> (f64, f64) {
    if trials == 0 {
        return (0.0, 1.0);
    }
    const Z: f64 = 1.959_963_984_540_054;
    let n = trials as f64;
    let p = events as f64 / n;
    let z2 = Z * Z;
    let denominator = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denominator;
    let margin = Z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denominator;
    ((center - margin).max(0.0), (center + margin).min(1.0))
}

/// Relative change of `current` against `baseline`, as a fraction.
///
/// Used for the repeatability check between two runs of the same arm.
pub fn drift(baseline: f64, current: f64) -> f64 {
    if baseline == 0.0 {
        return if current == 0.0 { 0.0 } else { f64::INFINITY };
    }
    ((current - baseline) / baseline).abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() < 5e-4
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let samples: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(percentile(&samples, 50.0), 10.0);
        assert_eq!(percentile(&samples, 95.0), 19.0);
        assert_eq!(percentile(&samples, 100.0), 20.0);
        assert_eq!(percentile(&[7.0], 95.0), 7.0);
        assert_eq!(percentile(&[1.0, 2.0, 3.0], 50.0), 2.0);
    }

    #[test]
    fn summary_sorts_and_ignores_non_finite_samples() {
        let summary = Summary::of(&[30.0, 10.0, f64::NAN, 20.0]).expect("summary");
        assert_eq!(
            summary,
            Summary {
                n: 3,
                p50: 20.0,
                p95: 30.0,
                min: 10.0,
                max: 30.0
            }
        );
        assert_eq!(Summary::of(&[]), None);
        assert_eq!(Summary::of(&[f64::INFINITY]), None);
    }

    #[test]
    fn wilson_interval_matches_reference_values() {
        // Zero events in 200 trials still allows a true rate of about 1.9%.
        let (low, high) = wilson_95(0, 200);
        assert!(close(low, 0.0) && close(high, 0.0188), "{low} {high}");
        // Five of five does not prove a rate of 100%.
        let (low, high) = wilson_95(5, 5);
        assert!(close(low, 0.5655) && close(high, 1.0), "{low} {high}");
        let (low, high) = wilson_95(10, 100);
        assert!(close(low, 0.0552) && close(high, 0.1744), "{low} {high}");
        assert_eq!(wilson_95(0, 0), (0.0, 1.0));
    }

    #[test]
    fn drift_is_relative_and_symmetric_in_sign() {
        assert!(close(drift(100.0, 108.0), 0.08));
        assert!(close(drift(100.0, 92.0), 0.08));
        assert_eq!(drift(0.0, 0.0), 0.0);
        assert!(drift(0.0, 1.0).is_infinite());
    }

    #[test]
    fn hang_threshold_is_the_stated_timeout_plus_slack_or_sixty_seconds() {
        assert_eq!(
            hang_threshold(Some(Duration::from_secs(5))),
            Duration::from_secs(7)
        );
        assert_eq!(
            hang_threshold(Some(Duration::from_secs(15))),
            Duration::from_secs(17)
        );
        assert_eq!(hang_threshold(None), Duration::from_secs(60));
    }

    #[test]
    fn verdict_names_round_trip() {
        for verdict in Verdict::ALL {
            assert_eq!(Verdict::parse(verdict.as_str()), Some(verdict));
        }
        assert_eq!(Verdict::parse("clean"), None);
    }

    #[test]
    fn critical_failure_names_round_trip() {
        for class in CriticalFailure::ALL {
            assert_eq!(CriticalFailure::parse(class.as_str()), Some(class));
        }
        assert_eq!(CriticalFailure::parse("retargeted"), None);
    }
}
