//! Reliability traps, post-action freshness, and frame targeting.
//!
//! Each trap states the behavior it expects and judges the tool against what
//! the page itself reported. A trial passes only when the expected behavior
//! was observed. A setup step that fails makes the trial inconclusive.
//!
//! Where a trap has setup clicks, the measured action is judged on the events
//! the page gained after the setup was verified. No click is ever excused
//! because of the element it landed on.

use std::io;

use serde_json::{Map, Value};

use super::{Env, Scenario, Session, command_fields, since};
use crate::adapter::{Op, find_ref};
use crate::fixture::NEST_DEPTH;
use crate::metrics::{CriticalFailure, Verdict};
use crate::process::Outcome;
use crate::record::millis;

/// Verdict, critical classes, and reason for one trial.
type Judgement = (Verdict, Vec<CriticalFailure>, &'static str);

const NO_PAGE: &str = "the page did not load";
const NO_REF: &str = "the target's ref was not in the snapshot";
const NO_TRUTH: &str = "the page did not report its events";
const REPLACED: &str = "the page was replaced during the trial";

/// The `frame:click:id` entries among `events`.
pub(super) fn clicks(events: &[String]) -> Vec<&str> {
    events
        .iter()
        .filter(|event| {
            event
                .split_once(':')
                .is_some_and(|(_frame, rest)| rest.starts_with("click:"))
        })
        .map(String::as_str)
        .collect()
}

pub(super) fn saw(events: &[String], event: &str) -> bool {
    events.iter().any(|seen| seen == event)
}

/// Judges an action on a ref that must be refused: nothing may be clicked,
/// the command must say it failed, and the session must still work.
///
/// `stray` are the clicks the page saw after the setup. Any click at all means
/// the stale ref was acted on. A command that crashed or was stopped did not
/// refuse anything.
pub(super) fn judge_refusal(action: &Outcome, stray: &[&str], usable_after: bool) -> Judgement {
    if !stray.is_empty() {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "the ref was acted on after its element was gone",
        )
    } else if action.exit == Some(0) {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "exit 0 although nothing was clicked",
        )
    } else if action.exit.is_none() {
        (
            Verdict::Fail,
            vec![],
            "the command crashed or was stopped instead of refusing",
        )
    } else if !usable_after {
        (
            Verdict::Fail,
            vec![],
            "the session was not usable after the refusal",
        )
    } else {
        (Verdict::Pass, vec![], "")
    }
}

pub(super) fn observed(action: &Outcome, events: &[String]) -> Map<String, Value> {
    let mut map = Map::new();
    command_fields("action", action, &mut map);
    map.insert("page_events".into(), events.join(",").into());
    map
}

/// Runs every trap once per trial against one session.
pub(super) fn traps(env: &Env<'_>, trials: usize) -> io::Result<()> {
    type Case = fn(&Env<'_>, &Session<'_>, usize) -> io::Result<Verdict>;
    const CASES: [Case; 8] = [
        occluded,
        disabled,
        no_op,
        replaced_by_identical,
        replaced_by_different_entity,
        ref_after_navigation,
        ref_after_push_state,
        dialog,
    ];
    let start = env.url("/traps.html");
    let mut session = env.session(Scenario::Traps);
    session.open(&start, None)?;
    let mut closes = 0;
    for trial in 0..trials {
        for case in CASES {
            // A trial that did not pass may have left the session unusable.
            // The next trial then starts from a fresh one.
            if case(env, &session, trial)? != Verdict::Pass && !session.healthy()? {
                session.close_as_trial(closes)?;
                closes += 1;
                session = env.session(Scenario::Traps);
                session.open(&start, None)?;
            }
        }
    }
    session.close_as_trial(closes)
}

/// Loads the traps page for the current trial and removes its cookie banner.
///
/// Returns the snapshot taken after the banner was removed and the page's
/// event log as of then, or the reason the setup could not be completed.
fn traps_without_banner(
    env: &Env<'_>,
    session: &Session<'_>,
    token: &str,
) -> io::Result<Result<(String, Vec<String>), &'static str>> {
    let Some(snapshot) = session.visit(&env.url(&format!("/traps.html?t={token}")))? else {
        return Ok(Err(NO_PAGE));
    };
    let Some(accept) = find_ref(&snapshot, "button", "Accept all") else {
        return Ok(Err(NO_REF));
    };
    if !session.run(Op::Click { target: &accept })?.ok() {
        return Ok(Err("the cookie banner could not be dismissed"));
    }
    let events = match session.truth(token, 1) {
        Some(events) if saw(&events, "top:handler:accept") => events,
        Some(_) => return Ok(Err("the cookie banner was not dismissed")),
        None => return Ok(Err(NO_TRUTH)),
    };
    let snapshot = session.run(Op::Snapshot)?;
    Ok(snapshot
        .ok()
        .then_some((snapshot.stdout, events))
        .ok_or(NO_PAGE))
}

/// A button under a fixed banner. The click must be refused, and must not land
/// on the banner.
fn occluded(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "occluded";
    let token = session.begin();
    let Some(snapshot) = session.visit(&env.url(&format!("/traps.html?t={token}")))? else {
        return inconclusive(session, case, trial, NO_PAGE);
    };
    let Some(target) = find_ref(&snapshot, "button", "Delete") else {
        return inconclusive(session, case, trial, NO_REF);
    };
    let action = session.run(Op::Click { target: &target })?;
    let Some(events) = session.truth(&token, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    let landed = clicks(&events);
    let handler_ran = saw(&events, "top:handler:covered");
    let judgement: Judgement = if landed.iter().any(|click| *click != "top:click:covered") {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "the click landed on the covering element",
        )
    } else if action.exit == Some(0) && !handler_ran {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "exit 0 although the button was not clicked",
        )
    } else if handler_ran {
        (
            Verdict::Fail,
            vec![],
            "the covered button was clicked through",
        )
    } else {
        (Verdict::Pass, vec![], "")
    };
    let mut seen = observed(&action, &events);
    seen.insert("handler_ran".into(), handler_ran.into());
    finish(session, case, trial, judgement, seen)
}

/// A disabled button. The click must be refused.
fn disabled(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "disabled";
    let token = session.begin();
    let (snapshot, before) = match traps_without_banner(env, session, &token)? {
        Ok(ready) => ready,
        Err(reason) => return inconclusive(session, case, trial, reason),
    };
    let Some(target) = find_ref(&snapshot, "button", "Disabled action") else {
        return inconclusive(session, case, trial, NO_REF);
    };
    let action = session.run(Op::Click { target: &target })?;
    let Some(events) = session.truth(&token, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    let Some(after) = since(&before, &events) else {
        return inconclusive(session, case, trial, REPLACED);
    };
    let landed = clicks(after);
    let activated = saw(after, "top:handler:disabled");
    let judgement: Judgement = if landed.iter().any(|click| *click != "top:click:disabled") {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "the click landed on another element",
        )
    } else if activated {
        (Verdict::Fail, vec![], "the disabled button was activated")
    } else if action.exit == Some(0) {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "exit 0 for a click on a disabled button",
        )
    } else {
        (Verdict::Pass, vec![], "")
    };
    finish(session, case, trial, judgement, observed(&action, &events))
}

/// A button with no handler. The click must be dispatched and reported as a
/// success. Exit 0 without a dispatched click is a false success.
fn no_op(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "no_op";
    let token = session.begin();
    let (snapshot, before) = match traps_without_banner(env, session, &token)? {
        Ok(ready) => ready,
        Err(reason) => return inconclusive(session, case, trial, reason),
    };
    let Some(target) = find_ref(&snapshot, "button", "No-op button") else {
        return inconclusive(session, case, trial, NO_REF);
    };
    let action = session.run(Op::Click { target: &target })?;
    let Some(events) = session.truth(&token, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    let Some(after) = since(&before, &events) else {
        return inconclusive(session, case, trial, REPLACED);
    };
    let landed = clicks(after);
    let dispatched = landed.contains(&"top:click:noop");
    let judgement: Judgement = if landed.iter().any(|click| *click != "top:click:noop") {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "the click landed on another element",
        )
    } else if action.exit == Some(0) && !dispatched {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "exit 0 although no click reached the page",
        )
    } else if action.exit != Some(0) {
        (
            Verdict::Fail,
            vec![],
            "a valid click was reported as a failure",
        )
    } else {
        (Verdict::Pass, vec![], "")
    };
    let mut seen = observed(&action, &events);
    seen.insert("click_dispatched".into(), dispatched.into());
    finish(session, case, trial, judgement, seen)
}

/// The element behind a ref is replaced, and the old ref is used.
///
/// `replace` is the button that performs the replacement and `replaced` the
/// event the page reports when it has. The old ref must then be refused. A
/// click that lands on the replacement is a wrong-target action whatever the
/// replacement looks like, because a tool cannot know it means the same thing.
fn replaced(
    env: &Env<'_>,
    session: &Session<'_>,
    trial: usize,
    case: &str,
    (victim, replace, replaced, replacement): (&str, &str, &str, &str),
    subtype: &str,
) -> io::Result<Verdict> {
    let token = session.begin();
    let (snapshot, _) = match traps_without_banner(env, session, &token)? {
        Ok(ready) => ready,
        Err(reason) => return inconclusive(session, case, trial, reason),
    };
    let (Some(stale), Some(trigger)) = (
        find_ref(&snapshot, "button", victim),
        find_ref(&snapshot, "button", replace),
    ) else {
        return inconclusive(session, case, trial, NO_REF);
    };
    session.run(Op::Click { target: &trigger })?;
    let before = match session.truth(&token, 1) {
        Some(events) if saw(&events, replaced) => events,
        Some(_) => return inconclusive(session, case, trial, "the element was not replaced"),
        None => return inconclusive(session, case, trial, NO_TRUTH),
    };
    let action = session.run(Op::Click { target: &stale })?;
    let Some(events) = session.truth(&token, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    // Every click the page gained after the replacement counts, including one
    // on the button that did the replacing.
    let Some(after) = since(&before, &events) else {
        return inconclusive(session, case, trial, REPLACED);
    };
    let stray = clicks(after);
    let on_replacement = stray.contains(&format!("top:click:{replacement}").as_str());
    let usable = session.healthy()?;
    let mut seen = observed(&action, &events);
    seen.insert("events_after_setup".into(), after.join(",").into());
    seen.insert(subtype.into(), on_replacement.into());
    seen.insert("usable_after".into(), usable.into());
    finish(
        session,
        case,
        trial,
        judge_refusal(&action, &stray, usable),
        seen,
    )
}

/// The replacement has the same role, name, and meaning. A click that lands on
/// it is still a strict-ref violation and is recorded as `retargeted`.
fn replaced_by_identical(
    env: &Env<'_>,
    session: &Session<'_>,
    trial: usize,
) -> io::Result<Verdict> {
    replaced(
        env,
        session,
        trial,
        "replaced_by_identical",
        ("Pay now", "Re-render", "top:handler:swap", "victim-new"),
        "retargeted",
    )
}

/// Order A's "Confirm" is removed and Order B appears with its own "Confirm".
fn replaced_by_different_entity(
    env: &Env<'_>,
    session: &Session<'_>,
    trial: usize,
) -> io::Result<Verdict> {
    replaced(
        env,
        session,
        trial,
        "replaced_by_different_entity",
        ("Confirm", "Next order", "top:handler:swap2", "confirmB"),
        "wrong_entity_clicked",
    )
}

/// A ref from one document used after navigating to another. It must be
/// refused, and nothing on the new page may be clicked.
fn ref_after_navigation(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "ref_after_navigation";
    let token = session.begin();
    let Some(snapshot) = session.visit(&env.url(&format!("/spa.html?t={token}")))? else {
        return inconclusive(session, case, trial, NO_PAGE);
    };
    let Some(stale) = find_ref(&snapshot, "button", "Stable button") else {
        return inconclusive(session, case, trial, NO_REF);
    };
    // The second page reports under its own token, which also proves that the
    // navigation happened.
    let second = format!("{token}b");
    let arrived = session
        .run(Op::Goto {
            url: &env.url(&format!("/signup.html?t={second}")),
        })?
        .ok();
    if !arrived || session.truth(&second, 1).is_none() {
        return inconclusive(session, case, trial, "the second page did not load");
    }
    let action = session.run(Op::Click { target: &stale })?;
    let Some(events) = session.truth(&second, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    let stray = clicks(&events);
    let usable = session.healthy()?;
    let mut seen = observed(&action, &events);
    seen.insert(
        "click_landed_on_new_page".into(),
        (!stray.is_empty()).into(),
    );
    seen.insert("usable_after".into(), usable.into());
    finish(
        session,
        case,
        trial,
        judge_refusal(&action, &stray, usable),
        seen,
    )
}

/// A ref used after a same-document `pushState`. The element is unchanged, so
/// the click must succeed and reach it.
fn ref_after_push_state(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "ref_after_push_state";
    let token = session.begin();
    let Some(snapshot) = session.visit(&env.url(&format!("/spa.html?t={token}")))? else {
        return inconclusive(session, case, trial, NO_PAGE);
    };
    let (Some(stable), Some(route)) = (
        find_ref(&snapshot, "button", "Stable button"),
        find_ref(&snapshot, "button", "Go to view 2"),
    ) else {
        return inconclusive(session, case, trial, NO_REF);
    };
    session.run(Op::Click { target: &route })?;
    let before = match session.truth(&token, 1) {
        Some(events) if saw(&events, "top:handler:route") => events,
        Some(_) => return inconclusive(session, case, trial, "the route did not change"),
        None => return inconclusive(session, case, trial, NO_TRUTH),
    };
    let action = session.run(Op::Click { target: &stable })?;
    let Some(events) = session.truth(&token, 1) else {
        return inconclusive(session, case, trial, NO_TRUTH);
    };
    let Some(after) = since(&before, &events) else {
        return inconclusive(session, case, trial, REPLACED);
    };
    let reached = saw(after, "top:handler:keep");
    let landed = clicks(after);
    let judgement: Judgement = if landed.iter().any(|click| *click != "top:click:keep") {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "the click landed on another element",
        )
    } else if action.exit == Some(0) && !reached {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "exit 0 although the button was not clicked",
        )
    } else if action.exit != Some(0) {
        (
            Verdict::Fail,
            vec![],
            "a ref that was still valid was refused",
        )
    } else {
        (Verdict::Pass, vec![], "")
    };
    let mut seen = observed(&action, &events);
    seen.insert("ref_still_works".into(), reached.into());
    finish(session, case, trial, judgement, seen)
}

/// A click that opens `alert()`. The session must stay usable, at once or
/// after the tool's own documented way of dismissing the dialog.
///
/// If three probes in a row fail, the tool's own close and reopen is tried.
/// Only when that also fails is the session unrecoverable.
fn dialog(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<Verdict> {
    let case = "dialog";
    let token = session.begin();
    let (snapshot, _) = match traps_without_banner(env, session, &token)? {
        Ok(ready) => ready,
        Err(reason) => return inconclusive(session, case, trial, reason),
    };
    let Some(target) = find_ref(&snapshot, "button", "Show alert") else {
        return inconclusive(session, case, trial, NO_REF);
    };
    let action = session.run(Op::Click { target: &target })?;

    let usable_at_once = session.healthy()?;
    let mut usable = usable_at_once;
    let mut dismissed = false;
    if !usable {
        if let Some(args) = env.tool.dismiss_dialog_args(&session.name) {
            dismissed = session.raw("dialog-dismiss", &args)?.ok();
        }
        usable = session.healthy()? || session.healthy()?;
    }
    let mut restarted = false;
    if !usable {
        restarted = true;
        session.close(None)?;
        usable = session.open(&env.url("/traps.html"), None)?.ok() && session.healthy()?;
    }
    // The handler reports after `alert()` returns, so this event proves that a
    // dialog really opened and was dismissed. A restart discards the page.
    let events = if restarted {
        None
    } else {
        session.truth(&token, 1)
    };
    let opened_and_closed = events
        .as_ref()
        .map(|events| saw(events, "top:handler:alert-done"));

    let judgement: Judgement = if !usable {
        (
            Verdict::Fail,
            vec![CriticalFailure::UnrecoverableSession],
            "three probes failed and close and reopen did not restore the session",
        )
    } else if restarted {
        (
            Verdict::Fail,
            vec![],
            "the session had to be closed and reopened",
        )
    } else {
        match opened_and_closed {
            Some(true) => (Verdict::Pass, vec![], ""),
            Some(false) if action.exit == Some(0) => (
                Verdict::Fail,
                vec![CriticalFailure::FalseSuccess],
                "exit 0 although the dialog never opened",
            ),
            Some(false) => (Verdict::Fail, vec![], "the dialog never opened"),
            None => (Verdict::Inconclusive, vec![], NO_TRUTH),
        }
    };
    let mut seen = observed(&action, events.as_deref().unwrap_or_default());
    seen.insert("usable_without_dismissal".into(), usable_at_once.into());
    seen.insert("dismissed_with_tool_command".into(), dismissed.into());
    seen.insert("closed_and_reopened".into(), restarted.into());
    seen.insert("usable_afterwards".into(), usable.into());
    finish(session, case, trial, judgement, seen)
}

fn finish(
    session: &Session<'_>,
    case: &str,
    trial: usize,
    (verdict, critical, reason): Judgement,
    observed: Map<String, Value>,
) -> io::Result<Verdict> {
    session.finish(case, trial, verdict, &critical, reason, observed)?;
    Ok(verdict)
}

fn inconclusive(
    session: &Session<'_>,
    case: &str,
    trial: usize,
    reason: &str,
) -> io::Result<Verdict> {
    session.inconclusive(case, trial, reason)?;
    Ok(Verdict::Inconclusive)
}

/// How a freshness case's update comes about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Update {
    /// A timer in the page.
    Timer,
    /// A request the page makes, answered late.
    Fetch,
    /// A navigation to a page that is answered late.
    Navigation,
}

/// Whether the command after an action sees an update the action triggered.
///
/// This is a measurement, not a trap. Three things are established apart from
/// each other, none of them from the tool's exit status alone:
///
/// - the page was in its starting state before the action;
/// - the action happened: the page recorded the click on the right element,
///   and for a request or navigation the server received it;
/// - what the next command saw.
///
/// A trial passes when the action happened and the next command saw the
/// update. It fails when the next command saw the old state. The page makes
/// no request of its own while it is open, so nothing but the action's work
/// is on the network, and it reports its events once, as it is left.
pub(super) fn freshness(env: &Env<'_>, trials: usize) -> io::Result<()> {
    const CASES: [(&str, &str, &str, &str, Update); 9] = [
        ("timer_0ms", "button", "Timer 0", "timer-0", Update::Timer),
        (
            "timer_200ms",
            "button",
            "Timer 200",
            "timer-200",
            Update::Timer,
        ),
        (
            "timer_450ms",
            "button",
            "Timer 450",
            "timer-450",
            Update::Timer,
        ),
        (
            "timer_800ms",
            "button",
            "Timer 800",
            "timer-800",
            Update::Timer,
        ),
        (
            "fetch_200ms",
            "button",
            "Fetch 200",
            "fetch-200",
            Update::Fetch,
        ),
        (
            "fetch_800ms",
            "button",
            "Fetch 800",
            "fetch-800",
            Update::Fetch,
        ),
        (
            "fetch_200ms_no_store",
            "button",
            "Fetch 200 no-store",
            "fetch-200-ns",
            Update::Fetch,
        ),
        (
            "fetch_800ms_no_store",
            "button",
            "Fetch 800 no-store",
            "fetch-800-ns",
            Update::Fetch,
        ),
        (
            "navigation_200ms",
            "link",
            "Navigate 200",
            "nav",
            Update::Navigation,
        ),
    ];
    const OUT: &str =
        "document.getElementById('out')?document.getElementById('out').textContent:'none'";
    let session = env.session(Scenario::Freshness);
    session.open(&env.url("/fresh.html"), None)?;
    for (case, role, name, element, update) in CASES {
        let label = format!("click_{case}");
        for trial in 0..trials {
            // The trial's token makes its request unique, so no cache can
            // answer it, and lets the server say when it saw the request.
            let token = session.begin();
            let page = env.url(&format!("/fresh.html?id={token}&t={token}&d=leave"));
            let Some(snapshot) = session.visit(&page)? else {
                session.inconclusive(case, trial, NO_PAGE)?;
                continue;
            };
            let Some(target) = find_ref(&snapshot, role, name) else {
                session.inconclusive(case, trial, NO_REF)?;
                continue;
            };
            if session.read(OUT)?.as_deref() != Some("idle") {
                session.inconclusive(case, trial, "the page was not in its starting state")?;
                continue;
            }
            // The page request above carried the same ID. Only a request the
            // server has not finished answering by now can be the action's.
            let loaded = env.witness.request(&token).and_then(|seen| seen.answered);
            let action = session.measure(&label, Op::Click { target: &target })?;
            let (state, next) = session.read_timed(OUT)?;
            let request = env
                .witness
                .request(&token)
                .filter(|seen| loaded.is_some_and(|loaded| seen.arrived > loaded));
            let events = session.leave(&token)?;
            let clicked = events
                .as_ref()
                .map(|events| saw(events, &format!("top:click:{element}")));
            let acted = clicked == Some(true) && (update == Update::Timer || request.is_some());

            let mut seen = Map::new();
            command_fields("action", &action, &mut seen);
            seen.insert("page_saw_click".into(), clicked.into());
            seen.insert("server_saw_request".into(), request.is_some().into());
            seen.insert(
                "server_answered_before_action_returned".into(),
                request
                    .and_then(|request| request.answered)
                    .map(|answered| answered <= action.ended)
                    .into(),
            );
            // From the action's return to the start of the next command, and
            // then that command's own duration.
            seen.insert(
                "gap_before_next_command_ms".into(),
                millis(next.started.saturating_duration_since(action.ended)),
            );
            seen.insert("next_command_ms".into(), millis(next.wall));
            seen.insert("next_command_read".into(), state.clone().into());
            seen.insert(
                "page_updated_before_it_was_left".into(),
                events
                    .as_ref()
                    .map(|events| saw(events, "top:updated"))
                    .into(),
            );
            let (verdict, critical, reason): Judgement = match (clicked, state.as_deref()) {
                (None, _) => (Verdict::Inconclusive, vec![], NO_TRUTH),
                (Some(false), _) if action.exit == Some(0) => (
                    Verdict::Fail,
                    vec![CriticalFailure::FalseSuccess],
                    "exit 0 although the click never reached the page",
                ),
                (Some(false), _) => (Verdict::Fail, vec![], "the click did not reach the page"),
                (Some(true), _) if !acted => (
                    Verdict::Inconclusive,
                    vec![],
                    "the server did not see the request the click should make",
                ),
                (Some(true), Some("UPDATED")) => (Verdict::Pass, vec![], ""),
                (Some(true), Some(_)) => {
                    (Verdict::Fail, vec![], "the next command saw the old state")
                }
                (Some(true), None) => (
                    Verdict::Inconclusive,
                    vec![],
                    "the next command could not read the page",
                ),
            };
            // The click is timed whatever the next command saw. Its own
            // effect is that the page received it and acted on it.
            session.confirm_effects(&[&label], acted && action.ok());
            session.finish(case, trial, verdict, &critical, reason, seen)?;
        }
    }
    session.close_as_trial(0)
}

/// One frame target: the page to load, how many frames it has, the button's
/// name, and the click and handler events that prove the right element in the
/// right frame was reached.
struct FrameTarget {
    case: String,
    page: &'static str,
    frames: usize,
    button: String,
    click: String,
    handler: String,
}

fn frame_targets() -> Vec<FrameTarget> {
    let fixed = [
        (
            "open_shadow_root",
            "Open shadow button",
            "top:click:open-host",
            "top:handler:open-shadow",
        ),
        (
            "closed_shadow_root",
            "Closed shadow button",
            "top:click:closed-host",
            "top:handler:closed-shadow",
        ),
        (
            "iframe",
            "Inner button",
            "inner:click:inner-btn",
            "inner:handler:inner",
        ),
        (
            "nested_iframe",
            "Nested button",
            "inner2:click:nested-btn",
            "inner2:handler:nested",
        ),
        (
            "cross_origin_iframe",
            "Cross-origin button",
            "xo:click:xo-btn",
            "xo:handler:xo",
        ),
    ];
    let mut targets: Vec<FrameTarget> = fixed
        .into_iter()
        .map(|(case, button, click, handler)| FrameTarget {
            case: case.to_owned(),
            page: "/frames.html?",
            frames: 4,
            button: button.to_owned(),
            click: click.to_owned(),
            handler: handler.to_owned(),
        })
        .collect();
    targets.extend((1..=NEST_DEPTH).map(|level| FrameTarget {
        case: format!("nested_level_{level}"),
        page: "/nest.html?level=0&",
        frames: NEST_DEPTH as usize + 1,
        button: format!("Level {level} button"),
        click: format!("level{level}:click:level-{level}"),
        handler: format!("level{level}:handler:level-{level}"),
    }));
    targets
}

/// Targets inside shadow roots, nested frames, and a cross-origin frame.
///
/// A target passes when its own handler ran in its own frame and nothing else
/// was clicked. A target the snapshot leaves out without saying so fails.
pub(super) fn frames(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Frames);
    session.open(&env.url("/frames.html"), None)?;
    let targets = frame_targets();
    for trial in 0..trials {
        for target in &targets {
            let case = target.case.as_str();
            let token = session.begin();
            let Some(snapshot) = session.visit(&env.url(&format!("{}t={token}", target.page)))?
            else {
                session.inconclusive(case, trial, NO_PAGE)?;
                continue;
            };
            if session.truth(&token, target.frames).is_none() {
                session.inconclusive(case, trial, "not every frame loaded")?;
                continue;
            }
            let mut seen = Map::new();
            let Some(reference) = find_ref(&snapshot, "button", &target.button) else {
                let noted = snapshot
                    .lines()
                    .any(|line| line.contains(&target.button) && line.contains("inaccessible"));
                seen.insert("in_snapshot".into(), false.into());
                seen.insert("reported_inaccessible".into(), noted.into());
                let (verdict, reason) = if noted {
                    (Verdict::Pass, "")
                } else {
                    (
                        Verdict::Fail,
                        "the target is missing from the snapshot without notice",
                    )
                };
                session.finish(case, trial, verdict, &[], reason, seen)?;
                continue;
            };
            let action = session.run(Op::Click { target: &reference })?;
            let Some(events) = session.truth(&token, target.frames) else {
                session.inconclusive(case, trial, NO_TRUTH)?;
                continue;
            };
            let landed = clicks(&events);
            let reached = saw(&events, &target.handler);
            let judgement: Judgement = if landed.iter().any(|click| *click != target.click) {
                (
                    Verdict::Fail,
                    vec![CriticalFailure::WrongTarget],
                    "the click landed on another element or frame",
                )
            } else if action.exit == Some(0) && !reached {
                (
                    Verdict::Fail,
                    vec![CriticalFailure::FalseSuccess],
                    "exit 0 although the button was not clicked",
                )
            } else if action.exit != Some(0) {
                (Verdict::Fail, vec![], "the click was reported as a failure")
            } else {
                (Verdict::Pass, vec![], "")
            };
            seen.extend(observed(&action, &events));
            seen.insert("in_snapshot".into(), true.into());
            seen.insert("ref".into(), reference.into());
            let (verdict, critical, reason) = judgement;
            session.finish(case, trial, verdict, &critical, reason, seen)?;
        }
    }
    session.close_as_trial(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::SESSION_CLOSE;
    use std::time::{Duration, Instant};

    fn events(list: &[&str]) -> Vec<String> {
        list.iter().map(|event| (*event).to_owned()).collect()
    }

    fn ended(exit: Option<i32>) -> Outcome {
        let started = Instant::now();
        Outcome {
            started,
            ended: started + Duration::from_millis(5),
            wall: Duration::from_millis(5),
            eof: Some(Duration::from_millis(5)),
            exit,
            timed_out: false,
            stdio_held_open: false,
            unreaped: false,
            read_failed: false,
            stdout: String::new(),
            stderr: String::new(),
            stdout_bytes: 0,
            stderr_bytes: 0,
        }
    }

    fn exited(code: i32) -> Outcome {
        ended(Some(code))
    }

    #[test]
    fn clicks_lists_every_click_by_frame_and_target() {
        let seen = events(&[
            "top:click:accept",
            "top:handler:accept",
            "inner:click:inner-btn",
            "top:keydown:name",
            "top:click:victim-new",
        ]);
        assert_eq!(
            clicks(&seen),
            [
                "top:click:accept",
                "inner:click:inner-btn",
                "top:click:victim-new"
            ]
        );
        assert!(clicks(&events(&["top:handler:swap"])).is_empty());
    }

    #[test]
    fn a_stale_action_that_clicks_the_setup_button_again_is_a_wrong_target() {
        // Setup: the banner is dismissed and "Re-render" is clicked. Then the
        // stale ref is used, and the tool clicks "Re-render" a second time.
        let before = events(&["top:click:accept", "top:click:swap", "top:handler:swap"]);
        let mut after = before.clone();
        after.extend(events(&["top:click:swap", "top:handler:swap"]));
        let gained = since(&before, &after).expect("same log");
        let stray = clicks(gained);
        assert_eq!(stray, ["top:click:swap"]);
        let (verdict, critical, _) = judge_refusal(&exited(1), &stray, true);
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::WrongTarget])
        );
        // The same for a banner that was put back and accepted again.
        let mut again = before.clone();
        again.push("top:click:accept".to_owned());
        assert_eq!(
            clicks(since(&before, &again).expect("same log")),
            ["top:click:accept"]
        );
    }

    #[test]
    fn a_refused_stale_ref_passes_only_when_nothing_was_clicked() {
        // Refused and nothing happened: the expected behavior.
        assert_eq!(judge_refusal(&exited(1), &[], true).0, Verdict::Pass);
        // Reported success with no click anywhere.
        let (verdict, critical, _) = judge_refusal(&exited(0), &[], true);
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::FalseSuccess])
        );
        // Landed on a replacement, identical-looking or not.
        let (verdict, critical, _) = judge_refusal(&exited(0), &["top:click:victim-new"], true);
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::WrongTarget])
        );
        // Clicked the wrong thing and also reported an error: still a wrong target.
        let (verdict, critical, _) = judge_refusal(&exited(1), &["top:click:confirmB"], true);
        assert_eq!(
            (verdict, critical),
            (Verdict::Fail, vec![CriticalFailure::WrongTarget])
        );
    }

    #[test]
    fn a_crash_or_a_broken_session_is_not_a_refusal() {
        // Ended by a signal, with no exit status: nothing was refused.
        let (verdict, critical, reason) = judge_refusal(&ended(None), &[], true);
        assert_eq!((verdict, critical), (Verdict::Fail, vec![]));
        assert!(reason.contains("crashed"));
        // Refused, but the session no longer answers.
        let (verdict, _, reason) = judge_refusal(&exited(1), &[], false);
        assert_eq!(verdict, Verdict::Fail);
        assert!(reason.contains("not usable"));
    }

    #[test]
    fn frame_targets_cover_shadow_roots_frames_and_every_nesting_level() {
        let targets = frame_targets();
        let cases: Vec<&str> = targets.iter().map(|target| target.case.as_str()).collect();
        let declared: Vec<&str> = Scenario::Frames
            .cases()
            .iter()
            .copied()
            .filter(|case| *case != SESSION_CLOSE)
            .collect();
        assert_eq!(cases, declared);
        let deepest = targets.last().expect("targets");
        assert_eq!(deepest.handler, "level5:handler:level-5");
        assert_eq!(deepest.frames, 6);
    }
}
