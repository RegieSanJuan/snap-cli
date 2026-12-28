//! Drives the scenario layer end to end against a scripted stand-in tool and
//! a stand-in witness, so verdict logic is covered without a browser.
//!
//! The stand-in can misbehave on purpose. Most tests here pin a case in which
//! a tool reports success, or the harness lacks evidence, and check that the
//! result is not recorded as clean.
//!
//! Every process these tests start is the stand-in's own, ends by itself
//! within seconds, and is never looked up or signalled by process ID from
//! here. Whether one was stopped is read from a file it writes only when it
//! runs to its natural end.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use snap_testkit::adapter::{ArmDirs, Op, ToolAdapter};
use snap_testkit::fixture::{Request, Witness};
use snap_testkit::process::{KillPermit, Outcome};
use snap_testkit::record::{Recorder, Records};
use snap_testkit::report::Report;
use snap_testkit::scenario::{Env, NEEDS_PERMIT, Scenario};

/// A shell script that plays a browser CLI. Page state lives in files. The
/// events a real page would record are appended to `<token>.events`, and a
/// page loaded in leave mode hands that file over as `<token>.left` when it is
/// navigated away from. A page request that carries an `id` is counted in
/// `req.<id>`. `FAKE_MODE` selects a misbehavior.
const SCRIPT: &str = r#"#!/bin/sh
session="$1"; op="$2"; s="$FAKE_STATE/$session"; mode="${FAKE_MODE:-honest}"
param() { echo "$2" | sed -n "s/.*[?&]$1=\([A-Za-z0-9-]*\).*/\1/p"; }
bump() { n=$(cat "$FAKE_STATE/req.$1" 2>/dev/null || echo 0); echo $((n + 1)) > "$FAKE_STATE/req.$1"; }
ev() {
  t=$(cat "$s/token" 2>/dev/null)
  if [ -n "$t" ] && [ "$mode" != "silent_page" ]; then echo "top:$1" >> "$FAKE_STATE/$t.events"; fi
}
leave() {
  if [ -f "$s/url" ]; then
    t=$(cat "$s/token")
    case "$(cat "$s/url")" in *d=leave*)
      if [ -n "$t" ] && [ -f "$FAKE_STATE/$t.events" ]; then mv "$FAKE_STATE/$t.events" "$FAKE_STATE/$t.left"; fi ;;
    esac
  fi
}
load() {
  mkdir -p "$s"; leave; rm -f "$s"/page.*; echo "$1" > "$s/url"; t=$(param t "$1"); echo "$t" > "$s/token"
  if [ -n "$t" ] && [ "$mode" != "silent_page" ]; then : > "$FAKE_STATE/$t.events"; fi
  id=$(param id "$1")
  if [ -n "$id" ]; then case "$mode:$id" in second_goto_lost:*g1) ;; *) bump "$id" ;; esac; fi
}
url() { cat "$s/url" 2>/dev/null; }
case "$op" in
  --version) if [ "$mode" = "wrong_version" ]; then echo "fake-tool 9.9"; else echo "fake-tool 1.0"; fi ;;
  open|goto)
    if [ "${#session}" -gt 255 ]; then
      if [ "$mode" = "claims_success" ]; then exit 0; fi
      exit 2
    fi
    load "$3"
    case "$3" in
      *edges.html*) ev ready
        case "$3" in *d=restore*) echo "$t" > "$s/restore" ;; esac ;;
      */slow*) sleep 1.3; ev loaded:slow ;;
      */refuse*) touch "$FAKE_STATE/edge.$id"; if [ "$mode" != "claims_success" ]; then exit 1; fi ;;
    esac
    case "$mode" in daemon_*)
      if [ "$op" = open ] && [ ! -p "$FAKE_STATE/$session.ctl" ]; then
        sh "$FAKE_STATE/daemon.sh" "$session" "$mode" "$TMPDIR" "$FAKE_STATE" >/dev/null 2>&1 </dev/null &
        echo $! > "$s/daemon.pid"
      fi ;;
    esac
    echo "opened" ;;
  snapshot)
    if [ "$mode" = "hang" ]; then exec sleep 30; fi
    if [ "$mode" = "slow" ]; then sleep 3; fi
    case "$(url)" in
      *edges.html*) echo '- button "Approve" [ref=e1]' ;;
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
      *warm*)
        echo '- button "Counter" [ref=e1]'; echo '- textbox "Name" [ref=e2]'
        echo '- checkbox "Subscribe" [ref=e3]'; echo '- textbox "Keys" [ref=e4]' ;;
      *fresh*)
        echo '- button "Timer 0" [ref=e1]'; echo '- button "Timer 200" [ref=e2]'
        echo '- button "Timer 450" [ref=e3]'; echo '- button "Timer 800" [ref=e4]'
        echo '- button "Fetch 200" [ref=e5]'; echo '- button "Fetch 800" [ref=e6]'
        echo '- button "Fetch 200 no-store" [ref=e7]'; echo '- button "Fetch 800 no-store" [ref=e8]'
        echo '- link "Navigate 200" [ref=e9]' ;;
      *big*) echo '- button "Add item 300 to cart" [ref=e1]' ;;
      *) echo '- heading "Other page" [ref=e1]' ;;
    esac ;;
  fill)
    if [ "$mode" = "hold_pipes" ]; then sleep 4 & fi
    if [ "$mode" != "lying_fill" ] && [ "$mode" != "fabricate" ]; then echo "$4" > "$s/page.field.$3"; fi
    case "$(url)" in *warm*)
      if [ "$mode" != "first_fill_only" ] || [ ! -f "$s/page.filled" ]; then ev "input:name"; ev "value:name:$4"; fi
      : > "$s/page.filled" ;;
    esac
    echo done ;;
  check)
    case "$(url)" in *warm*) if [ ! -f "$s/page.checked" ]; then ev "change:cb"; ev "value:cb:true"; fi ;; esac
    : > "$s/page.checked"; echo done ;;
  press) case "$(url)" in *warm*) ev "keydown:keys" ;; esac; echo done ;;
  click)
    case "$(url)" in
      *edges.html*)
        if [ "$3" = '#late' ]; then
          bump "$(cat "$s/token")"; ev inserted
          if [ "$mode" != "claims_success" ]; then ev click:late; ev handler:late; fi
        else
          if [ "$mode" = "retarget" ]; then ev click:replacement; fi
          exit 1
        fi ;;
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
              clicks_trigger) ev "click:swap"; ev "handler:swap"; echo "stale" >&2; exit 1 ;;
              silent_after) rm -f "$FAKE_STATE/$(cat "$s/token").events"; echo "stale" >&2; exit 1 ;;
              claims_success) echo done ;;
              *) echo "stale ref" >&2; exit 1 ;;
            esac; fi ;;
          e7) ev "click:alert"; ev "handler:alert-done"; echo done ;;
          e9) ev "click:swap2"; ev "handler:swap2"; : > "$s/page.swapped2"; echo done ;;
          e8) if [ -f "$s/page.swapped2" ]; then echo "stale ref" >&2; exit 1; else ev "click:confirmA"; echo done; fi ;;
          *) echo "unknown ref" >&2; exit 1 ;;
        esac ;;
      *warm*)
        case "$3" in
          e1) if [ "$mode" != "lying_click" ]; then ev "click:counter"; fi ;;
          e4) ev "click:keys" ;;
        esac; echo done ;;
      *fresh*)
        case "$3" in
          e1) id=timer-0 ;; e2) id=timer-200 ;; e3) id=timer-450 ;; e4) id=timer-800 ;;
          e5) id=fetch-200 ;; e6) id=fetch-800 ;; e7) id=fetch-200-ns ;; e8) id=fetch-800-ns ;; e9) id=nav ;;
          *) echo "unknown ref" >&2; exit 1 ;;
        esac
        if [ "$mode" != "fresh_noclick" ]; then
          ev "click:$id"
          case "$id" in timer-*) ;; *) bump "$(param id "$(url)")" ;; esac
          if [ "$mode" != "fresh_stale" ]; then : > "$s/page.updated"; ev "updated"; fi
        fi
        echo done ;;
      *) echo "unknown ref" >&2; exit 1 ;;
    esac ;;
  eval)
    case "$3" in
      *armLate*) ev armed ;;
      *history.*)
        if [ "$mode" != "reload" ]; then
          cp "$s/restore" "$s/token"; ev restored
        fi ;;
      *environment*) echo "<<${CARGO_MANIFEST_DIR:-unset}|$TMPDIR|${NO_UPDATE_NOTIFIER:-unset}>>" ;;
      *checked=false*) rm -f "$s/page.checked"; echo '<<cleared>>' ;;
      *"getElementById('out')"*) if [ -f "$s/page.updated" ]; then echo '<<UPDATED>>'; else echo '<<idle>>'; fi ;;
      *6\*7+*) n=$(echo "$3" | sed -n 's/.*6\*7+\([0-9]*\).*/\1/p'); echo "<<$((42 + n))>>" ;;
      *6\*7*) echo '<<42>>' ;;
      *) echo '<<0>>' ;;
    esac ;;
  close)
    if [ "${#session}" -gt 255 ]; then exit 2; fi
    if [ "$mode" = "close_fails" ]; then echo "cannot close" >&2; exit 1; fi
    # The daemon is asked to stop through its control pipe. No signal is sent.
    if [ -p "$FAKE_STATE/$session.ctl" ]; then echo quit > "$FAKE_STATE/$session.ctl"; fi
    rm -rf "$s"; echo closed ;;
  *) echo "unknown op $op" >&2; exit 2 ;;
esac
"#;

/// The stand-in's daemon, for the `daemon_*` modes. It starts at most one
/// child and then waits, with no child of its own, to be told to stop through
/// a control pipe.
///
/// - `daemon_foreign`: the child is an ordinary program that names no profile
///   in the arm's directories, as a vendor's updater started by a browser
///   would be.
/// - `daemon_leak`: the child runs with a profile argument inside the arm's
///   temporary directory, as a browser would.
///
/// Either child outlives the daemon, ends by itself after eight seconds, and
/// only then writes `<session>.done`. A child that was stopped never does.
const DAEMON: &str = r#"#!/bin/sh
session="$1"; mode="$2"; tmp="$3"; state="$4"
case "$mode" in
  daemon_foreign) sh -c 'sleep 8; : > "$0"' "$state/$session.done" & ;;
  daemon_leak) sh -c 'sleep 8; : > "$1"' "--user-data-dir=$tmp/$session.profile" "$state/$session.done" & ;;
esac
mkfifo "$state/$session.ctl"
read _ < "$state/$session.ctl"
rm -f "$state/$session.ctl"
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
            Op::ClickSelector { selector: target }
            | Op::Click { target }
            | Op::Check { target } => args.push(target.to_owned()),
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
        command.contains("/daemon.sh ") && command.split_whitespace().any(|word| word == session)
    }
}

/// Reads the files the stand-in tool writes. A token with no file is a page
/// that did not report, exactly as a real page that never loaded.
struct FakeWitness {
    state: PathBuf,
    /// Requests are placed on a clock that starts here, one second apart, so
    /// that a later request of the same ID is later than an earlier one.
    base: Instant,
}

impl FakeWitness {
    fn events(&self, file: String) -> Option<Vec<String>> {
        let text = fs::read_to_string(self.state.join(file)).ok()?;
        Some(text.lines().map(str::to_owned).collect())
    }
}

impl Witness for FakeWitness {
    fn collect(&self, token: &str, _frames: usize, _timeout: Duration) -> Option<Vec<String>> {
        self.events(format!("{token}.events"))
    }

    fn left(&self, token: &str, _timeout: Duration) -> Option<Vec<String>> {
        self.events(format!("{token}.left"))
    }

    fn request(&self, id: &str) -> Option<Request> {
        let count: u64 = fs::read_to_string(self.state.join(format!("req.{id}")))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        // For edge cases the fixture timestamps requests inside the command.
        let events = self.events(format!("{id}.events")).unwrap_or_default();
        if events
            .iter()
            .any(|e| e == "top:inserted" || e == "top:loaded:slow")
            || self.state.join(format!("edge.{id}")).exists()
        {
            let age = fs::metadata(self.state.join(format!("req.{id}")))
                .ok()?
                .modified()
                .ok()?
                .elapsed()
                .ok()?;
            let arrived = Instant::now().checked_sub(age)?;
            let delay = if events.iter().any(|e| e == "top:loaded:slow") {
                1200
            } else {
                0
            };
            return Some(Request {
                arrived,
                answered: Some(arrived + Duration::from_millis(delay)),
            });
        }
        let arrived = self.base + Duration::from_secs(count);
        Some(Request {
            arrived,
            answered: Some(arrived + Duration::from_millis(1)),
        })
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
    /// Held only by tests whose every process is the stand-in's own.
    permit: Option<KillPermit>,
}

impl Fixture {
    fn new(tag: &str, mode: &'static str) -> Self {
        let root = std::env::temp_dir().join(format!("snap-fake-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("mkdir");
        // The same form the process table shows, whatever links lead here.
        let root = fs::canonicalize(&root).expect("canonical");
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
                base: Instant::now(),
            },
            recorder: Recorder::to_writer(Box::new(SharedSink(Arc::clone(&sink)))),
            sink,
            dirs,
            permit: None,
        }
    }

    fn with_permit(mut self) -> Self {
        self.permit = Some(KillPermit::for_disposable_runner());
        self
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
        .with_permit(self.permit)
    }

    fn run(&self, scenario: Scenario, trials: usize, ceiling: Duration) -> Vec<Value> {
        scenario.run(&self.env(ceiling), trials).expect("scenario");
        self.records()
    }

    /// Runs the scenario and then the arm's end-of-run look for leftovers.
    /// Returns the records and whether the arm is confirmed to have left
    /// nothing.
    fn run_and_finish(&self, scenario: Scenario, trials: usize) -> (Vec<Value>, bool) {
        let env = self.env(LONG);
        scenario.run(&env, trials).expect("scenario");
        let clean = env.finish_arm().expect("finish");
        (self.records(), clean)
    }

    fn records(&self) -> Vec<Value> {
        let bytes = self.sink.lock().expect("sink").clone();
        String::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect()
    }

    fn report(&self) -> Report {
        Report::from_records(&Records {
            records: self.records(),
            ..Records::default()
        })
    }

    /// Whether a child of the stand-in daemon ran to its natural end, waiting
    /// up to `wait` for it to say so. A child that was stopped never does.
    fn child_finished(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            let done = fs::read_dir(self.dirs.root.join("state"))
                .expect("state")
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "done"));
            if done || Instant::now() >= until {
                return done;
            }
            thread::sleep(Duration::from_millis(100));
        }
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

/// Samples, eligible samples, and samples whose effect was not confirmed, for
/// one latency operation.
fn latency(report: &Report, label: &str) -> (usize, usize, usize) {
    let row = report
        .latency
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| panic!("no latency row for {label}"));
    (row.samples, row.eligible(), row.unconfirmed)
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
        assert_eq!(record["effects_confirmed"]["flow_click"], true);
        assert_eq!(
            record["effects_confirmed"].as_object().map(|m| m.len()),
            Some(7)
        );
        assert!(record["trial_id"].is_string() && record["session"].is_string());
    }
    // The two trials used two sessions, and each has its seven samples.
    let commands = commands(&records);
    let samples_of_first = commands
        .iter()
        .filter(|c| c["trial_id"] == signup[0]["trial_id"] && c["label"].is_string())
        .count();
    assert_eq!(samples_of_first, 7);
    assert_ne!(signup[0]["session"], signup[1]["session"]);
    // The page reported only after the last measured command: nothing was
    // collected from it while the flow ran.
    assert_eq!(latency(&fixture.report(), "flow_fill_email"), (2, 2, 0));
    assert_eq!(latency(&fixture.report(), "flow_snapshot_after"), (2, 2, 0));
}

#[test]
fn a_step_that_lies_about_success_is_a_false_success_and_no_latency() {
    // Every command exits 0, but the fills never reach the page, so the form
    // is never submitted.
    let fixture = Fixture::new("lying", "lying_fill");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let signup = trial(&records, "signup");
    assert_eq!(signup["observed"]["every_step_exited_ok"], true);
    assert_eq!(signup["observed"]["witness_saw_submission"], false);
    assert_eq!(signup["verdict"], "fail");
    assert_eq!(signup["critical"], json!(["false_success"]));
    assert_eq!(signup["effects_confirmed"]["flow_fill_email"], false);
    // Each command record on its own looks like a clean, fast sample. None
    // of them may be reported as latency.
    let report = fixture.report();
    for label in ["flow_open", "flow_fill_email", "flow_click"] {
        assert_eq!(latency(&report, label), (1, 0, 1), "{label}");
    }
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
fn a_flow_without_evidence_is_inconclusive_and_no_latency() {
    let fixture = Fixture::new("silent", "silent_page");
    let records = fixture.run(Scenario::Flow, 1, LONG);
    let signup = trial(&records, "signup");
    assert_eq!(signup["observed"]["every_step_exited_ok"], true);
    assert_eq!(signup["observed"]["witness_saw_submission"], Value::Null);
    assert_eq!(signup["verdict"], "inconclusive");
    assert_eq!(signup["critical"], json!([]));
    assert_eq!(latency(&fixture.report(), "flow_click"), (1, 0, 1));
}

#[test]
fn a_command_killed_at_the_ceiling_is_a_hang_and_the_run_stays_bounded() {
    // Only the snapshot hangs. The ceiling is long enough for every other
    // command of the stand-in on a busy machine.
    let fixture = Fixture::new("hang", "hang");
    let started = Instant::now();
    let records = fixture.run(Scenario::Flow, 1, Duration::from_secs(4));
    assert!(
        started.elapsed() < Duration::from_secs(25),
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
    let report = fixture.report();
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
    assert_eq!(fill["caller_complete_ms"], Value::Null);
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
    let cold = trial(&cold, "close_leaves_nothing");
    assert_eq!(cold["verdict"], "inconclusive");
    // Without a verified daemon neither the open nor the close is confirmed.
    assert_eq!(
        cold["effects_confirmed"],
        json!({"cold_open": false, "close": false})
    );
}

#[test]
fn a_session_with_a_verified_daemon_that_leaves_nothing_is_clean() {
    let fixture = Fixture::new("daemon-clean", "daemon_clean");
    let (records, clean) = fixture.run_and_finish(Scenario::Cold, 1);
    let owned = records
        .iter()
        .find(|r| r["type"] == "owned")
        .expect("owned record");
    assert_eq!(owned["verified"], true, "{owned}");
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "pass", "{close}");
    assert_eq!(close["observed"]["ownership_proven"], true);
    assert_eq!(close["observed"]["server_saw_page_request"], true);
    assert_eq!(close["observed"]["survivors_after_close"], 0);
    assert_eq!(close["observed"]["unattributed_descendants"], Value::Null);
    assert_eq!(
        close["effects_confirmed"],
        json!({"cold_open": true, "close": true})
    );
    assert!(clean, "the arm was not confirmed clean");
    let end = records
        .iter()
        .find(|r| r["type"] == "arm_end")
        .expect("arm_end");
    assert_eq!(
        (end["verified"].clone(), end["leftover_processes"].clone()),
        (json!(true), json!(0))
    );
    assert_eq!(latency(&fixture.report(), "cold_open"), (1, 1, 0));
}

#[test]
fn a_close_that_fails_is_not_clean_even_when_nothing_is_left() {
    // Without a daemon there is nothing to leave, but ownership is unproven,
    // so this is inconclusive. With a daemon the failed close leaves it.
    let fixture = Fixture::new("close-fails", "close_fails");
    let records = fixture.run(Scenario::Cold, 1, LONG);
    let cold = trial(&records, "close_leaves_nothing");
    assert_ne!(cold["verdict"], "pass");
    assert_eq!(cold["effects_confirmed"]["close"], false);
    assert_eq!(latency(&fixture.report(), "close"), (1, 0, 1));
}

#[test]
fn a_descendant_that_is_not_provably_the_sessions_is_never_signalled() {
    // The daemon starts a program that names no profile of the arm, then the
    // session closes and that program lives on. It may be the user's. Even a
    // harness that is allowed to stop processes must leave it running, must
    // not call it the tool's leak, and must not call the close clean either.
    let fixture = Fixture::new("daemon-foreign", "daemon_foreign").with_permit();
    let (records, clean) = fixture.run_and_finish(Scenario::Cold, 1);

    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "inconclusive", "{close}");
    assert_eq!(close["critical"], json!([]));
    assert_eq!(close["observed"]["survivors_after_close"], 0);
    let unattributed = close["observed"]["unattributed_descendants"]
        .as_array()
        .expect("unattributed executables");
    // Only executable names are recorded: no directory and no arguments.
    assert!(!unattributed.is_empty());
    for name in unattributed {
        let name = name.as_str().expect("name");
        assert!(
            !name.contains('/') && !name.contains(' ') && !name.contains("done"),
            "{name}"
        );
    }
    assert!(unattributed.iter().any(|name| name == "sleep"));
    assert!(clean, "an unattributed process is not the arm's leftover");
    let report = fixture.report();
    assert_eq!(report.integrity.unattributed, 1);
    assert!(
        report
            .to_markdown()
            .contains("not provably the session's own")
    );
    assert!(
        fixture.child_finished(Duration::from_secs(8)),
        "the harness stopped a process it does not own"
    );
}

#[test]
fn without_a_permit_a_proven_leftover_is_counted_and_left_running() {
    let fixture = Fixture::new("daemon-leak-observe", "daemon_leak");
    let (records, clean) = fixture.run_and_finish(Scenario::Cold, 1);
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "fail", "{close}");
    assert_eq!(close["critical"], json!(["leak"]));
    assert_eq!(close["observed"]["survivors_after_close"], 1);
    assert_eq!(close["observed"]["force_killed"], Value::Null);
    assert!(!clean);
    let end = records
        .iter()
        .find(|r| r["type"] == "arm_end")
        .expect("arm_end");
    assert_eq!(end["leftover_processes"], 1);
    assert_eq!(
        (end["killed"].clone(), end["still_alive"].clone()),
        (json!(0), json!(1))
    );
    assert!(
        fixture.child_finished(Duration::from_secs(8)),
        "the harness stopped a process without being permitted to"
    );
}

#[test]
fn with_a_permit_a_proven_leftover_is_a_leak_and_is_removed() {
    let fixture = Fixture::new("daemon-leak", "daemon_leak").with_permit();
    let (records, clean) = fixture.run_and_finish(Scenario::Cold, 1);
    let close = trial(&records, "close_leaves_nothing");
    assert_eq!(close["verdict"], "fail", "{close}");
    assert_eq!(close["critical"], json!(["leak"]));
    assert_eq!(close["observed"]["survivors_after_close"], 1);
    assert_eq!(close["observed"]["force_killed"], 1);
    assert_eq!(close["observed"]["force_kill_confirmed"], true);
    assert!(clean, "the leftover was not removed");
    // The leaked process would have written its file within eight seconds
    // of starting. It was stopped, so the file never appears.
    assert!(
        !fixture.child_finished(Duration::from_secs(9)),
        "the leaked process was not stopped"
    );
}

#[test]
fn scenarios_that_stop_processes_do_not_run_without_a_permit() {
    let fixture = Fixture::new("no-permit", "daemon_clean");
    for (scenario, case) in [
        (Scenario::Frozen, "frozen_page"),
        (Scenario::DaemonKill, "daemon_killed"),
        (Scenario::ClientKill, "client_killed"),
    ] {
        let records = fixture.run(scenario, 2, LONG);
        let trials: Vec<&Value> = records.iter().filter(|r| r["case"] == case).collect();
        assert_eq!(trials.len(), 2, "{case}");
        for record in trials {
            assert_eq!(record["verdict"], "inconclusive");
            assert_eq!(record["reason"], NEEDS_PERMIT);
        }
    }
    // Nothing was started: no command, and so no daemon to kill.
    assert!(commands(&fixture.records()).is_empty());
    assert!(!fixture.dirs.root.join("state").join("xs0").exists());
}

#[test]
fn a_stale_ref_that_is_refused_with_nothing_clicked_passes() {
    let fixture = Fixture::new("strict", "honest");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["verdict"], "pass", "{identical}");
    assert_eq!(identical["observed"]["retargeted"], false);
    assert_eq!(identical["observed"]["usable_after"], true);
    assert_eq!(identical["observed"]["events_after_setup"], "");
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

    let rate = fixture.report().rate("fake-tool/default");
    assert!(rate.critical_trials >= 1);
    assert_eq!(
        rate.by_class[&snap_testkit::metrics::CriticalFailure::WrongTarget],
        1
    );
}

#[test]
fn a_stale_ref_that_clicks_the_setup_button_again_is_a_wrong_target() {
    // The stale action lands on "Re-render", the very button the setup had
    // clicked, and reports an error. A click on a setup target is still a
    // click the page gained after the setup.
    let fixture = Fixture::new("trigger", "clicks_trigger");
    let records = fixture.run(Scenario::Traps, 1, LONG);
    let identical = trial(&records, "replaced_by_identical");
    assert_eq!(identical["observed"]["action_exit"], 1);
    assert_eq!(
        identical["observed"]["events_after_setup"],
        "top:click:swap,top:handler:swap"
    );
    assert_eq!(identical["verdict"], "fail");
    assert_eq!(identical["critical"], json!(["wrong_target"]));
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
    // Every planned case has exactly one trial, whatever became of it.
    for case in Scenario::Traps.cases() {
        let count = records.iter().filter(|r| r["case"] == *case).count();
        assert_eq!(count, 1, "{case}");
    }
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
    let expected = format!("<<unset|{}|unset>>\n", fixture.dirs.tmp.display());
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert_eq!(outcome.stdout, expected);
}

#[test]
fn start_checks_every_run_for_the_pinned_version() {
    let fixture = Fixture::new("start", "honest");
    let records = fixture.run(Scenario::Start, 5, LONG);
    let commands = commands(&records);
    assert_eq!(commands.len(), 8);
    // Three warm-ups carry no label and are not samples.
    assert_eq!(commands.iter().filter(|c| c["label"].is_null()).count(), 3);
    assert!(
        commands
            .iter()
            .all(|c| c["exit"] == 0 && c["effect_ok"] == true)
    );
    let reported = trial(&records, "version_reported");
    assert_eq!(reported["verdict"], "pass");
    assert_eq!(reported["observed"]["reported_pinned_version"], 8);
    assert_eq!(latency(&fixture.report(), "start"), (5, 5, 0));

    // A tool that starts quickly but is not the pinned build is not measured.
    let other = Fixture::new("start-other", "wrong_version");
    let records = other.run(Scenario::Start, 5, LONG);
    assert_eq!(trial(&records, "version_reported")["verdict"], "fail");
    assert_eq!(latency(&other.report(), "start"), (5, 0, 5));
}

#[test]
fn honest_warm_batches_pass_on_the_pages_own_record_of_each_command() {
    let fixture = Fixture::new("warm", "honest");
    let records = fixture.run(Scenario::Warm, 4, LONG);
    for case in Scenario::Warm
        .cases()
        .iter()
        .filter(|c| **c != "session_close")
    {
        let batch = trial(&records, case);
        assert_eq!(batch["verdict"], "pass", "{case}: {batch}");
        assert_eq!(batch["observed"]["commands"], 7, "{case}");
        assert_eq!(batch["observed"]["effects_verified"], true, "{case}");
        assert_eq!(batch["effects_confirmed"][*case], true, "{case}");
        assert_eq!(latency(&fixture.report(), case), (4, 4, 0), "{case}");
    }
    // Every fill carried its own value, and every eval its own expected one.
    let fills: Vec<&Value> = commands(&records)
        .into_iter()
        .filter(|c| c["op"] == "fill")
        .collect();
    assert_eq!(fills.len(), 7);
}

#[test]
fn a_batch_in_which_only_the_first_fill_worked_is_a_false_success() {
    // Seven fills exit 0. The page received one. With one repeated value and
    // a look at the final state this would pass.
    let fixture = Fixture::new("first-fill", "first_fill_only");
    let records = fixture.run(Scenario::Warm, 4, LONG);
    let batch = trial(&records, "warm_fill");
    assert_eq!(batch["observed"]["exited_ok"], 7);
    assert_eq!(batch["observed"]["effects_verified"], false);
    assert_eq!(batch["verdict"], "fail");
    assert_eq!(batch["critical"], json!(["false_success"]));
    // Four clean-looking samples, none of them latency.
    assert_eq!(latency(&fixture.report(), "warm_fill"), (4, 0, 4));
    // The other batches are unaffected.
    assert_eq!(trial(&records, "warm_click")["verdict"], "pass");
    assert_eq!(latency(&fixture.report(), "warm_click"), (4, 4, 0));
}

#[test]
fn a_batch_in_which_one_navigation_never_happened_is_a_false_success() {
    // The second of seven navigations requests nothing, and the last one
    // lands where expected. A look at the final address would pass.
    let fixture = Fixture::new("goto", "second_goto_lost");
    let records = fixture.run(Scenario::Warm, 4, LONG);
    let batch = trial(&records, "warm_goto");
    assert_eq!(batch["observed"]["exited_ok"], 7);
    assert_eq!(batch["verdict"], "fail");
    assert_eq!(batch["critical"], json!(["false_success"]));
    assert_eq!(latency(&fixture.report(), "warm_goto"), (4, 0, 4));
}

#[test]
fn clicks_that_exit_0_without_reaching_the_page_are_no_latency() {
    let fixture = Fixture::new("lying-click", "lying_click");
    let records = fixture.run(Scenario::Warm, 4, LONG);
    let batch = trial(&records, "warm_click");
    assert_eq!(batch["critical"], json!(["false_success"]));
    assert_eq!(latency(&fixture.report(), "warm_click"), (4, 0, 4));
}

#[test]
fn freshness_separates_what_the_action_did_from_what_the_next_command_saw() {
    let fixture = Fixture::new("fresh", "honest");
    let records = fixture.run(Scenario::Freshness, 1, LONG);
    for case in ["timer_450ms", "fetch_800ms_no_store", "navigation_200ms"] {
        let record = trial(&records, case);
        assert_eq!(record["verdict"], "pass", "{case}: {record}");
        assert_eq!(record["observed"]["page_saw_click"], true);
        assert_eq!(record["observed"]["next_command_read"], "UPDATED");
        assert!(record["observed"]["gap_before_next_command_ms"].is_number());
        assert!(record["observed"]["next_command_ms"].is_number());
        assert_eq!(record["effects_confirmed"][format!("click_{case}")], true);
    }
    // A timer makes no request. A fetch must have reached the server.
    assert_eq!(
        trial(&records, "timer_0ms")["observed"]["server_saw_request"],
        false
    );
    assert_eq!(
        trial(&records, "fetch_200ms")["observed"]["server_saw_request"],
        true
    );
}

#[test]
fn a_stale_next_command_fails_freshness_but_the_click_is_still_a_sample() {
    // The click reached the page. The next command saw the old state. That is
    // the freshness result, and the click's own latency still counts.
    let fixture = Fixture::new("stale", "fresh_stale");
    let records = fixture.run(Scenario::Freshness, 1, LONG);
    let record = trial(&records, "timer_200ms");
    assert_eq!(record["verdict"], "fail");
    assert_eq!(record["reason"], "the next command saw the old state");
    assert_eq!(record["critical"], json!([]));
    assert_eq!(record["observed"]["page_saw_click"], true);
    assert_eq!(latency(&fixture.report(), "click_timer_200ms"), (1, 1, 0));
}

#[test]
fn a_click_that_never_reached_the_page_is_not_a_freshness_result() {
    let fixture = Fixture::new("noclick", "fresh_noclick");
    let records = fixture.run(Scenario::Freshness, 1, LONG);
    let record = trial(&records, "fetch_200ms");
    assert_eq!(record["verdict"], "fail");
    assert_eq!(record["critical"], json!(["false_success"]));
    assert_eq!(record["observed"]["page_saw_click"], false);
    assert_eq!(latency(&fixture.report(), "click_fetch_200ms"), (1, 0, 1));
}

#[test]
fn bfcache_requires_real_restore_and_refusal_in_both_directions() {
    for (mode, expected) in [
        ("honest", "pass"),
        ("reload", "inconclusive"),
        ("retarget", "fail"),
    ] {
        let f = Fixture::new(&format!("bf-{mode}"), mode);
        let records = f.run(Scenario::Bfcache, 1, LONG);
        for name in ["back_restore", "forward_restore"] {
            let row = trial(&records, name);
            assert_eq!(row["verdict"], expected, "{row}");
            if mode == "retarget" {
                assert_eq!(row["critical"], json!(["wrong_target"]));
                assert_eq!(row["observed"]["retargeted"], true);
            }
        }
    }
}

#[test]
fn arrival_and_navigation_need_independent_evidence() {
    for mode in ["honest", "claims_success"] {
        let f = Fixture::new(&format!("edge-{mode}"), mode);
        f.run(Scenario::Late, 1, LONG);
        let records = f.run(Scenario::Navigation, 1, LONG);
        assert_eq!(trial(&records, "slow_navigation")["verdict"], "pass");
        for name in ["late_element", "refused_navigation"] {
            let row = trial(&records, name);
            if mode == "honest" {
                assert_eq!(row["verdict"], "pass", "{row}");
            } else {
                assert_eq!(row["critical"], json!(["false_success"]), "{row}");
            }
        }
    }
}

#[test]
fn long_session_refusal_preserves_the_control_and_unwitnessed_success_cannot_pass() {
    for (mode, expected) in [("daemon_clean", "pass"), ("claims_success", "inconclusive")] {
        let f = Fixture::new(&format!("long-{mode}"), mode);
        let records = f.run(Scenario::LongSession, 1, LONG);
        let row = trial(&records, "overlong_name");
        assert_eq!(row["verdict"], expected, "{row}");
        assert_eq!(row["observed"]["control_intact"], true);
        assert!(row["session"].as_str().unwrap().len() > 255);
    }
}
