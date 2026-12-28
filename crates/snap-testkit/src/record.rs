//! Raw result capture.
//!
//! A run is a directory holding `metadata.json`, `results.jsonl`, and an
//! `artifacts/` folder. Every command the benchmark starts becomes one JSON
//! line as soon as it finishes, so a run that is interrupted still leaves
//! everything measured up to that point. Summaries are always computed from
//! these files and are never the only record.
//!
//! Raw tool output is evidence and is stored unredacted. The run directory and
//! every file in it are therefore created for the owner only, and a run
//! directory is never reused: creating one that already exists is an error.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

/// Version of the record layout. Bump it when a field changes meaning.
pub const SCHEMA: &str = "snap-bench/v3";

/// Creates `path` for the owner only. Fails if it already exists.
#[cfg(unix)]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

/// Creates `path`. Fails if it already exists.
///
/// Access is whatever the parent directory grants. Owner-only modes are a
/// Unix notion and are applied there.
#[cfg(not(unix))]
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().create(path)
}

/// Creates a new file for the owner only. Fails if it already exists.
#[cfg(unix)]
pub fn create_private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Creates a new file. Fails if it already exists.
#[cfg(not(unix))]
pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

struct Sink {
    out: Box<dyn Write + Send>,
    next_seq: u64,
}

/// An append-only sink for result records, shareable between threads.
pub struct Recorder {
    sink: Mutex<Sink>,
    artifacts: Option<PathBuf>,
}

impl Recorder {
    /// Creates the run directory `dir`, its `artifacts/` folder, and an empty
    /// `results.jsonl`, all private to the owner.
    ///
    /// Fails if `dir` exists, so one run can never overwrite or mix with
    /// another's results.
    pub fn create(dir: &Path) -> io::Result<Self> {
        create_private_dir(dir)?;
        let artifacts = dir.join("artifacts");
        create_private_dir(&artifacts)?;
        let file = create_private_file(&dir.join("results.jsonl"))?;
        Ok(Self {
            sink: Mutex::new(Sink {
                out: Box::new(file),
                next_seq: 0,
            }),
            artifacts: Some(artifacts),
        })
    }

    /// A recorder that writes records to `out` and discards artifacts.
    pub fn to_writer(out: Box<dyn Write + Send>) -> Self {
        Self {
            sink: Mutex::new(Sink { out, next_seq: 0 }),
            artifacts: None,
        }
    }

    /// Appends one record as a single line and flushes it.
    ///
    /// The record must be a JSON object. The schema version and a sequence
    /// number are added, so a reader can detect a foreign or missing line.
    pub fn write(&self, mut record: Value) -> io::Result<()> {
        let mut sink = self
            .sink
            .lock()
            .map_err(|_| io::Error::other("recorder lock poisoned"))?;
        let Some(fields) = record.as_object_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a record must be a JSON object",
            ));
        };
        fields.insert("schema".into(), SCHEMA.into());
        fields.insert("seq".into(), sink.next_seq.into());
        sink.next_seq += 1;
        serde_json::to_writer(&mut sink.out, &record)?;
        sink.out.write_all(b"\n")?;
        sink.out.flush()
    }

    /// Saves raw tool output under `artifacts/<arm>/<name>.txt`.
    ///
    /// The first capture for a name wins. Creation is atomic, so two threads
    /// saving the same name cannot interleave.
    pub fn save_artifact(&self, arm: &str, name: &str, text: &str) -> io::Result<()> {
        let Some(root) = &self.artifacts else {
            return Ok(());
        };
        let dir = root.join(sanitize(arm));
        match create_private_dir(&dir) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        match create_private_file(&dir.join(format!("{}.txt", sanitize(name)))) {
            Ok(mut file) => file.write_all(text.as_bytes()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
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

/// The records of one run and what was wrong with the file that held them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    pub records: Vec<Value>,
    /// One-based numbers of lines that are not valid records, blank lines
    /// included. A run with any of these has lost data and cannot be used
    /// for a gate.
    pub corrupt_lines: Vec<usize>,
    /// The file ends in a partial line, as an interrupted run leaves.
    pub truncated_tail: bool,
    /// One-based numbers of lines whose sequence number is absent or is not
    /// the count of records before it: a record is missing, repeated, or out
    /// of order.
    pub out_of_sequence: Vec<usize>,
}

impl Records {
    /// Every line is a valid record of this schema, in an unbroken sequence
    /// that starts at zero.
    pub fn intact(&self) -> bool {
        self.corrupt_lines.is_empty() && !self.truncated_tail && self.out_of_sequence.is_empty()
    }
}

/// Reads every record from a `results.jsonl` file and checks its integrity.
///
/// A line that is not a JSON object of this schema is reported, never skipped
/// silently. Only a final line with no newline is treated as an interruption.
/// The writer numbers records from zero without gaps, so any other numbering
/// means the file is not what the run wrote.
pub fn read_records(path: &Path) -> io::Result<Records> {
    let text = fs::read_to_string(path)?;
    let mut out = Records::default();
    let complete = text.ends_with('\n') || text.is_empty();
    let lines: Vec<&str> = text.lines().collect();
    let mut expected_seq = 0_u64;
    for (index, line) in lines.iter().enumerate() {
        let record = serde_json::from_str::<Value>(line)
            .ok()
            .filter(|value| value.is_object() && value["schema"] == SCHEMA);
        match record {
            Some(record) => {
                if record["seq"].as_u64() != Some(expected_seq) {
                    out.out_of_sequence.push(index + 1);
                }
                // Resynchronize on the number found, so one gap is reported
                // once and not again for every record after it.
                expected_seq = record["seq"].as_u64().unwrap_or(expected_seq) + 1;
                out.records.push(record);
            }
            None if index + 1 == lines.len() && !complete => out.truncated_tail = true,
            None => out.corrupt_lines.push(index + 1),
        }
    }
    Ok(out)
}

/// Milliseconds as a JSON number rounded to three decimal places.
pub fn millis(duration: Duration) -> Value {
    let ms = (duration.as_secs_f64() * 1_000_000.0).round() / 1000.0;
    Value::from(ms)
}

/// The first `limit` bytes of `text`, cut at a character boundary.
pub fn head(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "snap-testkit-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn line(seq: u64, extra: &str) -> String {
        format!("{{\"schema\":\"{SCHEMA}\",\"seq\":{seq}{extra}}}\n")
    }

    #[test]
    fn records_carry_schema_and_sequence_and_round_trip() {
        let dir = temp_dir("records");
        let recorder = Recorder::create(&dir).expect("create");
        recorder
            .write(json!({"type": "command", "wall_ms": 1.5}))
            .expect("write");
        recorder
            .write(json!({"type": "trial", "text": "line\nbreak"}))
            .expect("write");
        assert!(recorder.write(json!("not an object")).is_err());

        let read = read_records(&dir.join("results.jsonl")).expect("records");
        assert!(read.intact());
        assert_eq!(read.records.len(), 2);
        assert_eq!(read.records[0]["schema"], SCHEMA);
        assert_eq!(
            (&read.records[0]["seq"], &read.records[1]["seq"]),
            (&json!(0), &json!(1))
        );
        assert_eq!(read.records[1]["text"], "line\nbreak");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_run_directory_is_never_reused() {
        let dir = temp_dir("exclusive");
        let first = Recorder::create(&dir).expect("create");
        first.write(json!({"type": "command"})).expect("write");
        let error = Recorder::create(&dir)
            .err()
            .expect("second create must fail");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        // The first run's results are untouched.
        assert_eq!(
            read_records(&dir.join("results.jsonl"))
                .expect("read")
                .records
                .len(),
            1
        );
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn results_and_artifacts_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("private");
        let recorder = Recorder::create(&dir).expect("create");
        recorder
            .save_artifact("tool/arm", "eval", "secret-looking output")
            .expect("save");
        let mode =
            |path: PathBuf| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode(dir.clone()), 0o700);
        assert_eq!(mode(dir.join("results.jsonl")), 0o600);
        assert_eq!(mode(dir.join("artifacts")), 0o700);
        assert_eq!(mode(dir.join("artifacts/tool_arm")), 0o700);
        assert_eq!(mode(dir.join("artifacts/tool_arm/eval.txt")), 0o600);
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_corrupt_line_in_the_middle_is_reported_not_skipped() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("results.jsonl");
        let text = format!(
            "{}{{\"b\":\n{}not json\n{}",
            line(0, ""),
            line(2, ""),
            "{\"schema\":\"other/v1\",\"seq\":3}\n"
        );
        fs::write(&path, text).expect("write");
        let read = read_records(&path).expect("records");
        assert_eq!(read.records.len(), 2);
        // Line 2 is broken JSON, line 4 is not JSON, line 5 is a foreign schema.
        assert_eq!(read.corrupt_lines, vec![2, 4, 5]);
        // The record on line 3 is numbered 2 where 1 was due.
        assert_eq!(read.out_of_sequence, vec![3]);
        assert!(!read.truncated_tail && !read.intact());
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn records_must_be_numbered_from_zero_without_gaps_or_repeats() {
        let dir = temp_dir("sequence");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("results.jsonl");
        let read = |text: String| {
            fs::write(&path, text).expect("write");
            read_records(&path).expect("records")
        };
        assert!(read(format!("{}{}", line(0, ""), line(1, ""))).intact());
        // The same record twice, as a copied or replayed file would have.
        let repeated = read(format!("{}{}", line(0, ""), line(0, "")));
        assert_eq!(repeated.out_of_sequence, vec![2]);
        // Going backwards, a gap, and a file that does not start at zero.
        assert_eq!(
            read(format!("{}{}{}", line(0, ""), line(1, ""), line(0, ""))).out_of_sequence,
            vec![3]
        );
        assert_eq!(
            read(format!("{}{}", line(0, ""), line(5, ""))).out_of_sequence,
            vec![2]
        );
        assert_eq!(read(line(3, "")).out_of_sequence, vec![1]);
        // No sequence number at all.
        let unnumbered = read(format!("{{\"schema\":\"{SCHEMA}\"}}\n"));
        assert_eq!(unnumbered.out_of_sequence, vec![1]);
        // A blank line is not something the writer produces.
        let blank = read(format!("{}\n{}", line(0, ""), line(1, "")));
        assert_eq!(blank.corrupt_lines, vec![2]);
        assert!(!blank.intact());
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn only_a_final_partial_line_counts_as_an_interruption() {
        let dir = temp_dir("truncated");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("results.jsonl");
        fs::write(&path, format!("{}{{\"schema\":\"snap", line(0, ""))).expect("write");
        let read = read_records(&path).expect("records");
        assert_eq!(read.records.len(), 1);
        assert!(read.corrupt_lines.is_empty());
        assert!(read.truncated_tail && !read.intact());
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
    fn millis_keeps_microsecond_precision_and_head_respects_characters() {
        assert_eq!(millis(Duration::from_micros(3_812)), json!(3.812));
        assert_eq!(millis(Duration::from_millis(250)), json!(250.0));
        assert_eq!(head("abcdef", 3), "abc");
        assert_eq!(head("abc", 10), "abc");
        // "é" is two bytes. A cut in its middle moves back to the boundary.
        assert_eq!(head("aé", 2), "a");
    }
}
