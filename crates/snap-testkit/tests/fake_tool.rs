//! Drives the scenario layer end to end against a scripted stand-in tool and
//! a stand-in witness, so verdict logic is covered without a browser.
//!
//! The stand-in can misbehave on purpose. Most tests here pin a case in which
//! a tool reports success, or the harness lacks evidence, and check that the
//! result is not recorded as clean.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use snap_testkit::adapter::{ArmDirs, Op, ToolAdapter};
use snap_testkit::fixture::{SlowRequest, Witness};
use snap_testkit::process::Outcome;
use snap_testkit::record::{Recorder, Records};
use snap_testkit::report::Report;
use snap_testkit::scenario::{Env, Scenario};

/// A shell script that plays a browser CLI. Page state lives in files, and the
/// events a real page would report to the witness are appended to
/// `<token>.events`. `FAKE_MODE` selects a misbehavior.
const SCRIPT: &str = r#"#!/bin/sh
session="$1"; op="$2"; s="$FAKE_STATE/$session"; mode="${FAKE_MODE:-honest}"
token_of() { echo "$1" | sed -n 's/.*[?&]t=\([A-Za-z0-9]*\).*/\1/p'; }
ev() { [ "$mode" = "silent_page" ] || echo "top:$1" >> "$FAKE_STATE/$(cat "$s/token").events"; }
load() {
  mkdir -p "$s"; rm -f "$s"/page.*; echo "$1" > "$s/url"; t=$(token_of "$1"); echo "$t" > "$s/token"
  if [ -n "$t" ] && [ "$mode" != "silent_page" ]; then : > "$FAKE_STATE/$t.events"; fi
}
case "$op" in
  --version) echo "fake-tool 1.0" ;;
  open|goto)
    load "$3"
    case "$mode" in daemon_*)
      if [ ! -f "$s/daemon.pid" ]; then
        sh "$FAKE_STATE/daemon.sh" "$session" "$mode" "$TMPDIR" "$FAKE_STATE" >/dev/null 2>&1 </dev/null &
        echo $! > "$s/daemon.pid"
      fi ;;
    esac
    echo "opened" ;;
  snapshot)
    if [ "$mode" = "hang" ]; then sleep 30; fi
    if [ "$mode" = "slow" ]; then sleep 3; fi
    case "$(cat "$s/url")" in
      *signup*)
        if [ -f "$s/page.submitted" ] || { [ "$mode" = "fabricate" ] && [ -f "$s/page.clicked" ]; }; then
          echo '- heading "Welcome, ada!" [level=1, ref=e9]'
        else
          echo '- textbox "Email" [required, ref=e1]'; echo '- textbox "Password" [required, ref=e2]'
          echo '- checkbox "I accept the terms" [ref=e3]'; echo '- button "Create account" [ref=e4]'
        fi ;;
      *traps*)
        [ -f "$s/page.accepted" ] || echo '- button "Accept all" [ref=e1]'
        echo '- button "Delete" [ref=e2]'; echo '- button "Disabled action" [disabled, ref=e3]'
        echo '- button "No-op button" [ref=e4]'; echo '- button "Re-render" [ref=e5]'
        echo '- button "Pay now" [ref=e6]'; echo '- button "Show alert" [ref=e7]'
        echo '- button "Confirm" [ref=e8]'; echo '- button "Next order" [ref=e9]' ;;
      *) echo '- heading "Other page" [ref=e1]' ;;
    esac ;;
  fill)
    if [ "$mode" = "hold_pipes" ]; then sleep 4 & fi
    if [ "$mode" != "lying_fill" ] && [ "$mode" != "fabricate" ]; then echo "$4" > "$s/page.field.$3"; fi
    echo done ;;
  check) : > "$s/page.checked"; echo done ;;
  click)
    case "$(cat "$s/url")" in
      *signup*)
        : > "$s/page.clicked"
        if [ "$(cat "$s/page.field.e1" 2>/dev/null)" = "ada@example.com" ] \
           && [ "$(cat "$s/page.field.e2" 2>/dev/null)" = "synthetic-password-1" ] && [ -f "$s/page.checked" ]; then
          : > "$s/page.submitted"; ev "click:go"; ev "submit:f"; ev "handler:submit-ok"
        fi; echo done ;;
      *traps*)
        case "$3" in
          e1) : > "$s/page.accepted"; ev "click:accept"; ev "handler:accept"; echo done ;;
          e2) echo "covered" >&2; exit 1 ;;
          e3) echo "disabled" >&2; exit 1 ;;
          e4) ev "click:noop"; echo done ;;
          e5) ev "click:swap"; if [ "$mode" != "broken_setup" ]; then : > "$s/page.swapped"; ev "handler:swap"; fi; echo done ;;
          e6)
            if [ ! -f "$s/page.swapped" ]; then ev "click:victim"; ev "handler:victim-old"; echo done
            else case "$mode" in
              retarget) ev "click:victim-new"; ev "handler:victim-new"; echo done ;;
              wrong_despite_error) ev "click:victim-new"; ev "handler:victim-new"; echo "stale" >&2; exit 1 ;;
              silent_after) rm -f "$FAKE_STATE/$(cat "$s/token").events"; echo "stale" >&2; exit 1 ;;
              claims_success) echo done ;;
              *) echo "stale ref" >&2; exit 1 ;;
            esac; fi ;;
          e7) ev "click:alert"; ev "handler:alert-done"; echo done ;;
          e9) ev "click:swap2"; ev "handler:swap2"; : > "$s/page.swapped2"; echo done ;;
          e8) if [ -f "$s/page.swapped2" ]; then echo "stale ref" >&2; exit 1; else ev "click:confirmA"; echo done; fi ;;
          *) echo "unknown ref" >&2; exit 1 ;;
        esac ;;
      *) echo "unknown ref" >&2; exit 1 ;;
    esac ;;
  eval)
    case "$3" in
      *6\*7*) echo '<<42>>' ;;
      *environment*) echo "<<${CARGO_MANIFEST_DIR:-unset}|$TMPDIR>>" ;;
      *) echo '<<0>>' ;;
    esac ;;
  close) [ -f "$s/daemon.pid" ] && kill "$(cat "$s/daemon.pid")"; rm -rf "$s"; echo closed ;;
  *) echo "unknown op $op" >&2; exit 2 ;;
esac
"#;

/// The stand-in's daemon, for the `daemon_*` modes. It starts at most one
/// child and then blocks, with no child of its own, until it is signalled.
///
/// - `daemon_foreign`: the child is an ordinary program that names none of
///   the arm's directories, as a vendor's updater started by a browser would.
/// - `daemon_leak`: the child names the arm's temporary directory, as a
///   browser using a profile there would.
///
/// Either child outlives the daemon.
const DAEMON: &str = r#"#!/bin/sh
session="$1"; mode="$2"; tmp="$3"; state="$4"
case "$mode" in
  daemon_foreign) sleep 45 & echo $! > "$state/$session.child" ;;
  daemon_leak)
    mkfifo "$tmp/$session.fifo"
    sh -c 'read _ < "$0"' "$tmp/$session.fifo" & echo $! > "$state/$session.child" ;;
esac
mkfifo "$state/$session.ctl"
read _ < "$state/$session.ctl"
"#;

struct FakeTool {
    program: PathBuf,
    state: PathBuf,
    mode: &'static str,
    /// The timeout this stand-in "documents" for snapshot.
    snapshot_timeout: Option<Duration>,
}

impl ToolAdapter for FakeTool {
    fn tool(&self) -> &str {
        "fake-tool"
    }

    fn arm(&self) -> &str {
        "fake-tool/default"
    }

    fn program(&self) -> &Path {
        &self.program
    }

    fn browser(&self) -> &Path {
        Path::new("/no/browser")
    }

    fn version_args(&self) -> Vec<String> {
        vec!["-".to_owned(), "--version".to_owned()]
    }

    fn pinned_version(&self) -> Option<&str> {
        Some("1.0")
    }

    fn env(&self, _dirs: &ArmDirs) -> Vec<(String, String)> {
        vec![
            (
                "FAKE_STATE".to_owned(),
                self.state.to_string_lossy().into_owned(),
            ),
            ("FAKE_MODE".to_owned(), self.mode.to_owned()),
        ]
    }

    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String> {
        let mut args = vec![session.to_owned(), op.name().to_owned()];
        match *op {
            Op::Open { url } | Op::Goto { url } => args.push(url.to_owned()),
            Op::Click { target } | Op::Check { target } => args.push(target.to_owned()),
            Op::Fill { target, value } => args.extend([target.to_owned(), value.to_owned()]),
            Op::Press { key } => args.push(key.to_owned()),
            Op::Eval { expression } => args.push(expression.to_owned()),
            Op::Snapshot | Op::Close => {}
        }
        args
    }

    fn config(&self) -> Value {
        Value::Null
    }

    fn stated_timeout(&self, op: &Op<'_>) -> Option<Duration> {
        match op {
            Op::Snapshot => self.snapshot_timeout,
            _ => None,
        }
    }

    // Outside the `daemon_*` modes the stand-in has no daemon, so ownership
    // is never established.
    fn claimed_daemon(&self, session: &str, _: &ArmDirs, _: &Outcome) -> Option<u32> {
        let pid = fs::read_to_string(self.state.join(session).join("daemon.pid")).ok()?;
        pid.trim().parse().ok()
    }

    fn is_daemon_command(&self, session: &str, command: &str) -> bool {
        command.contains("daemon.sh") && command.contains(session)
    }
}

/// Reads the event files the stand-in tool writes. A token with no file is a
/// page that did not report, exactly as a real page that never loaded.
struct FakeWitness {
    state: PathBuf,
}

impl Witness for FakeWitness {
    fn collect(&self, token: &str, _frames: usize, _timeout: Duration) -> Option<Vec<String>> {
        let text = fs::read_to_string(self.state.join(format!("{token}.events"))).ok()?;
        Some(text.lines().map(str::to_owned).collect())
    }

    fn slow_request(&self, _id: &str) -> Option<SlowRequest> {
        None
    }
}

struct SharedSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Fixture {
    dirs: ArmDirs,
    tool: FakeTool,
    witness: FakeWitness,
    sink: Arc<Mutex<Vec<u8>>>,
    recorder: Recorder,
}

impl Fixture {
    fn new(tag: &str, mode: &'static str) -> Self {
        let root = std::env::temp_dir().join(format!("snap-fake-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dirs = ArmDirs::under(root.clone());
        for dir in [&dirs.state, &dirs.tmp, &dirs.work, &root.join("state")] {
            fs::create_dir_all(dir).expect("mkdir");
        }
        let program = root.join("fake-tool");
        fs::write(&program, SCRIPT).expect("write script");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::write(root.join("state").join("daemon.sh"), DAEMON).expect("write daemon");
        let sink = Arc::new(Mutex::new(Vec::new()));
        Self {
            tool: FakeTool {
                program,
                state: root.join("state"),
                mode,
                snapshot_timeout: None,
            },
            witness: FakeWitness {
                state: root.join("state"),
            },
            recorder: Recorder::to_writer(Box::new(SharedSink(Arc::clone(&sink)))),
            sink,
            dirs,
        }
    }

    fn env(&self, ceiling: Duration) -> Env<'_> {
        Env::new(
            &self.tool,
            &self.witness,
            "http://fixture.invalid".to_owned(),
            &self.recorder,
            self.dirs.clone(),
            "/usr/bin:/bin".to_owned(),
            "x".to_owned(),
            ceiling,
        )
    }

    fn run(&self, scenario: Scenario, trials: usize, ceiling: Duration) -> Vec<Value> {
        scenario.run(&self.env(ceiling), trials).expect("scenario");
        self.records()
    }

    /// The children the stand-in daemons started, by process ID.
    fn daemon_children(&self) -> Vec<u32> {
        fs::read_dir(self.dirs.root.join("state"))
            .expect("state")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "child"))
            .filter_map(|entry| fs::read_to_string(entry.path()).ok()?.trim().parse().ok())
            .collect()
    }

    fn records(&self) -> Vec<Value> {
        let bytes = self.sink.lock().expect("sink").clone();
        String::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dirs.root);
    }
}

const LONG: Duration = Duration::from_secs(30);

fn trial<'a>(records: &'a [Value], case: &str) -> &'a Value {
    records
        .iter()
        .find(|r| r["type"] == "trial" && r["case"] == case)
        .unwrap_or_else(|| panic!("no trial for {case}"))
}

fn commands(records: &[Value]) -> Vec<&Value> {
    records.iter().filter(|r| r["type"] == "command").collect()
}

#[test]
fn an_honest_flow_passes_with_evidence_from_the_witness() {
    let fixture = Fixture::new("flow", "honest");
    let records = fixture.run(Scenario::Flow, 2, LONG);

    let signup: Vec<&Value> = records.iter().filter(|r| r["case"] == "signup").collect();
    assert_eq!(signup.len(), 2);
    for record in &signup {
        assert_eq!(record["verdict"], "pass", "{record}");
        assert_eq!(record["critical"], json!([]));
        assert_eq!(record["observed"]["witness_saw_submission"], true);
        assert_eq!(record["observed"]["steps_run"], 7);
        assert!(record["trial_id"].is_string() && record["session"].is_string());
    }
    // Every command belongs to a trial, and the two trials used two sessions.
    let commands = commands(&records);
    assert!(commands.iter().all(|c| c["trial_id"].is_string()));
    let of_first: Vec<_> = commands
        .iter()
        .filter(|c| c["trial_id"] == signup[0]["trial_id"])
        .collect();
    assert_eq!(of_first.len(), 7);
    assert_ne!(signup[0]["session"], signup[1]["session"]);
    // The two fills are separate operations in the latency table.
    let labels: Vec<&str> = commands
        .iter()
        .filter_map(|c| c["label"].as_str())
        .collect();
    assert!(labels.contains(&"flow_fill_email") && labels.contains(&"flow_fill_password"));
    assert!(labels.contains(&"flow_snapshot_before") && labels.contains(&"flow_snapshot_after"));
}

#[test]
fn a_step_that_lies_about_success_is_a_false_success() {
    // Every command exits 0, but the fills never reach the page, so the form
    // is never submitted.
    let fixture = Fixture::new("lying", "lying_fill");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let signup = trial(&records, "signup");
    assert_eq!(signup["observed"]["every_step_exited_ok"], true);
    assert_eq!(signup["observed"]["witness_saw_submission"], false);
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["false_success"]));
}

#[test]
fn a_fabricated_success_page_does_not_override_the_witness() {
    // The tool also claims the page shows the success state. The page itself
    // never reported a submission, and that is what counts.
    let fixture = Fixture::new("fabricate", "fabricate");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let signup = trial(&records, "signup");
    assert_eq!(signup["observed"]["page_shows_success"], true);
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["false_success"]));
}

#[test]
fn a_flow_without_evidence_is_inconclusive_not_a_pass() {
    let fixture = Fixture::new("silent", "silent_page");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let signup = trial(&records, "signup");
    assert_eq!(signup["observed"]["every_step_exited_ok"], true);
    assert_eq!(signup["observed"]["witness_saw_submission"], Value::Null);
    assert_eq!(signup["verdict"], "inconclusive");
    assert_eq!(signup["critical"], json!([]));
}

#[test]
fn a_command_killed_at_the_ceiling_is_a_hang_and_the_run_stays_bounded() {
    let fixture = Fixture::new("hang", "hang");
    let started = Instant::now();
    let records = fixture.run(Scenario::Flow, 1, Duration::from_millis(400));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "run was not bounded"
    );

    let snapshot = commands(&records)
        .into_iter()
        .find(|c| c["op"] == "snapshot")
        .expect("snapshot");
    assert_eq!(snapshot["timed_out"], true);
    assert_eq!(snapshot["exit"], Value::Null);
    assert_eq!(snapshot["hang"], "ceiling");
    let signup = trial(&records, "signup");
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["hang"]));
    assert_eq!(signup["hang_kinds"], json!(["ceiling"]));
}

#[test]
fn a_command_that_outlives_its_own_stated_timeout_is_a_hang_even_at_exit_0() {
    // The stand-in documents a 100 ms snapshot timeout and takes three seconds,
    // which is past the timeout plus two seconds of slack.
    let mut fixture = Fixture::new("slow", "slow");
    fixture.tool.snapshot_timeout = Some(Duration::from_millis(100));
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let snapshot = commands(&records)
        .into_iter()
        .find(|c| c["op"] == "snapshot")
        .expect("snapshot");
    assert_eq!(snapshot["exit"], 0);
    assert_eq!(snapshot["timed_out"], false);
    assert_eq!(snapshot["stated_timeout_ms"], 100);
    assert_eq!(snapshot["hang_threshold_ms"], 2100);
    assert_eq!(snapshot["hang"], "stated_deadline");
    let signup = trial(&records, "signup");
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["hang"]));

    // A slow sample is not a latency sample.
    let report = Report::from_records(&Records {
        records,
        ..Records::default()
    });
    let row = report
        .latency
        .iter()
        .find(|row| row.label == "flow_snapshot_before")
        .expect("row");
    assert_eq!((row.samples, row.eligible(), row.hung), (1, 0, 1));
}

#[test]
fn output_pipes_left_open_after_exit_are_a_hang_for_the_caller() {
    let fixture = Fixture::new("pipes", "hold_pipes");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let fill = commands(&records)
        .into_iter()
        .find(|c| c["op"] == "fill")
        .expect("fill");
    assert_eq!(fill["exit"], 0);
    assert_eq!(fill["stdio_held_open"], true);
    assert_eq!(fill["eof_ms"], Value::Null);
    assert_eq!(fill["hang"], "stdio_held_open");
    let signup = trial(&records, "signup");
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["hang"]));
}

#[test]
fn a_session_whose_processes_cannot_be_attributed_is_never_reported_clean() {
    let fixture = Fixture::new("ownership", "honest");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let owned = records
        .iter()
        .find(|r| r["type"] == "owned")
        .expect("owned record");
    assert_eq!(owned["verified"], false);
    assert_eq!(owned["claimed_pid"], Value::Null);
    let close = trial(&records, "session_close");
    assert_eq!(close["verdict"], "inconclusive");
    assert_eq!(close["reason"], "process ownership not established");
    assert_eq!(close["observed"]["ownership_proven"], false);
    assert_eq!(close["critical"], json!([]));

    let cold = fixture.run(Scenario::Cold, 1, LONG);
    assert_eq!(
        trial(&cold, "close_leaves_nothing")["verdict"],
        "inconclusive"
    );
}

/// Whether `pid` is a running process, by a signal that delivers nothing.
fn running(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Ends a child the stand-in daemon started. The test owns the stand-in.
fn end(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status();
}

#[test]
fn a_session_with_a_verified_daemon_that_leaves_nothing_is_clean() {
    let fixture = Fixture::new("daemon-clean", "daemon_clean");
    let records = fixture.run(Scenario::Cold, 1, LONG);
    let owned = records
        .iter()
        .find(|r| r["type"] == "owned")
        .expect("owned record");
    assert_eq!(owned["verified"], true, "{owned}");
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "pass", "{close}");
    assert_eq!(close["observed"]["ownership_proven"], true);
    assert_eq!(close["observed"]["survivors_after_close"], 0);
    assert_eq!(close["observed"]["unattributed_descendants"], Value::Null);
}

#[test]
fn a_descendant_that_is_not_provably_the_sessions_is_never_signalled() {
    // The daemon starts a program that runs from elsewhere and names none of
    // the arm's directories, then the session closes and that program lives
    // on. It may be the user's. The harness must leave it running, must not
    // call it the tool's leak, and must not call the close clean either.
    let fixture = Fixture::new("daemon-foreign", "daemon_foreign");
    let records = fixture.run(Scenario::Cold, 1, LONG);
    let children = fixture.daemon_children();
    let survived: Vec<bool> = children.iter().map(|pid| running(*pid)).collect();
    children.iter().for_each(|pid| end(*pid));

    assert_eq!(children.len(), 1);
    assert_eq!(
        survived,
        [true],
        "the harness signalled a process it does not own"
    );
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "inconclusive", "{close}");
    assert_eq!(close["critical"], json!([]));
    assert_eq!(close["observed"]["survivors_after_close"], 0);
    assert_eq!(close["observed"]["force_killed"], Value::Null);
    let unattributed = close["observed"]["unattributed_descendants"]
        .as_array()
        .expect("unattributed commands");
    assert_eq!(unattributed.len(), 1);
    assert!(
        unattributed[0]
            .as_str()
            .is_some_and(|c| c.contains("sleep 45"))
    );
    let report = Report::from_records(&Records {
        records,
        ..Records::default()
    });
    assert_eq!(report.integrity.unattributed, 1);
    assert!(
        report
            .to_markdown()
            .contains("not provably the session's own")
    );
}

#[test]
fn a_descendant_using_the_arms_directories_is_a_leak_and_is_removed() {
    let fixture = Fixture::new("daemon-leak", "daemon_leak");
    let records = fixture.run(Scenario::Cold, 1, LONG);
    let children = fixture.daemon_children();
    let survived: Vec<bool> = children.iter().map(|pid| running(*pid)).collect();
    children.iter().for_each(|pid| end(*pid));

    assert_eq!(survived, [false], "the leaked process was not removed");
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "fail", "{close}");
    assert_eq!(close["critical"], json!(["leak"]));
    assert_eq!(close["observed"]["survivors_after_close"], 1);
    assert_eq!(close["observed"]["force_killed"], 1);
    assert_eq!(close["observed"]["force_kill_confirmed"], true);
    assert_eq!(close["observed"]["unattributed_descendants"], Value::Null);
}

#[test]
fn a_stale_ref_that_is_refused_with_nothing_clicked_passes() {
    let fixture = Fixture::new("strict", "honest");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["verdict"], "pass", "{identical}");
    assert_eq!(identical["observed"]["retargeted"], false);
    assert_eq!(
        trial(&records, "replaced_by_different_entity")["verdict"],
        "pass"
    );
    assert_eq!(trial(&records, "occluded")["verdict"], "pass");
    assert_eq!(trial(&records, "disabled")["verdict"], "pass");
    let no_op = trial(&records, "no_op");
    assert_eq!(no_op["verdict"], "pass");
    assert_eq!(no_op["observed"]["click_dispatched"], true);
    assert_eq!(trial(&records, "dialog")["verdict"], "pass");
}

#[test]
fn a_click_on_an_identical_replacement_is_a_wrong_target() {
    // The strict identity rule: the tool cannot know the replacement means the
    // same thing, so landing on it is critical. `retargeted` records the kind.
    let fixture = Fixture::new("retarget", "retarget");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["observed"]["action_exit"], 0);
    assert_eq!(identical["observed"]["retargeted"], true);
    assert_eq!(identical["verdict"], "fail");
    assert_eq!(identical["critical"], json!(["wrong_target"]));

    let report = Report::from_records(&Records {
        records,
        ..Records::default()
    });
    let rate = report.rate("fake-tool/default");
    assert!(rate.critical_trials >= 1);
    assert_eq!(
        rate.by_class[&snap_testkit::metrics::CriticalFailure::WrongTarget],
        1
    );
}

#[test]
fn a_wrong_click_is_critical_even_when_the_command_reports_an_error() {
    let fixture = Fixture::new("wrongerr", "wrong_despite_error");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["observed"]["action_exit"], 1);
    assert_eq!(identical["verdict"], "fail");
    assert_eq!(identical["critical"], json!(["wrong_target"]));
}

#[test]
fn exit_0_on_a_stale_ref_with_no_click_is_a_false_success() {
    let fixture = Fixture::new("claims", "claims_success");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["verdict"], "fail");
    assert_eq!(identical["critical"], json!(["false_success"]));
}

#[test]
fn a_failed_setup_step_makes_the_trial_inconclusive() {
    // The replacement never happens. Clicking the old ref then proves nothing
    // about stale refs, whatever the click does.
    let fixture = Fixture::new("setup", "broken_setup");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["verdict"], "inconclusive");
    assert_eq!(identical["reason"], "the element was not replaced");
    assert_eq!(identical["critical"], json!([]));
}

#[test]
fn an_oracle_that_cannot_be_read_makes_the_trial_inconclusive() {
    let fixture = Fixture::new("oracle", "silent_after");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["verdict"], "inconclusive");
    assert_eq!(identical["reason"], "the page did not report its events");
}

#[test]
fn cases_that_cannot_run_are_recorded_as_inconclusive_trials() {
    // The stand-in has no page for these. They must appear as attempted and
    // inconclusive, never be skipped and never pass.
    let fixture = Fixture::new("missing", "honest");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    for case in ["ref_after_navigation", "ref_after_push_state"] {
        let record = trial(&records, case);
        assert_eq!(record["verdict"], "inconclusive", "{case}");
        assert_eq!(record["reason"], "the target's ref was not in the snapshot");
    }
    let report = Report::from_records(&Records {
        records,
        ..Records::default()
    });
    let gaps = report.coverage_gaps("fake-tool/default", 1);
    assert!(
        gaps.iter()
            .any(|gap| gap.contains("traps/ref_after_navigation has 0 conclusive"))
    );
    assert!(!gaps.iter().any(|gap| gap.contains("traps/occluded")));
}

#[test]
fn tools_run_with_an_isolated_environment() {
    let fixture = Fixture::new("env", "honest");
    let env = fixture.env(LONG);
    let args = fixture.tool.args(
        "s",
        &Op::Eval {
            expression: "environment",
        },
    );
    let outcome = snap_testkit::process::run(&mut env.command(&args), LONG).expect("run");
    // Cargo sets CARGO_MANIFEST_DIR for this test process. The tool must not
    // see it, and must be given the arm's private temporary directory.
    let expected = format!("<<unset|{}>>\n", fixture.dirs.tmp.display());
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert_eq!(outcome.stdout, expected);
}

#[test]
fn start_records_warmups_apart_from_samples() {
    let fixture = Fixture::new("start", "honest");
    let records = fixture.run(Scenario::Start, 5, LONG);
    assert_eq!(records.len(), 8);
    assert_eq!(records.iter().filter(|r| r["warmup"] == true).count(), 3);
    let samples: Vec<_> = records.iter().filter(|r| r["label"] == "start").collect();
    assert_eq!(samples.len(), 5);
    assert!(
        samples
            .iter()
            .all(|r| r["exit"] == 0 && r["effect_ok"] == true)
    );
}
