//! Drives the scenario layer end to end against a scripted stand-in tool, so
//! the runner, records, and report are covered without a browser.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use snap_testkit::adapter::{Op, ToolAdapter};
use snap_testkit::fixture::FixtureServer;
use snap_testkit::process::ProcessTable;
use snap_testkit::record::Recorder;
use snap_testkit::report::Report;
use snap_testkit::scenario::{Env, Scenario};

/// A shell script that mimics the sign-up flow with files as page state.
const SCRIPT: &str = r#"#!/bin/sh
session="$1"; op="$2"; state="$FAKE_STATE/$session"
case "$op" in
  --version) echo "fake-tool 1.0" ;;
  open) mkdir -p "$state"; echo "opened $3" ;;
  snapshot)
    if [ -n "$FAKE_HANG" ]; then sleep 30; fi
    if [ -f "$state/submitted" ]; then
      echo '- heading "Welcome, ada!" [level=1, ref=e9]'
    else
      echo '- textbox "Email" [required, ref=e1]'
      echo '- textbox "Password" [required, ref=e2]'
      echo '- checkbox "I accept the terms" [ref=e3]'
      echo '- button "Create account" [ref=e4]'
    fi ;;
  click) if [ "$3" = "e4" ] && [ -z "$FAKE_BROKEN_SUBMIT" ]; then touch "$state/submitted"; fi; echo done ;;
  fill|check) echo done ;;
  close) rm -rf "$state"; echo closed ;;
  *) echo "unknown op $op" >&2; exit 2 ;;
esac
"#;

struct FakeTool {
    program: PathBuf,
    state: PathBuf,
    extra_env: Vec<(String, String)>,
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

    fn version_args(&self) -> Vec<String> {
        vec!["-".to_owned(), "--version".to_owned()]
    }

    fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![(
            "FAKE_STATE".to_owned(),
            self.state.to_string_lossy().into_owned(),
        )];
        env.extend(self.extra_env.clone());
        env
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

    fn daemon_pid(&self, _: &str, _: &ProcessTable, _: &ProcessTable) -> Option<u32> {
        None
    }
}

struct Fixture {
    dir: PathBuf,
    tool: FakeTool,
    server: FixtureServer,
    sink: Arc<Mutex<Vec<u8>>>,
    recorder: Recorder,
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

impl Fixture {
    fn new(tag: &str, extra_env: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("snap-fake-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("state")).expect("mkdir");
        let program = dir.join("fake-tool");
        fs::write(&program, SCRIPT).expect("write script");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod");
        let sink = Arc::new(Mutex::new(Vec::new()));
        Self {
            tool: FakeTool {
                program,
                state: dir.join("state"),
                extra_env: extra_env
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            },
            server: FixtureServer::start().expect("fixtures"),
            recorder: Recorder::to_writer(Box::new(SharedSink(Arc::clone(&sink)))),
            sink,
            dir,
        }
    }

    fn run(&self, scenario: Scenario, trials: usize, deadline: Duration) -> Vec<Value> {
        let env = Env::new(
            &self.tool,
            &self.server,
            &self.recorder,
            self.dir.clone(),
            "t".to_owned(),
            deadline,
        );
        scenario.run(&env, trials).expect("scenario");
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
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn trials(records: &[Value]) -> Vec<&Value> {
    records.iter().filter(|r| r["type"] == "trial").collect()
}

#[test]
fn flow_records_every_command_and_a_passing_trial() {
    let fixture = Fixture::new("flow", &[]);
    let records = fixture.run(Scenario::Flow, 2, Duration::from_secs(20));

    let commands: Vec<&Value> = records.iter().filter(|r| r["type"] == "command").collect();
    // Seven measured steps and one close per trial.
    assert_eq!(commands.len(), 16);
    assert!(
        commands
            .iter()
            .all(|c| c["exit"] == 0 && c["timed_out"] == false)
    );
    assert!(commands.iter().all(|c| c["arm"] == "fake-tool/default"));
    assert_eq!(
        commands.iter().filter(|c| c["label"].is_string()).count(),
        14
    );
    let sessions: std::collections::BTreeSet<&str> = commands
        .iter()
        .filter_map(|c| c["session"].as_str())
        .collect();
    assert_eq!(sessions.len(), 2, "each trial uses its own session");

    let trials = trials(&records);
    assert_eq!(trials.len(), 2);
    for trial in &trials {
        assert_eq!(trial["case"], "signup");
        assert_eq!(trial["observed"]["ok"], true);
        assert_eq!(trial["observed"]["steps_run"], 7);
        assert_eq!(trial["critical"], serde_json::json!([]));
    }

    let report = Report::from_records(&records);
    assert_eq!(report.critical_totals("fake-tool/default"), (0, 2));
    let open = report
        .latency
        .iter()
        .find(|row| row.label == "flow_open")
        .expect("flow_open row");
    assert_eq!((open.summary.n, open.failed), (2, 0));
}

#[test]
fn flow_that_never_reaches_the_success_state_is_not_ok() {
    let fixture = Fixture::new("broken", &[("FAKE_BROKEN_SUBMIT", "1")]);
    let records = fixture.run(Scenario::Flow, 1, Duration::from_secs(20));
    let trial = trials(&records)[0];
    assert_eq!(trial["observed"]["ok"], false);
    assert_eq!(trial["observed"]["page_reached_success_state"], false);
    // Every command exited 0, so this is a failed flow and not a hang.
    assert_eq!(trial["critical"], serde_json::json!([]));
}

#[test]
fn a_command_that_overruns_the_deadline_is_recorded_as_a_hang() {
    let fixture = Fixture::new("hang", &[("FAKE_HANG", "1")]);
    let started = Instant::now();
    let records = fixture.run(Scenario::Flow, 1, Duration::from_millis(400));
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "run was not bounded"
    );

    let snapshot = records
        .iter()
        .find(|r| r["type"] == "command" && r["op"] == "snapshot")
        .expect("snapshot command");
    assert_eq!(snapshot["timed_out"], true);
    assert_eq!(snapshot["exit"], Value::Null);

    let trial = trials(&records)[0];
    assert_eq!(trial["observed"]["ok"], false);
    assert_eq!(trial["critical"], serde_json::json!(["hang"]));
    let report = Report::from_records(&records);
    assert_eq!(report.critical_totals("fake-tool/default"), (1, 1));
}

#[test]
fn start_measures_the_version_command_after_warmups() {
    let fixture = Fixture::new("start", &[]);
    let records = fixture.run(Scenario::Start, 5, Duration::from_secs(20));
    assert_eq!(records.len(), 5);
    assert!(
        records
            .iter()
            .all(|r| r["label"] == "start" && r["exit"] == 0)
    );
    assert!(
        records
            .iter()
            .all(|r| r["wall_ms"].as_f64().is_some_and(|ms| ms > 0.0))
    );
}
