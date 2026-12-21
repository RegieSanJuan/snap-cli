//! Lifecycle scenarios: a page that stops responding, and a daemon that dies.
//!
//! Both act only on processes the session is proven to own. When ownership
//! cannot be established, the trial is inconclusive and nothing is signalled.

use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde_json::Map;

use super::{EXIT_GRACE, Env, KILL_CONFIRM, Scenario, UNATTRIBUTED, command_fields, marked};
use crate::adapter::{Op, find_ref};
use crate::metrics::{CriticalFailure, Verdict};
use crate::process::{Identity, kill_owned};

/// Time for the fixture's deferred infinite loop to begin.
const FREEZE_DELAY: Duration = Duration::from_millis(500);
/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);
/// A page that answers this quickly is not frozen.
const RESPONSIVE: Duration = Duration::from_secs(1);
/// Consecutive failed attempts after which the session counts as lost.
const ATTEMPTS: usize = 3;

/// Freezes the page, then checks that commands still return within their
/// deadlines, that `close` leaves nothing, and that the session can be used
/// again afterwards.
pub(super) fn frozen(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "frozen_page";
    let page = env.url("/traps.html");
    for trial in 0..trials {
        let session = env.session(Scenario::Frozen);
        session.begin();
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
        let freeze = snapshot.and_then(|snapshot| find_ref(&snapshot, "button", "Wedge page"));
        let Some(freeze) = freeze else {
            session.close(None)?;
            session.inconclusive(case, trial, "the page was not ready to be frozen")?;
            continue;
        };
        let trigger = session.run(Op::Click { target: &freeze })?;
        thread::sleep(FREEZE_DELAY);

        let probe = Op::Eval {
            expression: "'<<'+(6*7)+'>>'",
        };
        let snapshot = session.measure("frozen_snapshot", Op::Snapshot)?;
        let eval = session.measure("frozen_eval", probe)?;
        let answered = eval.ok() && marked(&eval.text()).as_deref() == Some("42");
        if snapshot.ok() && answered && eval.wall < RESPONSIVE {
            session.close(None)?;
            session.inconclusive(case, trial, "the page did not freeze")?;
            continue;
        }
        let third = session.run(probe)?;
        let all_failed = !snapshot.ok() && !eval.ok() && !third.ok();

        let report = session.close(Some("frozen_close"))?;
        // The tool's own way back: open the same session again.
        let restored = session.open(&env.url("/signup.html"), None)?.ok() && session.healthy()?;
        let second = session.close(None)?;

        let mut observed = Map::new();
        command_fields("trigger", &trigger, &mut observed);
        command_fields("snapshot", &snapshot, &mut observed);
        command_fields("eval", &eval, &mut observed);
        observed.insert("three_probes_failed".into(), all_failed.into());
        observed.extend(report.observed());
        observed.insert("usable_after_close_and_reopen".into(), restored.into());
        observed.insert(
            "survivors_after_second_close".into(),
            second.survivors.into(),
        );

        let (mut verdict, mut critical, mut reason) = report.judge();
        if second.survivors > 0 || second.profiles_left > 0 {
            critical.push(CriticalFailure::Leak);
        }
        if all_failed && !restored {
            critical.push(CriticalFailure::UnrecoverableSession);
        }
        if !critical.is_empty() {
            verdict = Verdict::Fail;
            reason = "critical failure after the page froze";
        } else if verdict == Verdict::Pass && !restored {
            (verdict, reason) = (Verdict::Fail, "the session could not be used again");
        }
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}

/// Kills the daemon, runs one further command, and counts what is left of the
/// browser the dead daemon owned. Then closes and counts again.
///
/// The count after the one further command is the leak threshold the plan
/// defines. The count after the final close is recorded beside it.
pub(super) fn daemon_kill(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "daemon_killed";
    let url = env.url("/signup.html");
    for trial in 0..trials {
        let session = env.session(Scenario::DaemonKill);
        session.begin();
        let opened = session.open(&url, None)?.ok();
        thread::sleep(BROWSER_SETTLE);
        session.sample();
        let owned = {
            let state = session.state.borrow();
            state.daemon.clone().map(|daemon| {
                let browser: BTreeSet<Identity> = state
                    .tree
                    .iter()
                    .filter(|p| **p != daemon)
                    .cloned()
                    .collect();
                let profiles: Vec<PathBuf> = state.profiles.iter().cloned().collect();
                (daemon, browser, profiles)
            })
        };
        let Some((daemon, browser, profiles)) = owned.filter(|_| opened) else {
            session.close(None)?;
            session.inconclusive(case, trial, "the session's daemon could not be verified")?;
            continue;
        };

        let kill = kill_owned(&BTreeSet::from([daemon]), KILL_CONFIRM)?;
        if kill.signalled != 1 || !kill.confirmed() {
            session.close(None)?;
            session.inconclusive(case, trial, "the daemon could not be killed")?;
            continue;
        }
        let after_kill = session.remaining_of(&browser, EXIT_GRACE);

        // One further command. A tool that reaps its own orphans does it here.
        let mut reopened = false;
        for _ in 0..ATTEMPTS {
            if session.open(&url, None)?.ok() {
                reopened = true;
                break;
            }
        }
        let after_command = session.remaining_of(&browser, EXIT_GRACE);
        let profiles_after_command = profiles.iter().filter(|dir| dir.exists()).count();
        let usable = reopened && session.healthy()?;
        let report = session.close(None)?;

        let mut observed = Map::new();
        observed.insert("browser_processes".into(), browser.len().into());
        observed.insert("survivors_after_kill".into(), after_kill.into());
        observed.insert("reopened".into(), reopened.into());
        observed.insert("usable_after_reopen".into(), usable.into());
        observed.insert("survivors_after_one_command".into(), after_command.into());
        observed.insert(
            "profile_dirs_after_one_command".into(),
            profiles_after_command.into(),
        );
        observed.insert(
            "survivors_after_final_close".into(),
            report.survivors.into(),
        );
        observed.insert(
            "profile_dirs_after_final_close".into(),
            report.profiles_left.into(),
        );

        let Some(after_command) = after_command else {
            session.inconclusive(case, trial, "the process table could not be read")?;
            continue;
        };
        let mut critical = Vec::new();
        if after_command > 0 || profiles_after_command > 0 {
            critical.push(CriticalFailure::Leak);
        }
        if !reopened {
            critical.push(CriticalFailure::UnrecoverableSession);
        }
        let (verdict, reason) = if !critical.is_empty() {
            (
                Verdict::Fail,
                "the dead daemon's browser or profile was left behind",
            )
        } else if report.survivors > 0 || report.profiles_left > 0 {
            critical.push(CriticalFailure::Leak);
            (
                Verdict::Fail,
                "processes or a profile remained after the final close",
            )
        } else if !report.unattributed.is_empty() {
            (Verdict::Inconclusive, UNATTRIBUTED)
        } else if !usable {
            (Verdict::Fail, "the reopened session was not usable")
        } else {
            (Verdict::Pass, "")
        };
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}
