//! Latency scenarios: process start, cold open, warm commands, and the flow.
//!
//! A latency sample counts only when its effect is confirmed by something
//! other than the tool's exit status. The pages used here record every input
//! they receive and report once, as they are left, so nothing but the measured
//! command's own work is on the network while it is timed. A batch whose
//! evidence is missing or short is recorded as such, and none of its samples
//! is reported as latency.
//!
//! Three operations have no effect on a page to observe: the version flag,
//! `eval`, and `snapshot`. Their effect is their output, which is checked
//! against a value the benchmark knows in advance.

use std::io;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::{Env, SESSION_CLOSE, Scenario, Session, command_fields, marked};
use crate::adapter::{Op, find_ref};
use crate::metrics::{CriticalFailure, Verdict};
use crate::process::Outcome;
use crate::record::millis;

/// Unrecorded-as-sample repetitions before each warm measurement.
const WARMUPS: usize = 3;
/// Time for a freshly opened browser to finish starting its helpers.
const BROWSER_SETTLE: Duration = Duration::from_secs(1);
/// Sessions run at once in the parallel scenario.
pub(super) const PARALLEL_SESSIONS: usize = 4;
/// The seven measured commands of the sign-up flow, in order.
pub(super) const FLOW_LABELS: [&str; 7] = [
    "flow_open",
    "flow_snapshot_before",
    "flow_fill_email",
    "flow_fill_password",
    "flow_check",
    "flow_click",
    "flow_snapshot_after",
];
/// The values the sign-up page accepts.
const EMAIL: &str = "ada@example.com";
const PASSWORD: &str = "synthetic-password-1";

const NO_REPORT: &str = "the page did not report its events";

/// Process start cost: the version flag, which does no browser work.
///
/// The effect of this command is its output, so every sample must print the
/// version the tool is pinned to.
pub(super) fn start(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Start);
    session.begin();
    let args = env.tool.version_args();
    let pinned = env.tool.pinned_version();
    let reports_version = |outcome: &Outcome| match pinned {
        Some(version) => outcome.text().contains(version),
        None => !outcome.stdout.trim().is_empty(),
    };
    let total = trials + WARMUPS;
    let mut reported = 0;
    for index in 0..total {
        let label = (index >= WARMUPS).then_some("start");
        let outcome =
            session.record("version", &args, None, label, false, Some(&reports_version))?;
        reported += usize::from(outcome.ok() && reports_version(&outcome));
    }
    let mut observed = Map::new();
    observed.insert("commands".into(), total.into());
    observed.insert("reported_pinned_version".into(), reported.into());
    observed.insert("pinned_version".into(), pinned.into());
    let (verdict, reason) = if reported == total {
        (Verdict::Pass, "")
    } else {
        (Verdict::Fail, "a run did not report the pinned version")
    };
    session.confirm_effects(&["start"], verdict == Verdict::Pass);
    session.finish("version_reported", 0, verdict, &[], reason, observed)
}

/// Opens a session with no daemon running, measures it, closes it, and checks
/// that nothing is left.
///
/// The open is confirmed by the fixture server having received the page
/// request and by a daemon the tool named and the process table verified. The
/// close is confirmed by the process table showing nothing left.
pub(super) fn cold(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let case = "close_leaves_nothing";
    for trial in 0..trials {
        let session = env.session(Scenario::Cold);
        let token = session.begin();
        let url = env.url(&format!("/signup.html?id={token}"));
        let open = session.open(&url, Some("cold_open"))?;
        let mut observed = Map::new();
        command_fields("open", &open, &mut observed);
        let requested = env.witness.request(&token).is_some();
        let opened = open.ok() && requested && session.ownership_proven();
        observed.insert("server_saw_page_request".into(), requested.into());
        if open.ok() {
            thread::sleep(BROWSER_SETTLE);
            if let Some(table) = session.sample() {
                let daemon = session.state.borrow().daemon.clone();
                observed.insert("daemon_rss_kb".into(), table.rss_kb(daemon.iter()).into());
                let browser = session.browser_identities();
                observed.insert(
                    "browser_tree_rss_kb".into(),
                    table.rss_kb(browser.iter()).into(),
                );
                observed.insert("browser_processes".into(), browser.len().into());
            }
        }
        let report = session.close(Some("close"))?;
        observed.extend(report.observed());
        let (verdict, critical, reason) = if !open.ok() {
            (Verdict::Fail, Vec::new(), "open did not succeed")
        } else if !requested {
            (
                Verdict::Fail,
                vec![CriticalFailure::FalseSuccess],
                "open exited 0 but the page was never requested",
            )
        } else {
            report.judge()
        };
        session.confirm_effects(&["cold_open"], opened);
        session.confirm_effects(
            &["close"],
            report.close.ok() && report.proven && report.clean(),
        );
        if let Some(forced) = session.settle() {
            observed.insert("force_killed".into(), forced.signalled.into());
            observed.insert("force_kill_confirmed".into(), forced.confirmed().into());
        }
        session.finish(case, trial, verdict, &critical, reason, observed)?;
    }
    Ok(())
}

/// How one warm batch learns whether its commands took effect.
enum Evidence<'a> {
    /// The command's output is its effect. The per-command check decides.
    Output,
    /// The page's own log, reported as the page is left, judged for
    /// `total` commands. `None` from the judge means the log says nothing.
    Page(&'a dyn Fn(&[String], usize) -> bool),
    /// The fixture server's request log, asked about each command.
    Requests(&'a dyn Fn(usize) -> bool),
}

/// One warm batch: warm-ups, then measured samples, then the evidence that
/// every one of them took effect.
struct Batch<'a> {
    session: &'a Session<'a>,
    case: &'static str,
    trials: usize,
    /// The page's witness token, when the batch has a page to ask.
    token: Option<&'a str>,
}

impl Batch<'_> {
    /// Runs the batch inside the trial the caller has begun. `prepare` runs
    /// before each command, is not measured, and says whether it worked.
    /// `check` judges one command from its own output.
    fn run<'o>(
        &self,
        op: &dyn Fn(usize) -> Op<'o>,
        prepare: &dyn Fn(usize) -> io::Result<bool>,
        check: &dyn Fn(usize, &Outcome) -> bool,
        evidence: Evidence<'_>,
    ) -> io::Result<()> {
        let session = self.session;
        let total = self.trials + WARMUPS;
        let (mut prepared, mut exited_ok, mut checked_ok) = (0, 0, 0);
        for index in 0..total {
            prepared += usize::from(prepare(index)?);
            let judge = |outcome: &Outcome| check(index, outcome);
            let outcome = if index < WARMUPS {
                session.run(op(index))?
            } else {
                session.measure_checked(self.case, op(index), &judge)?
            };
            exited_ok += usize::from(outcome.ok());
            checked_ok += usize::from(outcome.ok() && check(index, &outcome));
        }
        let verified = match evidence {
            Evidence::Output => Some(true),
            Evidence::Requests(seen) => Some((0..total).all(seen)),
            Evidence::Page(judge) => match self.token {
                Some(token) => session.leave(token)?.map(|events| judge(&events, total)),
                None => None,
            },
        };
        let mut observed = Map::new();
        observed.insert("commands".into(), total.into());
        observed.insert("prepared_ok".into(), prepared.into());
        observed.insert("exited_ok".into(), exited_ok.into());
        observed.insert("output_ok".into(), checked_ok.into());
        observed.insert("effects_verified".into(), verified.into());
        let (verdict, critical, reason) = match verified {
            _ if prepared != total => (
                Verdict::Inconclusive,
                vec![],
                "a step that prepares the page did not work",
            ),
            None => (Verdict::Inconclusive, vec![], NO_REPORT),
            Some(true) if checked_ok == total => (Verdict::Pass, vec![], ""),
            Some(true) => (
                Verdict::Fail,
                vec![],
                "a command failed or printed the wrong result",
            ),
            // Every command reported success, and the evidence says otherwise.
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
        session.confirm_effects(&[self.case], verdict == Verdict::Pass);
        session.finish(self.case, 0, verdict, &critical, reason, observed)
    }
}

/// How often `event` occurs in `events`.
fn count(events: &[String], event: &str) -> usize {
    events.iter().filter(|seen| *seen == event).count()
}

/// Whether `events` holds `expected(0)`, `expected(1)`, and so on up to
/// `total`, each at least once and first seen in that order.
fn in_order(events: &[String], total: usize, expected: &dyn Fn(usize) -> String) -> bool {
    let mut from = 0;
    (0..total).all(|index| {
        let wanted = expected(index);
        match events[from..].iter().position(|seen| *seen == wanted) {
            Some(at) => {
                from += at + 1;
                true
            }
            None => false,
        }
    })
}

/// Measures repeated commands against one warm session.
pub(super) fn warm(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let owned = env.session(Scenario::Warm);
    let session = &owned;
    let cases = Scenario::Warm
        .cases()
        .iter()
        .filter(|case| **case != SESSION_CLOSE);
    if !session.open(&env.url("/warm.html"), None)?.ok() {
        for case in cases {
            session.begin();
            session.inconclusive(case, 0, "the warm session did not open")?;
        }
        return session.close_as_trial(0);
    }
    let ready = |_: usize| Ok(true);
    let any = |_: usize, _: &Outcome| true;
    let total = trials + WARMUPS;

    // Each batch runs on a page of its own, loaded in leave mode under the
    // batch's token, so its log holds that batch's commands and nothing else.
    for case in cases {
        let token = session.begin();
        let page = env.url(&format!("/warm.html?t={token}&d=leave"));
        let batch = |token| Batch {
            session,
            case,
            trials,
            token,
        };
        let snapshot = match *case {
            "warm_goto" => Some(String::new()),
            "warm_snapshot_large" => session.visit(&env.url("/big.html"))?,
            _ => session.visit(&page)?,
        };
        let Some(snapshot) = snapshot else {
            session.inconclusive(case, 0, "the page did not open")?;
            continue;
        };
        let target = |role: &str, name: &str| find_ref(&snapshot, role, name);
        let no_ref = || session.inconclusive(case, 0, "the target's ref was not in the snapshot");
        match *case {
            "warm_eval" => {
                let expressions: Vec<String> = (0..total)
                    .map(|index| format!("'<<'+(6*7+{index})+'>>'"))
                    .collect();
                batch(None).run(
                    &|index| Op::Eval {
                        expression: &expressions[index],
                    },
                    &ready,
                    &|index, outcome| {
                        marked(&outcome.text()).as_deref() == Some(&(42 + index).to_string())
                    },
                    Evidence::Output,
                )?;
            }
            "warm_snapshot_small" => batch(None).run(
                &|_| Op::Snapshot,
                &ready,
                &|_, outcome| outcome.stdout.contains("button \"Counter\""),
                Evidence::Output,
            )?,
            "warm_snapshot_large" => batch(None).run(
                &|_| Op::Snapshot,
                &ready,
                &|_, outcome| outcome.stdout.contains("Add item 300 to cart"),
                Evidence::Output,
            )?,
            "warm_click" => match target("button", "Counter") {
                Some(target) => batch(Some(&token)).run(
                    &|_| Op::Click { target: &target },
                    &ready,
                    &any,
                    // One click event on the button per command, no more.
                    Evidence::Page(&|events, total| count(events, "top:click:counter") == total),
                )?,
                None => no_ref()?,
            },
            "warm_fill" => match target("textbox", "Name") {
                Some(target) => {
                    // A different value each time, so a fill that did nothing
                    // cannot hide behind the one before it.
                    let values: Vec<String> = (0..total).map(|index| format!("w{index}")).collect();
                    batch(Some(&token)).run(
                        &|index| Op::Fill {
                            target: &target,
                            value: &values[index],
                        },
                        &ready,
                        &any,
                        Evidence::Page(&|events, total| {
                            in_order(events, total, &|index| format!("top:value:name:w{index}"))
                        }),
                    )?;
                }
                None => no_ref()?,
            },
            "warm_check" => match target("checkbox", "Subscribe") {
                Some(target) => batch(Some(&token)).run(
                    &|_| Op::Check { target: &target },
                    // Clearing the box from script fires no change event, so
                    // every check has real work to do and is seen exactly once.
                    &|_| {
                        let cleared = session
                            .read("(document.getElementById('cb').checked=false,'cleared')")?;
                        Ok(cleared.as_deref() == Some("cleared"))
                    },
                    &any,
                    Evidence::Page(&|events, total| count(events, "top:value:cb:true") == total),
                )?,
                None => no_ref()?,
            },
            "warm_press" => match target("textbox", "Keys") {
                // Focus the field once. The key presses that follow land in it.
                Some(target) if session.run(Op::Click { target: &target })?.ok() => {
                    batch(Some(&token)).run(
                        &|_| Op::Press { key: "a" },
                        &ready,
                        &any,
                        Evidence::Page(&|events, total| count(events, "top:keydown:keys") == total),
                    )?;
                }
                Some(_) => session.inconclusive(case, 0, "the field could not be focused")?,
                None => no_ref()?,
            },
            "warm_goto" => {
                // Each navigation asks the server for a page under its own
                // ID, and the server says whether it saw that request.
                let ids: Vec<String> = (0..total).map(|index| format!("{token}g{index}")).collect();
                let urls: Vec<String> = ids
                    .iter()
                    .map(|id| env.url(&format!("/warm.html?id={id}")))
                    .collect();
                batch(None).run(
                    &|index| Op::Goto { url: &urls[index] },
                    &ready,
                    &any,
                    Evidence::Requests(&|index| env.witness.request(&ids[index]).is_some()),
                )?;
            }
            other => session.inconclusive(other, 0, "no batch is defined for this case")?,
        }
    }
    session.close_as_trial(0)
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
                .map(|slot| {
                    scope.spawn(move || {
                        let index = round * PARALLEL_SESSIONS + slot;
                        let session = env.session(Scenario::Parallel);
                        signup_flow(env, &session, "signup_x4", index)?;
                        session.close_as_trial(index)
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
/// box, and it records the accepted submission. It reports once, as it is
/// left after the last measured command. The flow passes only when that
/// report holds the submission.
fn signup_flow(env: &Env<'_>, session: &Session<'_>, case: &str, index: usize) -> io::Result<()> {
    let token = session.begin();
    let started = Instant::now();
    let url = env.url(&format!("/signup.html?t={token}&d=leave"));
    let mut steps: Vec<Outcome> = vec![session.open(&url, Some(FLOW_LABELS[0]))?];
    let mut page_shows_success = false;
    if steps[0].ok() {
        steps.push(
            session.measure_checked(FLOW_LABELS[1], Op::Snapshot, &|outcome| {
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
                FLOW_LABELS[2],
                Op::Fill {
                    target: &email,
                    value: EMAIL,
                },
            )?);
            steps.push(session.measure(
                FLOW_LABELS[3],
                Op::Fill {
                    target: &password,
                    value: PASSWORD,
                },
            )?);
            steps.push(session.measure(FLOW_LABELS[4], Op::Check { target: &terms })?);
            steps.push(session.measure(FLOW_LABELS[5], Op::Click { target: &submit })?);
            let last = session.measure_checked(FLOW_LABELS[6], Op::Snapshot, &|outcome| {
                outcome.stdout.contains("Welcome, ada")
            })?;
            page_shows_success = last.stdout.contains("Welcome, ada");
            steps.push(last);
        }
    }
    let wall = started.elapsed();
    // The page is left only now, so its report is outside every measurement.
    let submitted = if steps[0].ok() {
        session
            .leave(&token)?
            .map(|events| events.iter().any(|event| event == "top:handler:submit-ok"))
    } else {
        None
    };

    let all_ok = steps.iter().all(Outcome::ok);
    let complete = steps.len() == FLOW_LABELS.len();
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
        None => (Verdict::Inconclusive, vec![], NO_REPORT),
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
        Value::from(steps.iter().map(|step| step.stdout_bytes).sum::<u64>()),
    );
    session.confirm_effects(&FLOW_LABELS, verdict == Verdict::Pass);
    session.finish(case, index, verdict, &critical, reason, observed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(events: &[&str]) -> Vec<String> {
        events.iter().map(|event| (*event).to_owned()).collect()
    }

    #[test]
    fn every_command_must_leave_its_own_mark_in_order() {
        let value = |index: usize| format!("top:value:name:w{index}");
        let all = log(&[
            "top:input:name",
            "top:value:name:w0",
            "top:value:name:w1",
            "top:value:name:w2",
        ]);
        assert!(in_order(&all, 3, &value));
        // Only the first fill worked.
        assert!(!in_order(&log(&["top:value:name:w0"]), 3, &value));
        // Only the last one did.
        assert!(!in_order(&log(&["top:value:name:w2"]), 3, &value));
        // All present, but the page received them in another order.
        let shuffled = log(&[
            "top:value:name:w1",
            "top:value:name:w0",
            "top:value:name:w2",
        ]);
        assert!(!in_order(&shuffled, 3, &value));
        assert!(in_order(&[], 0, &value));
    }

    #[test]
    fn events_are_counted_exactly() {
        let events = log(&["top:click:counter", "top:click:keys", "top:click:counter"]);
        assert_eq!(count(&events, "top:click:counter"), 2);
        assert_eq!(count(&events, "top:click:count"), 0);
    }
}
