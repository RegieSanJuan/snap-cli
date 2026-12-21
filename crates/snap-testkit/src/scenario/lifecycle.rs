//! Lifecycle scenarios: a page that stops responding, and a daemon that dies.

use std::io;
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::{Env, Scenario, daemon_tree, excerpt, hangs, survivors_after};
use crate::adapter::{Op, find_ref};
use crate::metrics::CriticalFailure;
use crate::process::{ProcessTable, kill_processes};
use crate::record::millis;

/// Time for the fixture's deferred infinite loop to begin.
const FREEZE_DELAY: Duration = Duration::from_millis(500);
/// Time allowed for processes to exit before they count as leaked.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);

/// Freezes the page, then checks that commands still return and that the
/// session can be closed and opened again.
pub(super) fn frozen(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "frozen_page";
    for trial in 0..trials {
        let session = env.session(Scenario::Frozen);
        let before = ProcessTable::capture().ok();
        session.run(Op::Open {
            url: &env.url("/traps.html"),
        })?;
        let snapshot = session.visit_traps_without_banner()?;
        let Some(freeze) = find_ref(&snapshot, "button", "Wedge page") else {
            env.skipped(Scenario::Frozen, case, "no ref for the freeze button")?;
            session.run(Op::Close)?;
            continue;
        };
        let tree = before
            .as_ref()
            .and_then(|before| daemon_tree(env, &session, before));
        let click = session.run(Op::Click { target: &freeze })?;
        thread::sleep(FREEZE_DELAY);

        let snapshot = session.measure("frozen_snapshot", Op::Snapshot)?;
        let eval = session.measure("frozen_eval", Op::Eval { expression: "1+1" })?;
        let close = session.measure("frozen_close", Op::Close)?;
        let survivors = match &tree {
            Some(tree) => survivors_after(&tree.all(), EXIT_GRACE),
            None => Vec::new(),
        };
        let reopen = session.run(Op::Open {
            url: &env.url("/signup.html"),
        })?;
        let reclose = session.run(Op::Close)?;

        let mut critical = hangs(&[&click, &snapshot, &eval, &close, &reopen, &reclose]);
        if !survivors.is_empty() {
            critical.push(CriticalFailure::Leak);
        }
        if !reopen.ok() {
            critical.push(CriticalFailure::UnrecoverableSession);
        }
        env.trial(
            Scenario::Frozen,
            case,
            trial,
            &critical,
            json!({
                "snapshot_exit": snapshot.exit,
                "snapshot_wall_ms": millis(snapshot.wall),
                "snapshot_timed_out": snapshot.timed_out,
                "snapshot_message": excerpt(&snapshot.text()),
                "eval_exit": eval.exit,
                "eval_wall_ms": millis(eval.wall),
                "eval_timed_out": eval.timed_out,
                "close_exit": close.exit,
                "close_wall_ms": millis(close.wall),
                "process_tree_observed": tree.is_some(),
                "survivors_after_close": survivors.len(),
                "reopen_exit": reopen.exit,
            }),
        )?;
        kill_processes(&survivors);
    }
    Ok(())
}

/// Kills the daemon, runs one further command and a close, and counts what is
/// left of the browser the dead daemon owned.
pub(super) fn daemon_kill(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "daemon_killed";
    if let Err(error) = ProcessTable::capture() {
        return env.skipped(Scenario::DaemonKill, case, &error.to_string());
    }
    let url = env.url("/signup.html");
    for trial in 0..trials {
        let session = env.session(Scenario::DaemonKill);
        let before = ProcessTable::capture()?;
        session.run(Op::Open { url: &url })?;
        thread::sleep(BROWSER_SETTLE);
        let Some(tree) = daemon_tree(env, &session, &before) else {
            env.skipped(Scenario::DaemonKill, case, "daemon process not found")?;
            session.run(Op::Close)?;
            continue;
        };

        kill_processes(&[tree.daemon]);
        let after_kill = survivors_after(&tree.browser, EXIT_GRACE);
        let reopen = session.run(Op::Open { url: &url })?;
        let close = session.run(Op::Close)?;
        let after_close = survivors_after(&tree.browser, EXIT_GRACE);

        let mut critical = hangs(&[&reopen, &close]);
        if !after_close.is_empty() {
            critical.push(CriticalFailure::Leak);
        }
        if !reopen.ok() {
            critical.push(CriticalFailure::UnrecoverableSession);
        }
        env.trial(
            Scenario::DaemonKill,
            case,
            trial,
            &critical,
            json!({
                "browser_processes": tree.browser.len(),
                "survivors_5s_after_kill": after_kill.len(),
                "reopen_exit": reopen.exit,
                "reopen_wall_ms": millis(reopen.wall),
                "survivors_after_next_command_and_close": after_close.len(),
            }),
        )?;
        // Scoped cleanup: only the dead daemon's own descendants.
        kill_processes(&after_close);
    }
    Ok(())
}
