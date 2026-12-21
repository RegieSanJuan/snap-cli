//! Latency scenarios: process start, cold open, warm commands, and the flow.
//!
//! A latency sample counts only when its effect is verified. Each warm batch
//! ends with a check of the page's own counters, so a tool that returns
//! quickly without doing the work is recorded as a false success and its
//! samples are not reported as fast.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::{Env, Scenario, Session, command_fields, marked};
use crate::adapter::{Op, find_ref};
use crate::metrics::{CriticalFailure, Verdict};
use crate::process::{self, Outcome};
use crate::record::millis;

/// Unrecorded-as-sample repetitions before each warm measurement.
const WARMUPS: usize = 3;
/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);
/// Sessions run at once in the parallel scenario.
const PARALLEL_SESSIONS: usize = 4;
/// The values the sign-up page accepts.
const EMAIL: &str = "ada@example.com";
const PASSWORD: &str = "synthetic-password-1";

/// Process start cost: the version flag, which does no browser work.
pub(super) fn start(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let args = env.tool.version_args();
    for trial in 0..trials + WARMUPS {
        let outcome = process::run(&mut env.command(&args), env.ceiling)?;
        let warmup = trial < WARMUPS;
        env.recorder.write(json!({
            "type": "command",
            "arm": env.tool.arm(),
            "scenario": Scenario::Start.name(),
            "session": null,
            "trial_id": null,
            "op": "version",
            "label": if warmup { Value::Null } else { "start".into() },
            "warmup": warmup,
            "wall_ms": millis(outcome.wall),
            "eof_ms": outcome.eof.map(millis),
            "exit": outcome.exit,
            "timed_out": outcome.timed_out,
            "stdio_held_open": outcome.stdio_held_open,
            "unreaped": outcome.unreaped,
            "hang": if outcome.timed_out { Some("ceiling") } else { None },
            "effect_ok": outcome.ok() && !outcome.stdout.trim().is_empty(),
            "stdout_bytes": outcome.stdout_bytes,
            "stderr_bytes": outcome.stderr_bytes,
        }))?;
    }
    Ok(())
}

/// Opens a session with no daemon running, measures it, closes it, and checks
/// that nothing is left.
pub(super) fn cold(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "close_leaves_nothing";
    let url = env.url("/signup.html");
    for trial in 0..trials {
        let session = env.session(Scenario::Cold);
        session.begin();
        let open = session.open(&url, Some("cold_open"))?;
        let mut observed = Map::new();
        command_fields("open", &open, &mut observed);
        if open.ok() {
            thread::sleep(BROWSER_SETTLE);
            if let Some(table) = session.sample() {
                let state = session.state.borrow();
                let browser: Vec<_> = state
                    .tree
                    .iter()
                    .filter(|identity| Some(*identity) != state.daemon.as_ref())
                    .collect();
                observed.insert(
                    "daemon_rss_kb".into(),
                    table.rss_kb(state.daemon.iter()).into(),
                );
                observed.insert(
                    "browser_tree_rss_kb".into(),
                    table.rss_kb(browser.iter().copied()).into(),
                );
            }
            observed.insert(
                "browser_processes".into(),
                session.browser_processes().into(),
            );
        }
        let report = session.close(Some("close"))?;
        observed.extend(report.observed());
        let (verdict, critical, reason) = if open.ok() {
            report.judge()
        } else {
            (Verdict::Fail, Vec::new(), "open did not succeed")
        };
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}

/// One warm batch: warm-ups, then measured samples, then a check of the
/// page's own evidence that every command took effect.
struct Batch<'a> {
    session: &'a Session<'a>,
    case: &'static str,
    trials: usize,
}

impl Batch<'_> {
    /// Runs the batch. `prepare` runs before each command and is not measured.
    /// `check` judges one command from its own output. `verify` reads the page
    /// afterwards and returns whether `expected` commands took effect, or
    /// `None` when the page could not be read.
    fn run<'o>(
        &self,
        op: &dyn Fn(usize) -> Op<'o>,
        prepare: &dyn Fn() -> io::Result<()>,
        check: &dyn Fn(&Outcome) -> bool,
        verify: &dyn Fn(usize) -> io::Result<Option<bool>>,
    ) -> io::Result<()> {
        let session = self.session;
        session.begin();
        let total = self.trials + WARMUPS;
        let (mut exited_ok, mut checked_ok) = (0, 0);
        for index in 0..total {
            prepare()?;
            let outcome = if index < WARMUPS {
                session.run(op(index))?
            } else {
                session.measure_checked(self.case, op(index), check)?
            };
            exited_ok += usize::from(outcome.ok());
            checked_ok += usize::from(outcome.ok() && check(&outcome));
        }
        let verified = verify(total)?;
        let mut observed = Map::new();
        observed.insert("commands".into(), total.into());
        observed.insert("exited_ok".into(), exited_ok.into());
        observed.insert("output_ok".into(), checked_ok.into());
        observed.insert("effects_verified".into(), verified.into());
        let (verdict, critical, reason) = match verified {
            None => (
                Verdict::Inconclusive,
                vec![],
                "the page could not be read afterwards",
            ),
            Some(true) if checked_ok == total => (Verdict::Pass, vec![], ""),
            Some(true) => (
                Verdict::Fail,
                vec![],
                "a command failed or printed the wrong result",
            ),
            // Every command reported success, and the page says otherwise.
            Some(false) if exited_ok == total => (
                Verdict::Fail,
                vec![CriticalFailure::FalseSuccess],
                "commands exited 0 without taking effect",
            ),
            Some(false) => (
                Verdict::Fail,
                vec![],
                "commands failed and effects are missing",
            ),
        };
        session.finish(self.case, 0, verdict, &critical, reason, observed)
    }
}

/// Measures repeated commands against one warm session.
pub(super) fn warm(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let owned = env.session(Scenario::Warm);
    let session = &owned;
    let warm_url = env.url("/warm.html");
    let opened = session.open(&warm_url, None)?.ok();
    let snapshot = if opened {
        session.visit(&warm_url)?
    } else {
        None
    };
    let Some(snapshot) = snapshot else {
        for case in Scenario::Warm
            .cases()
            .iter()
            .filter(|c| **c != "session_close")
        {
            session.begin();
            session.inconclusive(case, 0, "the warm page did not open")?;
        }
        return session.close_as_trial(0);
    };
    let batch = |case| Batch {
        session,
        case,
        trials,
    };
    let nothing = || Ok(());
    let always = |_: &Outcome| true;
    let unchanged = |_: usize| Ok(Some(true));
    // Reads one of the page's counters and compares it with the command count.
    let counted = |name: &'static str, expected: usize| -> io::Result<Option<bool>> {
        Ok(session
            .read(name)?
            .map(|value| value == expected.to_string()))
    };

    batch("warm_eval").run(
        &|_| Op::Eval {
            expression: "'<<'+(6*7)+'>>'",
        },
        &nothing,
        &|outcome| marked(&outcome.text()).as_deref() == Some("42"),
        &unchanged,
    )?;
    batch("warm_snapshot_small").run(
        &|_| Op::Snapshot,
        &nothing,
        &|outcome| outcome.stdout.contains("button \"Counter\""),
        &unchanged,
    )?;

    match find_ref(&snapshot, "button", "Counter") {
        Some(target) => batch("warm_click").run(
            &|_| Op::Click { target: &target },
            &nothing,
            &always,
            &|total| counted("clicks", total),
        )?,
        None => missing_ref(session, "warm_click")?,
    }
    match find_ref(&snapshot, "textbox", "Name") {
        Some(target) => batch("warm_fill").run(
            &|_| Op::Fill {
                target: &target,
                value: "ada lovelace",
            },
            &nothing,
            &always,
            &|_| {
                let value = session.read("document.getElementById('name').value")?;
                Ok(value.map(|value| value == "ada lovelace"))
            },
        )?,
        None => missing_ref(session, "warm_fill")?,
    }
    match find_ref(&snapshot, "checkbox", "Subscribe") {
        Some(target) => batch("warm_check").run(
            &|_| Op::Check { target: &target },
            // Clearing the box from script fires no change event, so every
            // check has real work to do and is counted exactly once.
            &|| {
                session.run(Op::Eval {
                    expression: "(document.getElementById('cb').checked=false,0)",
                })?;
                Ok(())
            },
            &always,
            &|total| counted("changes", total),
        )?,
        None => missing_ref(session, "warm_check")?,
    }
    match find_ref(&snapshot, "textbox", "Keys") {
        Some(target) => {
            // Focus the field once. The key presses that follow land in it.
            session.run(Op::Click { target: &target })?;
            batch("warm_press").run(&|_| Op::Press { key: "a" }, &nothing, &always, &|total| {
                counted("keys", total)
            })?;
        }
        None => missing_ref(session, "warm_press")?,
    }

    let urls: Vec<String> = (0..trials + WARMUPS)
        .map(|index| format!("{warm_url}?i={index}"))
        .collect();
    batch("warm_goto").run(
        &|index| Op::Goto { url: &urls[index] },
        &nothing,
        &always,
        &|total| {
            let search = session.read("location.search")?;
            Ok(search.map(|search| search == format!("?i={}", total - 1)))
        },
    )?;

    if session.visit(&env.url("/big.html"))?.is_some() {
        batch("warm_snapshot_large").run(
            &|_| Op::Snapshot,
            &nothing,
            &|outcome| outcome.stdout.contains("Add item 300 to cart"),
            &unchanged,
        )?;
    } else {
        session.begin();
        session.inconclusive("warm_snapshot_large", 0, "the large page did not open")?;
    }
    session.close_as_trial(0)
}

fn missing_ref(session: &Session<'_>, case: &str) -> io::Result<()> {
    session.begin();
    session.inconclusive(case, 0, "the target's ref was not in the snapshot")
}

/// Runs the sign-up flow from a cold start, once per trial.
pub(super) fn flow(env: &Env<'_>, trials: usize) -> io::Result<()> {
    for trial in 0..trials {
        let session = env.session(Scenario::Flow);
        signup_flow(env, &session, "signup", trial)?;
        session.close_as_trial(trial)?;
    }
    Ok(())
}

/// Runs the sign-up flow in several sessions at once.
///
/// The flows of one round share the machine, so their outcomes are not
/// independent trials. Reports say so beside this scenario's figures.
pub(super) fn parallel(env: &Env<'_>, trials: usize) -> io::Result<()> {
    for round in 0..trials {
        let results: Vec<io::Result<()>> = thread::scope(|scope| {
            let handles: Vec<_> = (0..PARALLEL_SESSIONS)
                .map(|_| {
                    scope.spawn(move || {
                        let session = env.session(Scenario::Parallel);
                        signup_flow(env, &session, "signup_x4", round)?;
                        session.close_as_trial(round)
                    })
                })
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
            result?;
        }
    }
    Ok(())
}

/// open, snapshot, fill, fill, check, click, snapshot.
///
/// The page accepts only the exact synthetic email and password and a checked
/// box, and it reports the accepted submission to the witness. The flow passes
/// only when that report exists.
fn signup_flow(env: &Env<'_>, session: &Session<'_>, case: &str, index: usize) -> io::Result<()> {
    let token = session.begin();
    let started = Instant::now();
    let url = env.url(&format!("/signup.html?t={token}"));
    let mut steps: Vec<Outcome> = vec![session.open(&url, Some("flow_open"))?];
    let mut page_shows_success = false;
    if steps[0].ok() {
        steps.push(
            session.measure_checked("flow_snapshot_before", Op::Snapshot, |outcome| {
                outcome.stdout.contains("button \"Create account\"")
            })?,
        );
        let snapshot = steps[1].stdout.clone();
        let refs = (
            find_ref(&snapshot, "textbox", "Email"),
            find_ref(&snapshot, "textbox", "Password"),
            find_ref(&snapshot, "checkbox", "I accept the terms"),
            find_ref(&snapshot, "button", "Create account"),
        );
        if let (Some(email), Some(password), Some(terms), Some(submit)) = refs {
            steps.push(session.measure(
                "flow_fill_email",
                Op::Fill {
                    target: &email,
                    value: EMAIL,
                },
            )?);
            steps.push(session.measure(
                "flow_fill_password",
                Op::Fill {
                    target: &password,
                    value: PASSWORD,
                },
            )?);
            steps.push(session.measure("flow_check", Op::Check { target: &terms })?);
            steps.push(session.measure("flow_click", Op::Click { target: &submit })?);
            let last = session.measure_checked("flow_snapshot_after", Op::Snapshot, |outcome| {
                outcome.stdout.contains("Welcome, ada")
            })?;
            page_shows_success = last.stdout.contains("Welcome, ada");
            steps.push(last);
        }
    }
    let wall = started.elapsed();
    // Collected between commands, so the request is outside every measurement.
    let submitted = session
        .truth(&token, 1)
        .map(|events| events.iter().any(|event| event == "top:handler:submit-ok"));

    let all_ok = steps.iter().all(Outcome::ok);
    let complete = steps.len() == 7;
    let (verdict, critical, reason) = match submitted {
        Some(true) if all_ok && page_shows_success => (Verdict::Pass, vec![], ""),
        Some(true) => (
            Verdict::Fail,
            vec![],
            "submitted, but a step failed or the result was not shown",
        ),
        // Every step claimed success, and the page never accepted the form.
        Some(false) if all_ok && complete => (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "every command exited 0 but the form was not submitted",
        ),
        Some(false) => (
            Verdict::Fail,
            vec![],
            "a step failed and the form was not submitted",
        ),
        None if !all_ok => (Verdict::Fail, vec![], "a step failed"),
        None => (
            Verdict::Inconclusive,
            vec![],
            "the page did not report its events",
        ),
    };
    let mut observed = Map::new();
    observed.insert("steps_run".into(), steps.len().into());
    observed.insert("every_step_exited_ok".into(), all_ok.into());
    observed.insert("page_shows_success".into(), page_shows_success.into());
    observed.insert("witness_saw_submission".into(), submitted.into());
    observed.insert("wall_ms".into(), millis(wall));
    observed.insert(
        "sum_of_command_ms".into(),
        millis(steps.iter().map(|step| step.wall).sum()),
    );
    observed.insert(
        "stdout_bytes".into(),
        steps
            .iter()
            .map(|step| step.stdout_bytes)
            .sum::<u64>()
            .into(),
    );
    session.finish(case, index, verdict, &critical, reason, observed)
}
