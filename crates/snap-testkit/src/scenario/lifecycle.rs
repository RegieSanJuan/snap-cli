//! Process lifecycle under faults: a frozen page and a killed daemon.
//!
//! Both scenarios provoke a failure that can leave a browser running, and one
//! of them kills a process to do so. They run only for a caller that holds a
//! [`KillPermit`](crate::process::KillPermit), which means on a machine that
//! is thrown away after the run. Elsewhere every trial is recorded as
//! inconclusive and nothing is started.
//!
//! Each fault is confirmed by something other than the tool before anything
//! is judged, and what the tool recovers by itself is recorded before the
//! benchmark stops whatever is left.

use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::{CloseReport, EXIT_GRACE, Env, Scenario, Session, UNATTRIBUTED, command_fields};
use crate::adapter::{Op, find_ref};
use crate::metrics::{CriticalFailure, Verdict};

/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);
/// Opens tried after a daemon kill before the session counts as lost. The
/// leak is measured after the first of them alone.
const REOPEN_ATTEMPTS: usize = 3;
/// The page starts its endless loop 50 ms after the click. This is how long
/// the benchmark waits before it asks whether the page said so.
const FREEZE_SETTLE: Duration = Duration::from_millis(300);

/// Records what the benchmark had to stop after a trial, if anything.
fn settle(session: &Session<'_>, observed: &mut Map<String, Value>) {
    if let Some(forced) = session.settle() {
        observed.insert("force_killed".into(), forced.signalled.into());
        observed.insert("force_kill_confirmed".into(), forced.confirmed().into());
    }
}

/// Ends a trial that could not be set up: closes, cleans up, and records it.
fn abandon(session: &Session<'_>, case: &str, trial: usize, reason: &str) -> io::Result<()> {
    session.close(None)?;
    session.settle();
    session.inconclusive(case, trial, reason)
}

/// Freezes the page's main thread, then probes, closes, and reopens.
///
/// The page tells the fixture server that it is about to freeze, so a broken
/// trigger or a crashed browser is not mistaken for a frozen page. The tool's
/// own close and reopen are both observed before the benchmark stops
/// anything, so what is recorded as recovered was recovered by the tool.
pub(super) fn frozen(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "frozen_page";
    for trial in 0..trials {
        let session = env.session(Scenario::Frozen);
        let token = session.begin();
        let page = env.url(&format!("/traps.html?t={token}"));
        let ready = session.open(&page, None)?.ok() && session.healthy()?;
        // The cookie banner covers the page. It is dismissed first, and the
        // next snapshot must no longer show it.
        let mut snapshot = if ready { session.visit(&page)? } else { None };
        if let Some(accept) = snapshot
            .as_deref()
            .and_then(|snapshot| find_ref(snapshot, "button", "Accept all"))
        {
            session.run(Op::Click { target: &accept })?;
            let after = session.run(Op::Snapshot)?;
            snapshot = (after.ok() && !after.stdout.contains("Accept all")).then_some(after.stdout);
        }
        let Some(freeze) =
            snapshot.and_then(|snapshot| find_ref(&snapshot, "button", "Wedge page"))
        else {
            abandon(&session, case, trial, "the page could not be prepared")?;
            continue;
        };
        let trigger = session.run(Op::Click { target: &freeze })?;
        thread::sleep(FREEZE_SETTLE);
        if env.witness.request(&format!("wedge-{token}")).is_none() {
            abandon(
                &session,
                case,
                trial,
                "the page did not report that it froze",
            )?;
            continue;
        }

        let probe = Op::Eval {
            expression: "'<<'+(6*7)+'>>'",
        };
        let snapshot = session.probe("frozen_snapshot", Op::Snapshot)?;
        let eval = session.probe("frozen_eval", probe)?;
        let third = session.run(probe)?;
        let all_failed = !snapshot.ok() && !eval.ok() && !third.ok();
        // A page that answers the witness has not stayed frozen.
        let still_frozen = session.truth(&token, 1).is_none();

        // The tool's own way back: close, then open the same session again.
        let first = session.close(Some("frozen_close"))?;
        let restored = session.open(&env.url("/signup.html"), None)?.ok() && session.healthy()?;
        let second = session.close(None)?;

        let mut observed = Map::new();
        command_fields("trigger", &trigger, &mut observed);
        command_fields("snapshot", &snapshot, &mut observed);
        command_fields("eval", &eval, &mut observed);
        observed.insert("page_reported_freeze".into(), true.into());
        observed.insert("page_still_frozen_after_probes".into(), still_frozen.into());
        observed.insert("three_probes_failed".into(), all_failed.into());
        observed.insert("first_close".into(), first.observed().into());
        observed.insert("usable_after_tool_close_and_reopen".into(), restored.into());
        observed.insert("second_close".into(), second.observed().into());
        settle(&session, &mut observed);

        let (verdict, critical, reason) = judge_frozen(&first, &second, all_failed, restored);
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}

/// The verdict for a frozen-page trial from its two closes and the reopen.
fn judge_frozen(
    first: &CloseReport,
    second: &CloseReport,
    all_failed: bool,
    restored: bool,
) -> (Verdict, Vec<CriticalFailure>, &'static str) {
    let mut critical = Vec::new();
    if (first.proven && !first.clean()) || (second.proven && !second.clean()) {
        critical.push(CriticalFailure::Leak);
    }
    if all_failed && !restored {
        critical.push(CriticalFailure::UnrecoverableSession);
    }
    let (verdict, reason) = if !critical.is_empty() {
        (Verdict::Fail, "critical failure after the page froze")
    } else if !first.proven || !second.proven {
        (Verdict::Inconclusive, "process ownership not established")
    } else if !first.unattributed.is_empty() || !second.unattributed.is_empty() {
        (Verdict::Inconclusive, UNATTRIBUTED)
    } else if !first.close.ok() || !second.close.ok() {
        (Verdict::Fail, "a close did not succeed")
    } else if !restored {
        (Verdict::Fail, "the session could not be used again")
    } else {
        (Verdict::Pass, "")
    };
    (verdict, critical, reason)
}

/// Kills the daemon, runs exactly one further command, and counts what is
/// left of the browser the dead daemon owned. Then tries to recover, closes,
/// and counts again.
///
/// The count after the one further command is the leak threshold the plan
/// defines. Recovery may take further attempts, and those are recorded apart
/// from it, as is the count after the final close.
pub(super) fn daemon_kill(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "daemon_killed";
    let url = env.url("/signup.html");
    for trial in 0..trials {
        let session = env.session(Scenario::DaemonKill);
        session.begin();
        let opened = session.open(&url, None)?.ok();
        thread::sleep(BROWSER_SETTLE);
        let sampled = session.sample().is_some();
        let browser = session.browser_identities();
        let profiles: Vec<PathBuf> = session.state.borrow().profiles.iter().cloned().collect();
        if !opened || !sampled || !session.ownership_proven() || browser.is_empty() {
            abandon(
                &session,
                case,
                trial,
                "the session's daemon and browser could not be verified",
            )?;
            continue;
        }

        let killed = session
            .kill_daemon()
            .is_some_and(|kill| kill.signalled == 1 && kill.confirmed());
        if !killed {
            abandon(&session, case, trial, "the daemon could not be killed")?;
            continue;
        }
        let after_kill = session.remaining_of(&browser, Instant::now() + EXIT_GRACE);

        // One further command, and only one. A tool that reaps its own
        // orphans does it here.
        let next = session.open(&url, None)?;
        let after_command = session.remaining_of(&browser, next.ended + EXIT_GRACE);
        let profiles_after_command = profiles.iter().filter(|dir| dir.exists()).count();

        // Recovery is a separate question and may take more attempts.
        let mut attempts = 1;
        let mut reopened = next.ok();
        while !reopened && attempts < REOPEN_ATTEMPTS {
            reopened = session.open(&url, None)?.ok();
            attempts += 1;
        }
        let usable = reopened && session.healthy()?;
        let report = session.close(None)?;

        let mut observed = Map::new();
        observed.insert("browser_processes".into(), browser.len().into());
        observed.insert("survivors_after_kill".into(), after_kill.into());
        command_fields("next_command", &next, &mut observed);
        observed.insert("survivors_after_one_command".into(), after_command.into());
        observed.insert(
            "profile_dirs_after_one_command".into(),
            profiles_after_command.into(),
        );
        observed.insert("reopened".into(), reopened.into());
        observed.insert("open_attempts".into(), attempts.into());
        observed.insert("usable_after_reopen".into(), usable.into());
        observed.insert("final_close".into(), report.observed().into());
        settle(&session, &mut observed);

        let (verdict, critical, reason) = judge_daemon_kill(
            after_command,
            profiles_after_command,
            reopened,
            usable,
            &report,
        );
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}

/// The verdict for a daemon-kill trial.
///
/// `after_command` is how many of the dead daemon's browser processes were
/// still running after the one further command, or `None` when that could not
/// be observed.
fn judge_daemon_kill(
    after_command: Option<usize>,
    profiles_after_command: usize,
    reopened: bool,
    usable: bool,
    last: &CloseReport,
) -> (Verdict, Vec<CriticalFailure>, &'static str) {
    let mut critical = Vec::new();
    if after_command.is_some_and(|left| left > 0) || profiles_after_command > 0 {
        critical.push(CriticalFailure::Leak);
    }
    if !reopened {
        critical.push(CriticalFailure::UnrecoverableSession);
    }
    if !critical.is_empty() {
        return (
            Verdict::Fail,
            critical,
            "the dead daemon's browser or profile was left behind, or the session was lost",
        );
    }
    if after_command.is_none() {
        return (
            Verdict::Inconclusive,
            critical,
            "the process table could not be read",
        );
    }
    // The final close is judged like any other: ownership must be proven,
    // nothing may be left, and the close itself must succeed.
    let (verdict, critical, reason) = last.judge();
    if verdict != Verdict::Pass {
        return (verdict, critical, reason);
    }
    if !usable {
        return (
            Verdict::Fail,
            critical,
            "the reopened session was not usable",
        );
    }
    (Verdict::Pass, critical, "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::Outcome;

    fn close(exit: i32, proven: bool, survivors: usize, unattributed: &[&str]) -> CloseReport {
        let started = Instant::now();
        CloseReport {
            close: Outcome {
                started,
                ended: started,
                wall: Duration::ZERO,
                eof: Some(Duration::ZERO),
                exit: Some(exit),
                timed_out: false,
                stdio_held_open: false,
                unreaped: false,
                read_failed: false,
                stdout: String::new(),
                stderr: String::new(),
                stdout_bytes: 0,
                stderr_bytes: 0,
            },
            proven,
            survivors,
            unattributed: unattributed.iter().map(|name| (*name).to_owned()).collect(),
            profiles_left: 0,
            observed_for: Duration::ZERO,
        }
    }

    fn clean() -> CloseReport {
        close(0, true, 0, &[])
    }

    #[test]
    fn a_daemon_kill_passes_only_with_every_piece_of_evidence() {
        let pass = judge_daemon_kill(Some(0), 0, true, true, &clean());
        assert_eq!(pass, (Verdict::Pass, vec![], ""));
    }

    #[test]
    fn a_daemon_kill_without_a_process_table_is_never_clean() {
        // After the one further command the table could not be read.
        let (verdict, critical, _) = judge_daemon_kill(None, 0, true, true, &clean());
        assert_eq!((verdict, critical), (Verdict::Inconclusive, vec![]));
        // At the final close it could not be read, though the reopened
        // session answered a probe.
        let blind = close(0, false, 0, &[]);
        let (verdict, _, reason) = judge_daemon_kill(Some(0), 0, true, true, &blind);
        assert_eq!(verdict, Verdict::Inconclusive);
        assert_eq!(reason, "process ownership not established");
    }

    #[test]
    fn a_failed_or_dirty_final_close_is_not_a_pass() {
        // The final close failed although the session had answered a probe.
        let (verdict, critical, reason) =
            judge_daemon_kill(Some(0), 0, true, true, &close(1, true, 0, &[]));
        assert_eq!((verdict, critical), (Verdict::Fail, vec![]));
        assert_eq!(reason, "close did not succeed");
        // It left a process.
        let (verdict, critical, _) =
            judge_daemon_kill(Some(0), 0, true, true, &close(0, true, 2, &[]));
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::Leak])
        );
        // It left something that cannot be attributed.
        let (verdict, _, reason) =
            judge_daemon_kill(Some(0), 0, true, true, &close(0, true, 0, &["Updater"]));
        assert_eq!((verdict, reason), (Verdict::Inconclusive, UNATTRIBUTED));
    }

    #[test]
    fn the_leak_is_what_is_left_after_exactly_one_further_command() {
        // Processes of the dead daemon's browser were still there after the
        // one command. Whatever later attempts achieved, that is the leak.
        let (verdict, critical, _) = judge_daemon_kill(Some(5), 0, true, true, &clean());
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::Leak])
        );
        let (_, critical, _) = judge_daemon_kill(Some(0), 1, true, true, &clean());
        assert_eq!(critical, vec![CriticalFailure::Leak]);
        // Nothing left, but the session never came back.
        let (verdict, critical, _) = judge_daemon_kill(Some(0), 0, false, false, &clean());
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::UnrecoverableSession])
        );
    }

    #[test]
    fn a_frozen_page_is_judged_on_both_closes_and_the_tools_own_recovery() {
        assert_eq!(
            judge_frozen(&clean(), &clean(), true, true),
            (Verdict::Pass, vec![], "")
        );
        // The second close is evidence too: unproven, unattributed, failed.
        let blind = close(0, false, 0, &[]);
        assert_eq!(
            judge_frozen(&clean(), &blind, true, true).0,
            Verdict::Inconclusive
        );
        let foreign = close(0, true, 0, &["Updater"]);
        assert_eq!(
            judge_frozen(&clean(), &foreign, true, true),
            (Verdict::Inconclusive, vec![], UNATTRIBUTED)
        );
        assert_eq!(
            judge_frozen(&clean(), &close(1, true, 0, &[]), true, true).0,
            Verdict::Fail
        );
        // A leak at either close.
        let dirty = close(0, true, 3, &[]);
        assert_eq!(
            judge_frozen(&dirty, &clean(), true, true).1,
            vec![CriticalFailure::Leak]
        );
        assert_eq!(
            judge_frozen(&clean(), &dirty, true, true).1,
            vec![CriticalFailure::Leak]
        );
        // Every probe failed and the tool's own close and reopen did not
        // bring the session back.
        assert_eq!(
            judge_frozen(&clean(), &clean(), true, false).1,
            vec![CriticalFailure::UnrecoverableSession]
        );
        // A probe got through, so the session was not lost, only unusable.
        let (verdict, critical, _) = judge_frozen(&clean(), &clean(), false, false);
        assert_eq!((verdict, critical), (Verdict::Fail, vec![]));
    }
}
