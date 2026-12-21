//! Latency scenarios: process start, cold open, warm commands, and the flow.

use std::io;
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::{Env, Scenario, Session, daemon_tree, hangs, survivors_after};
use crate::adapter::{Op, find_ref};
use crate::metrics::CriticalFailure;
use crate::process::{self, Outcome, ProcessTable, kill_processes};
use crate::record::millis;

/// Unrecorded repetitions before each warm measurement.
const WARMUPS: usize = 3;
/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);
/// Time allowed for processes to exit after `close` before they count as leaked.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// Sessions run at once in the parallel scenario.
const PARALLEL_SESSIONS: usize = 4;

/// Process start cost: the version flag, which does no browser work.
pub(super) fn start(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let args = env.tool.version_args();
    for trial in 0..trials + WARMUPS {
        let outcome = process::run(&mut env.command(&args), env.deadline)?;
        if trial < WARMUPS {
            continue;
        }
        env.recorder.write(&json!({
            "type": "command",
            "arm": env.tool.arm(),
            "scenario": Scenario::Start.name(),
            "session": null,
            "op": "version",
            "label": "start",
            "wall_ms": millis(outcome.wall),
            "exit": outcome.exit,
            "timed_out": outcome.timed_out,
            "stdio_held_open": outcome.stdio_held_open,
            "stdout_bytes": outcome.stdout.len(),
            "stderr_bytes": outcome.stderr.len(),
        }))?;
    }
    Ok(())
}

/// Opens a session with no daemon running, measures it, and closes it.
pub(super) fn cold(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let url = env.url("/signup.html");
    for trial in 0..trials {
        let session = env.session(Scenario::Cold);
        let before = ProcessTable::capture().ok();
        let open = session.measure("cold_open", Op::Open { url: &url })?;
        thread::sleep(BROWSER_SETTLE);
        let tree = before
            .as_ref()
            .and_then(|before| daemon_tree(env, &session, before));
        let close = session.measure("close", Op::Close)?;

        let mut critical = hangs(&[&open, &close]);
        let Some(tree) = tree else {
            env.trial(
                Scenario::Cold,
                "close_leaves_nothing",
                trial,
                &critical,
                json!({"open_exit": open.exit, "close_exit": close.exit, "process_tree": "not observed"}),
            )?;
            continue;
        };
        let survivors = survivors_after(&tree.all(), EXIT_GRACE);
        if !survivors.is_empty() {
            critical.push(CriticalFailure::Leak);
        }
        env.trial(
            Scenario::Cold,
            "close_leaves_nothing",
            trial,
            &critical,
            json!({
                "open_exit": open.exit,
                "close_exit": close.exit,
                "daemon_rss_kb": tree.daemon_rss_kb,
                "browser_tree_rss_kb": tree.browser_rss_kb,
                "browser_processes": tree.browser.len(),
                "survivors_after_close": survivors.len(),
            }),
        )?;
        kill_processes(&survivors);
    }
    Ok(())
}

/// Measures repeated commands against one warm session.
pub(super) fn warm(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Warm);
    session.run(Op::Open {
        url: &env.url("/traps.html"),
    })?;
    let traps = session.visit_traps_without_banner()?;
    repeat(&session, trials, "eval", Op::Eval { expression: "1+1" })?;
    repeat(&session, trials, "snapshot_small", Op::Snapshot)?;
    match find_ref(&traps, "button", "No-op button") {
        Some(noop) => repeat(&session, trials, "click", Op::Click { target: &noop })?,
        None => env.skipped(Scenario::Warm, "click", "no-op button ref not found")?,
    }

    let signup = session.visit("/signup.html")?;
    match find_ref(&signup, "textbox", "Email") {
        Some(email) => repeat(
            &session,
            trials,
            "fill",
            Op::Fill {
                target: &email,
                value: "ada@example.com",
            },
        )?,
        None => env.skipped(Scenario::Warm, "fill", "email ref not found")?,
    }

    session.visit("/big.html")?;
    repeat(&session, trials, "snapshot_large", Op::Snapshot)?;
    session.run(Op::Close)?;
    Ok(())
}

fn repeat(session: &Session<'_>, trials: usize, label: &str, op: Op<'_>) -> io::Result<()> {
    for _ in 0..WARMUPS {
        session.run(op)?;
    }
    for _ in 0..trials {
        session.measure(label, op)?;
    }
    Ok(())
}

/// Runs the sign-up flow from a cold start, once per trial.
pub(super) fn flow(env: &Env<'_>, trials: usize) -> io::Result<()> {
    for trial in 0..trials {
        let session = env.session(Scenario::Flow);
        let result = signup_flow(env, &session)?;
        env.trial(
            Scenario::Flow,
            "signup",
            trial,
            &result.critical,
            result.observed,
        )?;
    }
    Ok(())
}

/// Runs the sign-up flow in several sessions at once.
pub(super) fn parallel(env: &Env<'_>, trials: usize) -> io::Result<()> {
    for trial in 0..trials {
        let sessions: Vec<Session<'_>> = (0..PARALLEL_SESSIONS)
            .map(|_| env.session(Scenario::Parallel))
            .collect();
        let results: Vec<io::Result<FlowResult>> = thread::scope(|scope| {
            let handles: Vec<_> = sessions
                .iter()
                .map(|session| scope.spawn(move || signup_flow(env, session)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(io::Error::other("flow thread panicked")))
                })
                .collect()
        });
        for result in results {
            let result = result?;
            env.trial(
                Scenario::Parallel,
                "signup_x4",
                trial,
                &result.critical,
                result.observed,
            )?;
        }
    }
    Ok(())
}

struct FlowResult {
    critical: Vec<CriticalFailure>,
    observed: serde_json::Value,
}

/// open, snapshot, fill, fill, check, click, snapshot, then close.
fn signup_flow(env: &Env<'_>, session: &Session<'_>) -> io::Result<FlowResult> {
    let mut steps: Vec<Outcome> = Vec::new();
    steps.push(session.measure(
        "flow_open",
        Op::Open {
            url: &env.url("/signup.html"),
        },
    )?);
    steps.push(session.measure("flow_snapshot", Op::Snapshot)?);
    let snapshot = steps[1].stdout.clone();
    let refs = (
        find_ref(&snapshot, "textbox", "Email"),
        find_ref(&snapshot, "textbox", "Password"),
        find_ref(&snapshot, "checkbox", "I accept the terms"),
        find_ref(&snapshot, "button", "Create account"),
    );
    let mut completed = false;
    if let (Some(email), Some(password), Some(terms), Some(submit)) = refs {
        steps.push(session.measure(
            "flow_fill",
            Op::Fill {
                target: &email,
                value: "ada@example.com",
            },
        )?);
        steps.push(session.measure(
            "flow_fill",
            Op::Fill {
                target: &password,
                value: "not-a-real-secret",
            },
        )?);
        steps.push(session.measure("flow_check", Op::Check { target: &terms })?);
        steps.push(session.measure("flow_click", Op::Click { target: &submit })?);
        let last = session.measure("flow_snapshot", Op::Snapshot)?;
        completed = last.stdout.contains("Welcome, ada");
        steps.push(last);
    }
    let close = session.run(Op::Close)?;

    let every_step_ok = steps.iter().all(Outcome::ok);
    let mut all: Vec<&Outcome> = steps.iter().collect();
    all.push(&close);
    let total: Duration = steps.iter().map(|step| step.wall).sum();
    Ok(FlowResult {
        critical: hangs(&all),
        observed: json!({
            "ok": completed && every_step_ok,
            "page_reached_success_state": completed,
            "steps_run": steps.len(),
            "total_ms": millis(total),
            "stdout_bytes": steps.iter().map(|step| step.stdout.len()).sum::<usize>(),
        }),
    })
}
