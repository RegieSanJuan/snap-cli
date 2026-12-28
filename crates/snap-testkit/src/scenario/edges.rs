//! Reliability cases with a fresh control session per round.
use super::traps::{clicks, judge_refusal, observed, saw};
use super::{Env, SESSION_CLOSE, Scenario, Session, TRUTH_WAIT, command_fields, since};
use crate::adapter::Op;
use crate::adapter::find_ref;
use crate::fixture::Request;
use crate::metrics::{CriticalFailure, Verdict};
use crate::process::{self, STDIO_GRACE};
use crate::record::millis;
use serde_json::Map;
use std::{
    io, thread,
    time::{Duration, Instant},
};

pub(super) fn run(scenario: Scenario, env: &Env<'_>, trials: usize) -> io::Result<()> {
    for index in 0..trials {
        let s = env.session(scenario);
        let control = env.token();
        let ready = s.open(&page(env, &control), None)?.ok() && loaded(&s, &control);
        for &case in scenario.cases().iter().filter(|c| **c != SESSION_CLOSE) {
            let token = s.begin();
            if !ready {
                s.inconclusive(case, index, "control page not witnessed")?;
                continue;
            }
            match scenario {
                Scenario::Bfcache => restore(&s, case, index, &token)?,
                Scenario::Late => late(&s, case, index, &token)?,
                Scenario::Navigation => navigate(&s, case, index, &token)?,
                Scenario::ClientKill => interrupt(&s, case, index, &token)?,
                Scenario::LongSession => long_name(&s, case, index, &token, &control)?,
                _ => unreachable!(),
            }
        }
        s.close_as_trial(index)?;
    }
    Ok(())
}

fn page(env: &Env<'_>, token: &str) -> String {
    env.url(&format!("/edges.html?t={token}"))
}

fn loaded(s: &Session<'_>, token: &str) -> bool {
    s.truth(token, 1)
        .is_some_and(|events| saw(&events, "top:ready"))
}

fn visit(s: &Session<'_>, token: &str) -> io::Result<bool> {
    Ok(s.run(Op::Goto {
        url: &page(s.env, token),
    })?
    .ok()
        && loaded(s, token))
}

fn restore(s: &Session<'_>, case: &str, index: usize, token: &str) -> io::Result<()> {
    let forward = case == "forward_restore";
    let other = s.env.token();
    if forward && !visit(s, &other)? {
        return s.inconclusive(case, index, "history predecessor not witnessed");
    }
    let url = format!("{}&d=restore", page(s.env, token));
    let Some(target) = s
        .visit(&url)?
        .and_then(|snapshot| find_ref(&snapshot, "button", "Approve"))
    else {
        return s.inconclusive(case, index, "no ref before traversal");
    };
    // Schedule traversal outside the evaluating command's execution context.
    let back = Op::Eval {
        expression: "setTimeout(() => history.back(), 0)",
    };
    let traversed = if forward {
        s.run(back)?.ok()
            && loaded(s, &other)
            && s.run(Op::Eval {
                expression: "setTimeout(() => history.forward(), 0)",
            })?
            .ok()
    } else {
        visit(s, &other)? && s.run(back)?.ok()
    };
    let Some(before) = s
        .truth(token, 1)
        .filter(|log| traversed && saw(log, "top:restored"))
    else {
        return s.inconclusive(case, index, "no persisted pageshow with replacement");
    };
    let action = s.run(Op::Click { target: &target })?;
    let Some(after) = s.truth(token, 1) else {
        return s.inconclusive(case, index, "no post-click log");
    };
    let Some(delta) = since(&before, &after) else {
        return s.inconclusive(case, index, "document changed");
    };
    let landed = clicks(delta);
    let usable = s.healthy()?;
    let (v, c, r) = judge_refusal(&action, &landed, usable);
    let mut seen = observed(&action, &after);
    seen.insert("usable_after".into(), usable.into());
    seen.insert("events_after_setup".into(), delta.join(",").into());
    seen.insert(
        "retargeted".into(),
        landed.contains(&"top:click:replacement").into(),
    );
    s.finish(case, index, v, &c, r, seen)
}

fn late(s: &Session<'_>, case: &str, index: usize, token: &str) -> io::Result<()> {
    if !visit(s, token)?
        || !s
            .run(Op::Eval {
                expression: "armLate()",
            })?
            .ok()
    {
        return s.inconclusive(case, index, "could not start timer");
    }
    let action = s.run(Op::ClickSelector { selector: "#late" })?;
    // Even an immediate refusal is judgeable once the fixture proves arrival.
    let end = Instant::now() + TRUTH_WAIT;
    while s.env.witness.request(token).is_none() && Instant::now() < end {
        thread::sleep(Duration::from_millis(20));
    }
    let Some(mark) = s
        .env
        .witness
        .request(token)
        .filter(|r| r.arrived > action.started)
    else {
        return s.inconclusive(case, index, "arrival after command start not proven");
    };
    let Some(events) = s.truth(token, 1).filter(|e| {
        e.starts_with(&[
            "top:ready".into(),
            "top:armed".into(),
            "top:inserted".into(),
        ])
    }) else {
        return s.inconclusive(case, index, "insertion not witnessed");
    };
    let landed = clicks(&events);
    let hit = landed == ["top:click:late"] && saw(&events, "top:handler:late");
    let (v, c, r) = if landed.iter().any(|e| *e != "top:click:late") {
        (
            Verdict::Fail,
            vec![CriticalFailure::WrongTarget],
            "clicked another element",
        )
    } else if action.ok() && hit && mark.arrived <= action.ended {
        (Verdict::Pass, vec![], "")
    } else if action.exit == Some(0) && !hit {
        (
            Verdict::Fail,
            vec![CriticalFailure::FalseSuccess],
            "no single verified click",
        )
    } else {
        (
            Verdict::Fail,
            vec![],
            "did not wait for and click the target",
        )
    };
    let mut seen = observed(&action, &events);
    seen.insert("arrival_ms".into(), millis(mark.arrived - action.started));
    s.finish(case, index, v, &c, r, seen)
}

fn navigate(s: &Session<'_>, case: &str, index: usize, token: &str) -> io::Result<()> {
    let slow = case == "slow_navigation";
    let path = if slow {
        "/slow?ms=1200"
    } else {
        "/refuse?redirect=1"
    };
    let url = s.env.url(&format!("{path}&id={token}&t={token}"));
    let action = s.run(Op::Goto { url: &url })?;
    let Some(req) = s.env.witness.request(token) else {
        return s.inconclusive(case, index, "request not witnessed");
    };
    let Some(answer) = req.answered.filter(|at| {
        req.arrived >= action.started
            && (!slow || at.duration_since(req.arrived) >= Duration::from_millis(1200))
    }) else {
        return s.inconclusive(case, index, "response timing not witnessed");
    };
    let mut seen = Map::new();
    command_fields("goto", &action, &mut seen);
    seen.insert("response_ms".into(), millis(answer - req.arrived));
    let (v, c, r) = if slow {
        let Some(events) = s.truth(token, 1).filter(|e| saw(e, "top:loaded:slow")) else {
            return s.inconclusive(case, index, "slow document not witnessed");
        };
        seen.insert("page_events".into(), events.into());
        if action.ok() && answer <= action.ended {
            (Verdict::Pass, vec![], "")
        } else if action.exit == Some(0) && answer > action.ended {
            (
                Verdict::Fail,
                vec![CriticalFailure::FalseSuccess],
                "returned before response",
            )
        } else {
            (Verdict::Fail, vec![], "slow navigation failed")
        }
    } else {
        let recovered = visit(s, &s.env.token())?;
        seen.insert("recovered".into(), recovered.into());
        if action.exit == Some(0) {
            (
                Verdict::Fail,
                vec![CriticalFailure::FalseSuccess],
                "reported success on refused connection",
            )
        } else if !recovered {
            return s.inconclusive(case, index, "no witnessed recovery after refusal");
        } else if action.exit.is_none() || answer > action.ended {
            (Verdict::Fail, vec![], "no normal refusal")
        } else {
            (Verdict::Pass, vec![], "")
        }
    };
    s.finish(case, index, v, &c, r, seen)
}

fn interrupted_request(
    request: Option<Request>,
    killed: bool,
    started: Instant,
    ended: Instant,
) -> Option<Request> {
    request.filter(|r| {
        killed && (started..=ended).contains(&r.arrived) && r.answered.is_none_or(|at| at > ended)
    })
}

fn interrupt(s: &Session<'_>, case: &str, index: usize, token: &str) -> io::Result<()> {
    let Some(daemon) = s.state.borrow().daemon.clone() else {
        return s.inconclusive(case, index, "no verified daemon");
    };
    let url = s.env.url(&format!("/slow?ms=3000&id={token}"));
    let op = Op::Goto { url: &url };
    let args = s.env.tool.args(&s.name, &op);
    let pending = || {
        s.env
            .witness
            .request(token)
            .is_some_and(|r| r.answered.is_none())
    };
    let (out, killed) = process::run_interruptible(
        &mut s.env.command(&args),
        s.env.ceiling,
        STDIO_GRACE,
        s.env.permit.as_ref(),
        &pending,
    )?;
    let action = s.write_command(
        op.name(),
        s.env.tool.stated_timeout(&op),
        None,
        false,
        None,
        out,
    )?;
    let Some(request) = interrupted_request(
        s.env.witness.request(token),
        killed,
        action.started,
        action.ended,
    ) else {
        return s.inconclusive(case, index, "client kill during request not confirmed");
    };
    let recovered = visit(s, &s.env.token())?;
    let Some(alive) = s.alive() else {
        return s.inconclusive(case, index, "process evidence unavailable");
    };
    let same = alive.contains(&daemon);
    let mut seen = Map::new();
    seen.insert("client_killed".into(), true.into());
    seen.insert(
        "request_ms".into(),
        millis(request.arrived - action.started),
    );
    seen.insert("same_daemon".into(), same.into());
    seen.insert("recovered".into(), recovered.into());
    let (v, r) = if !same {
        (Verdict::Fail, "daemon lost with client")
    } else if !recovered {
        (Verdict::Inconclusive, "recovery not witnessed")
    } else {
        (Verdict::Pass, "")
    };
    s.finish(case, index, v, &[], r, seen)
}

fn long_name(
    s: &Session<'_>,
    case: &str,
    index: usize,
    token: &str,
    control: &str,
) -> io::Result<()> {
    let mut long = s.env.session(s.scenario);
    long.name
        .push_str(&"x".repeat(300usize.saturating_sub(long.name.len())));
    let before = s.sample();
    long.state.borrow_mut().trial = Some(token.to_owned());
    let url = format!("{}&id={token}", page(s.env, token));
    let action = long.open(&url, None)?;
    let accepted = action.ok() && loaded(&long, token);
    let closed = long.close(None)?;
    let reached = s.env.witness.request(token).is_some();
    let mut seen = closed.observed();
    command_fields("open", &action, &mut seen);
    seen.insert("name_bytes".into(), long.name.len().into());
    seen.insert("requested".into(), reached.into());
    let isolated = loaded(s, control) && s.healthy()?;
    seen.insert("control_intact".into(), isolated.into());
    let (v, c, r) = if closed.proven && !closed.clean() {
        closed.judge()
    } else if !isolated {
        (
            Verdict::Inconclusive,
            vec![],
            "control session not witnessed",
        )
    } else if accepted && reached {
        closed.judge()
    } else if action.exit == Some(0) {
        (
            Verdict::Inconclusive,
            vec![],
            "accepted session not witnessed",
        )
    } else if reached || action.exit.is_none() {
        (Verdict::Fail, vec![], "opened despite rejection or crashed")
    } else if !action.read_failed
        && s.sample().zip(before).is_some_and(|(table, before)| {
            let known = s.browser_identities();
            s.ownership_proven()
                && !table.new_matching(&before, |info| {
                    s.env.tool.is_daemon_command(&long.name, &info.command)
                })
                && table
                    .using_profiles_inside(&s.env.dirs.root)
                    .iter()
                    .all(|pid| table.identity(*pid).is_some_and(|id| known.contains(&id)))
        })
    {
        (Verdict::Pass, vec![], "clean refusal")
    } else {
        (
            Verdict::Inconclusive,
            vec![],
            "cannot exclude leftover profile",
        )
    };
    if let Some(forced) = long.settle() {
        seen.insert("force_killed".into(), forced.signalled.into());
        seen.insert("force_kill_confirmed".into(), forced.confirmed().into());
    }
    long.state
        .borrow_mut()
        .hangs
        .append(&mut s.state.borrow_mut().hangs);
    long.finish(case, index, v, &c, r, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_kill_during_the_observed_request_counts() {
        let start = Instant::now();
        let arrived = start + Duration::from_millis(20);
        let end = arrived + Duration::from_millis(20);
        let pending = Some(Request {
            arrived,
            answered: None,
        });
        assert_eq!(interrupted_request(pending, true, start, end), pending);
        assert_eq!(interrupted_request(None, true, start, end), None);
        assert_eq!(interrupted_request(pending, false, start, end), None);
        assert_eq!(interrupted_request(pending, true, end, end), None);
        assert_eq!(interrupted_request(pending, true, start, start), None);
        assert_eq!(
            interrupted_request(
                Some(Request {
                    arrived,
                    answered: Some(end)
                }),
                true,
                start,
                end
            ),
            None
        );
    }
}
