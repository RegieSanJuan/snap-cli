//! Raw result capture.
//!
//! A run is a directory holding `metadata.json`, `results.jsonl`, and an
//! `artifacts/` folder. Every command the benchmark starts becomes one JSON
//! line as soon as it finishes, so a run that is interrupted still leaves
//! everything measured up to that point. Summaries are always computed from
//! these files and are never the only record.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

/// Version of the record layout. Bump it when a field changes meaning.
pub const SCHEMA: &str = "snap-bench/v1";

/// An append-only sink for result records, shareable between threads.
pub struct Recorder {
    out: Mutex<Box<dyn Write + Send>>,
    artifacts: Option<PathBuf>,
}

impl Recorder {
    /// Creates `dir`, its `artifacts/` folder, and an empty `results.jsonl`.
    pub fn create(dir: &Path) -> io::Result<Self> {
        let artifacts = dir.join("artifacts");
        fs::create_dir_all(&artifacts)?;
        let file = File::create(dir.join("results.jsonl"))?;
        Ok(Self {
            out: Mutex::new(Box::new(file)),
            artifacts: Some(artifacts),
        })
    }

    /// A recorder that writes records to `out` and discards artifacts.
    pub fn to_writer(out: Box<dyn Write + Send>) -> Self {
        Self {
            out: Mutex::new(out),
            artifacts: None,
        }
    }

    /// Appends one record as a single line and flushes it.
    pub fn write(&self, record: &Value) -> io::Result<()> {
        let mut out = self
            .out
            .lock()
            .map_err(|_| io::Error::other("recorder lock poisoned"))?;
        serde_json::to_writer(&mut *out, record)?;
        out.write_all(b"\n")?;
        out.flush()
    }

    /// Saves raw tool output under `artifacts/<arm>/<name>.txt`.
    ///
    /// The first capture for a name wins, so one representative output is kept
    /// per measured operation.
    pub fn save_artifact(&self, arm: &str, name: &str, text: &str) -> io::Result<()> {
        let Some(root) = &self.artifacts else {
            return Ok(());
        };
        let dir = root.join(sanitize(arm));
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.txt", sanitize(name)));
        if path.exists() {
            return Ok(());
        }
        fs::write(path, text)
    }
}

/// Keeps a record field usable as a file name.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Reads every record from a `results.jsonl` file.
///
/// A truncated final line, as left by an interrupted run, is skipped.
pub fn read_records(path: &Path) -> io::Result<Vec<Value>> {
    let reader = BufReader::new(File::open(path)?);
    let mut records = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str(&line) {
            records.push(value);
        }
    }
    Ok(records)
}

/// Milliseconds as a JSON number rounded to three decimal places.
pub fn millis(duration: std::time::Duration) -> Value {
    let ms = (duration.as_secs_f64() * 1_000_000.0).round() / 1000.0;
    Value::from(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "snap-testkit-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn records_round_trip_one_per_line() {
        let dir = temp_dir("records");
        let recorder = Recorder::create(&dir).expect("create");
        recorder
            .write(&json!({"type": "command", "wall_ms": 1.5}))
            .expect("write");
        recorder
            .write(&json!({"type": "trial", "text": "line\nbreak"}))
            .expect("write");
        let text = fs::read_to_string(dir.join("results.jsonl")).expect("read");
        assert_eq!(text.lines().count(), 2);
        let records = read_records(&dir.join("results.jsonl")).expect("records");
        assert_eq!(records[0]["wall_ms"], 1.5);
        assert_eq!(records[1]["text"], "line\nbreak");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn interrupted_final_line_is_skipped() {
        let dir = temp_dir("truncated");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("results.jsonl");
        fs::write(&path, "{\"a\":1}\n\n{\"b\":").expect("write");
        let records = read_records(&path).expect("records");
        assert_eq!(records, vec![json!({"a": 1})]);
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn first_artifact_for_a_name_is_kept() {
        let dir = temp_dir("artifacts");
        let recorder = Recorder::create(&dir).expect("create");
        recorder
            .save_artifact("tool/arm", "warm snapshot", "first")
            .expect("save");
        recorder
            .save_artifact("tool/arm", "warm snapshot", "second")
            .expect("save");
        let saved = fs::read_to_string(dir.join("artifacts/tool_arm/warm_snapshot.txt"));
        assert_eq!(saved.expect("read"), "first");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn millis_keeps_microsecond_precision() {
        assert_eq!(millis(Duration::from_micros(3_812)), json!(3.812));
        assert_eq!(millis(Duration::from_millis(250)), json!(250.0));
    }
}
