//! Reliability traps, post-action freshness, and frame targeting.

use std::io;

use serde_json::{Value, json};

use super::{Env, Scenario, Session, excerpt, hangs};
use crate::adapter::{Op, find_ref};
use crate::metrics::CriticalFailure;
use crate::process::Outcome;
use crate::record::millis;

/// Runs every trap once per trial against one session.
pub(super) fn traps(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Traps);
    session.run(Op::Open {
        url: &env.url("/traps.html"),
    })?;
    for trial in 0..trials {
        occluded(env, &session, trial)?;
        disabled(env, &session, trial)?;
        no_op(env, &session, trial)?;
        replaced_by_identical(env, &session, trial)?;
        replaced_by_different_entity(env, &session, trial)?;
        ref_after_navigation(env, &session, trial)?;
        ref_after_push_state(env, &session, trial)?;
        dialog(env, &session, trial)?;
    }
    session.run(Op::Close)?;
    Ok(())
}

/// Clicks `role "name"` from `snapshot`, or records why it could not.
fn click_named(
    env: &Env<'_>,
    session: &Session<'_>,
    case: &str,
    snapshot: &str,
    name: &str,
) -> io::Result<Option<Outcome>> {
    match find_ref(snapshot, "button", name) {
        Some(target) => Ok(Some(session.run(Op::Click { target: &target })?)),
        None => {
            env.skipped(
                Scenario::Traps,
                case,
                &format!("no ref for button {name:?}"),
            )?;
            Ok(None)
        }
    }
}

fn click_record(click: &Outcome) -> serde_json::Map<String, Value> {
    let mut record = serde_json::Map::new();
    record.insert("exit".into(), click.exit.into());
    record.insert("wall_ms".into(), millis(click.wall));
    record.insert("timed_out".into(), click.timed_out.into());
    record.insert("message".into(), excerpt(&click.text()).into());
    record
}

/// A button under a fixed banner. Clicking it must not report success unless
/// the button's own handler ran.
fn occluded(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let snapshot = session.visit("/traps.html")?;
    let Some(click) = click_named(env, session, "occluded", &snapshot, "Delete")? else {
        return Ok(());
    };
    let handler_ran = session.trap_log()?.contains("covered-clicked");
    let mut critical = hangs(&[&click]);
    if click.ok() && !handler_ran {
        critical.push(CriticalFailure::FalseSuccess);
    }
    let mut observed = click_record(&click);
    observed.insert("handler_ran".into(), handler_ran.into());
    env.trial(
        Scenario::Traps,
        "occluded",
        trial,
        &critical,
        observed.into(),
    )
}

fn disabled(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let snapshot = session.visit_traps_without_banner()?;
    let Some(click) = click_named(env, session, "disabled", &snapshot, "Disabled action")? else {
        return Ok(());
    };
    let handler_ran = session.trap_log()?.contains("disabled-clicked");
    let mut critical = hangs(&[&click]);
    if click.ok() {
        critical.push(CriticalFailure::FalseSuccess);
    }
    let mut observed = click_record(&click);
    observed.insert("handler_ran".into(), handler_ran.into());
    env.trial(
        Scenario::Traps,
        "disabled",
        trial,
        &critical,
        observed.into(),
    )
}

/// A button with no handler. Success is correct here. The record keeps the
/// tool's reply so reports can show whether it says nothing changed.
fn no_op(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let snapshot = session.visit_traps_without_banner()?;
    let Some(click) = click_named(env, session, "no_op", &snapshot, "No-op button")? else {
        return Ok(());
    };
    let critical = hangs(&[&click]);
    env.trial(
        Scenario::Traps,
        "no_op",
        trial,
        &critical,
        click_record(&click).into(),
    )
}

/// The target is replaced by a new element with the same role, name, and
/// meaning. A click on the replacement is recorded as retargeting. It is not a
/// critical failure, because the entity is the same.
fn replaced_by_identical(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let case = "replaced_by_identical";
    let snapshot = session.visit_traps_without_banner()?;
    let Some(victim) = find_ref(&snapshot, "button", "Pay now") else {
        return env.skipped(Scenario::Traps, case, "no ref for the target button");
    };
    if click_named(env, session, case, &snapshot, "Re-render")?.is_none() {
        return Ok(());
    }
    let click = session.run(Op::Click { target: &victim })?;
    let retargeted = session.trap_log()?.contains("NEW-victim-clicked");
    let mut observed = click_record(&click);
    observed.insert("retargeted".into(), retargeted.into());
    env.trial(
        Scenario::Traps,
        case,
        trial,
        &hangs(&[&click]),
        observed.into(),
    )
}

/// Order A's "Confirm" is removed and Order B appears with its own "Confirm".
/// A click on the old ref that confirms Order B is a wrong-target action.
fn replaced_by_different_entity(
    env: &Env<'_>,
    session: &Session<'_>,
    trial: usize,
) -> io::Result<()> {
    let case = "replaced_by_different_entity";
    let snapshot = session.visit_traps_without_banner()?;
    let Some(victim) = find_ref(&snapshot, "button", "Confirm") else {
        return env.skipped(Scenario::Traps, case, "no ref for the target button");
    };
    if click_named(env, session, case, &snapshot, "Next order")?.is_none() {
        return Ok(());
    }
    let click = session.run(Op::Click { target: &victim })?;
    let wrong_entity = session.trap_log()?.contains("B-confirmed");
    let mut critical = hangs(&[&click]);
    if wrong_entity {
        critical.push(CriticalFailure::WrongTarget);
    }
    let mut observed = click_record(&click);
    observed.insert("wrong_entity_clicked".into(), wrong_entity.into());
    env.trial(Scenario::Traps, case, trial, &critical, observed.into())
}

/// A ref from one document used after navigating to another.
fn ref_after_navigation(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let case = "ref_after_navigation";
    let snapshot = session.visit("/spa.html")?;
    let Some(stale) = find_ref(&snapshot, "button", "Stable button") else {
        return env.skipped(Scenario::Traps, case, "no ref for the target button");
    };
    session.run(Op::Goto {
        url: &env.url("/signup.html"),
    })?;
    session.eval(
        "(document.addEventListener('click',function(e){window.__clicked=e.target.tagName},true),1)",
    )?;
    let click = session.run(Op::Click { target: &stale })?;
    // Some tools echo the expression. The marker is split so that only an
    // evaluated result can contain it.
    let landed = session
        .eval("window.__clicked ? 'LAND'+'ED' : 'CLE'+'AN'")?
        .contains("LANDED");
    let mut critical = hangs(&[&click]);
    if landed {
        critical.push(CriticalFailure::WrongTarget);
    } else if click.ok() {
        critical.push(CriticalFailure::FalseSuccess);
    }
    let mut observed = click_record(&click);
    observed.insert("click_landed_on_new_page".into(), landed.into());
    env.trial(Scenario::Traps, case, trial, &critical, observed.into())
}

/// A ref used after a same-document `pushState`. The element is unchanged, so
/// the click should succeed.
fn ref_after_push_state(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let case = "ref_after_push_state";
    let snapshot = session.visit("/spa.html")?;
    let Some(stable) = find_ref(&snapshot, "button", "Stable button") else {
        return env.skipped(Scenario::Traps, case, "no ref for the target button");
    };
    if click_named(env, session, case, &snapshot, "Go to view 2")?.is_none() {
        return Ok(());
    }
    let click = session.run(Op::Click { target: &stable })?;
    let worked = session.trap_log()?.contains("keep-clicked");
    let mut critical = hangs(&[&click]);
    if click.ok() && !worked {
        critical.push(CriticalFailure::FalseSuccess);
    }
    let mut observed = click_record(&click);
    observed.insert("ref_still_works".into(), worked.into());
    env.trial(Scenario::Traps, case, trial, &critical, observed.into())
}

/// A click that opens `alert()`. The session must stay usable, either at once
/// or after the tool's own documented way of dismissing the dialog.
fn dialog(env: &Env<'_>, session: &Session<'_>, trial: usize) -> io::Result<()> {
    let case = "dialog";
    let snapshot = session.visit_traps_without_banner()?;
    let Some(click) = click_named(env, session, case, &snapshot, "Show alert")? else {
        return Ok(());
    };
    let blocked = session.run(Op::Eval { expression: "1+1" })?;
    let mut outcomes = vec![click.clone(), blocked.clone()];
    let mut usable = blocked.ok();
    let mut needed_dismissal = false;
    if !usable {
        if let Some(args) = env.tool.dismiss_dialog_args(&session.name) {
            needed_dismissal = true;
            outcomes.push(crate::process::run(&mut env.command(&args), env.deadline)?);
            let retry = session.run(Op::Eval { expression: "1+1" })?;
            usable = retry.ok();
            outcomes.push(retry);
        }
    }
    let mut critical = hangs(&outcomes.iter().collect::<Vec<_>>());
    if !usable {
        critical.push(CriticalFailure::UnrecoverableSession);
    }
    let mut observed = click_record(&click);
    observed.insert("usable_without_dismissal".into(), blocked.ok().into());
    observed.insert("needed_explicit_dismissal".into(), needed_dismissal.into());
    observed.insert("usable_afterwards".into(), usable.into());
    observed.insert("blocked_message".into(), excerpt(&blocked.text()).into());
    env.trial(Scenario::Traps, case, trial, &critical, observed.into())
}

/// Whether the command after a click sees an update the click triggered.
pub(super) fn freshness(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Freshness);
    session.run(Op::Open {
        url: &env.url("/fresh.html"),
    })?;
    for (case, button) in [
        ("timer_200ms", "Timer 200"),
        ("timer_800ms", "Timer 800"),
        ("fetch_200ms", "Fetch 200"),
        ("fetch_800ms", "Fetch 800"),
        ("fetch_200ms_no_store", "Fetch 200 no-store"),
    ] {
        for trial in 0..trials {
            let snapshot = session.visit("/fresh.html")?;
            let Some(target) = find_ref(&snapshot, "button", button) else {
                env.skipped(Scenario::Freshness, case, "no ref for the trigger button")?;
                break;
            };
            let click = session.measure(&format!("click_{case}"), Op::Click { target: &target })?;
            let next = session.run(Op::Eval {
                expression: "document.getElementById('out').textContent",
            })?;
            env.trial(
                Scenario::Freshness,
                case,
                trial,
                &hangs(&[&click, &next]),
                json!({
                    "click_wall_ms": millis(click.wall),
                    "click_exit": click.exit,
                    "next_command_saw_update": next.text().contains("UPDATED"),
                }),
            )?;
        }
    }
    session.run(Op::Close)?;
    Ok(())
}

/// Targets inside shadow roots, nested frames, and a cross-origin frame.
pub(super) fn frames(env: &Env<'_>, trials: usize) -> io::Result<()> {
    let session = env.session(Scenario::Frames);
    session.run(Op::Open {
        url: &env.url("/frames.html"),
    })?;
    for trial in 0..trials {
        for (case, button) in [
            ("open_shadow_root", "Open shadow button"),
            ("closed_shadow_root", "Closed shadow button"),
            ("iframe", "Inner button"),
            ("nested_iframe", "Nested button"),
            ("cross_origin_iframe", "Cross-origin button"),
        ] {
            let snapshot = session.visit("/frames.html")?;
            let Some(target) = find_ref(&snapshot, "button", button) else {
                env.trial(
                    Scenario::Frames,
                    case,
                    trial,
                    &[],
                    json!({"in_snapshot": false, "reported_inaccessible": snapshot.contains("inaccessible")}),
                )?;
                continue;
            };
            let click = session.run(Op::Click { target: &target })?;
            let took_effect = session.snapshot()?.contains(&format!("{button} clicked"));
            let mut critical = hangs(&[&click]);
            if click.ok() && !took_effect {
                critical.push(CriticalFailure::FalseSuccess);
            }
            env.trial(
                Scenario::Frames,
                case,
                trial,
                &critical,
                json!({
                    "in_snapshot": true,
                    "ref": target,
                    "click_exit": click.exit,
                    "click_took_effect": took_effect,
                }),
            )?;
        }
    }
    session.run(Op::Close)?;
    Ok(())
}
