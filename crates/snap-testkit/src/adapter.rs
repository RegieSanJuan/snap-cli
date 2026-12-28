//! The seam between the benchmark and the browser CLIs it measures.
//!
//! A [`ToolAdapter`] turns a tool-neutral [`Op`] into one command line for one
//! tool, states the tool's documented timeouts, and says how the tool itself
//! identifies a session's daemon. Scenarios are written once against this
//! interface. Adding a tool, including Snap CLI itself, means adding one
//! adapter.
//!
//! Every arm runs in its own [`ArmDirs`]: a private state directory, temporary
//! directory, and working directory inside the run's scratch root. Each tool
//! is pointed at them with its own settings, so it reads none of the user's
//! tool configuration or sessions, and everything it creates can be
//! attributed to the run.
//!
//! The home directory is deliberately left as the user's own. On macOS a
//! browser started with a different home cannot find the login keychain, and
//! the system then shows a "Keychain Not Found" dialog that blocks the browser
//! and needs a person to dismiss it. Both measured tools already start the
//! browser with a mock keychain and a basic password store, so no stored
//! credential is read.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::Outcome;

/// One browser command, independent of any tool's syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op<'a> {
    /// Start the session's browser on `url`.
    Open {
        url: &'a str,
    },
    /// Navigate the existing session to `url`.
    Goto {
        url: &'a str,
    },
    Snapshot,
    ClickSelector {
        selector: &'a str,
    },
    /// Click the element behind a snapshot ref.
    Click {
        target: &'a str,
    },
    Fill {
        target: &'a str,
        value: &'a str,
    },
    Check {
        target: &'a str,
    },
    Press {
        key: &'a str,
    },
    /// Evaluate a JavaScript expression in the page and print its value.
    Eval {
        expression: &'a str,
    },
    Close,
}

impl Op<'_> {
    /// A short stable name used in result records.
    pub fn name(&self) -> &'static str {
        match self {
            Op::Open { .. } => "open",
            Op::Goto { .. } => "goto",
            Op::Snapshot => "snapshot",
            Op::ClickSelector { .. } | Op::Click { .. } => "click",
            Op::Fill { .. } => "fill",
            Op::Check { .. } => "check",
            Op::Press { .. } => "press",
            Op::Eval { .. } => "eval",
            Op::Close => "close",
        }
    }

    /// The operation sends input to the page.
    pub fn is_action(&self) -> bool {
        matches!(
            self,
            Op::ClickSelector { .. }
                | Op::Click { .. }
                | Op::Fill { .. }
                | Op::Check { .. }
                | Op::Press { .. }
        )
    }
}

/// How an arm takes part in the comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// One of the ranked arms that gates compare against.
    Primary,
    /// Measured for context and reported, but never ranked.
    Reference,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Primary => "primary",
            Role::Reference => "reference",
        }
    }
}

/// The private directories one arm runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmDirs {
    /// The arm's root inside the run's scratch directory. Its path is unique to
    /// the run, so it marks the command line of every process that uses it.
    pub root: PathBuf,
    /// Where the tool keeps its sockets, session files, and configuration.
    pub state: PathBuf,
    pub tmp: PathBuf,
    pub work: PathBuf,
}

impl ArmDirs {
    /// The directory layout under `root`. Nothing is created.
    pub fn under(root: PathBuf) -> Self {
        Self {
            state: root.join("s"),
            tmp: root.join("t"),
            work: root.join("w"),
            root,
        }
    }

    /// The text that marks a process as using this arm's directories.
    pub fn marker(&self) -> String {
        format!("{}/", self.root.display())
    }
}

/// Variables passed through from the caller unchanged: who the user is, where
/// their home is, and what Windows needs to start a process.
const PASSED_THROUGH: [&str; 11] = [
    "HOME",
    "USER",
    "LOGNAME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
];

/// The base environment a tool runs with, before its own settings are added.
///
/// The caller's environment is not inherited. Only the `path` given here, the
/// variables in [`PASSED_THROUGH`], and a private temporary directory are set,
/// so a stray setting such as a settle override, a remote endpoint, or a proxy
/// cannot change what an arm measures.
pub fn isolated_env(dirs: &ArmDirs, path: &str) -> Vec<(String, String)> {
    let tmp = dirs.tmp.to_string_lossy().into_owned();
    let mut env = vec![
        ("PATH".to_owned(), path.to_owned()),
        ("TMPDIR".to_owned(), tmp.clone()),
        ("TMP".to_owned(), tmp.clone()),
        ("TEMP".to_owned(), tmp),
        ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
        ("NO_COLOR".to_owned(), "1".to_owned()),
    ];
    for name in PASSED_THROUGH {
        if let Ok(value) = std::env::var(name) {
            env.push((name.to_owned(), value));
        }
    }
    env
}

/// Everything the benchmark needs to drive and observe one tool configuration.
pub trait ToolAdapter: Send + Sync {
    /// The tool's name, shared by all of its configurations.
    fn tool(&self) -> &str;

    /// A unique name for this tool configuration, such as `playwright-cli/settle0`.
    fn arm(&self) -> &str;

    fn role(&self) -> Role {
        Role::Primary
    }

    /// The executable to run.
    fn program(&self) -> &Path;

    /// The browser executable this arm is told to drive.
    fn browser(&self) -> &Path;

    /// Arguments that print the tool's version and do no other work.
    fn version_args(&self) -> Vec<String> {
        vec!["--version".to_owned()]
    }

    /// The version this arm is pinned to, when one is known.
    fn pinned_version(&self) -> Option<&str>;

    /// Variables added to [`isolated_env`] for every command. They select the
    /// shared browser and point the tool's own state at `dirs`.
    fn env(&self, dirs: &ArmDirs) -> Vec<(String, String)>;

    /// Creates anything the tool needs to exist in `dirs` before it first runs.
    fn prepare(&self, _dirs: &ArmDirs) -> std::io::Result<()> {
        Ok(())
    }

    /// The arguments for `op` in `session`.
    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String>;

    /// The settings of this arm that differ from the tool's defaults.
    fn config(&self) -> Value;

    /// The timeout the tool's own documentation states for `op`, if any.
    ///
    /// A command that outlives this by more than two seconds has broken the
    /// tool's own promise, which the benchmark counts as a hang.
    fn stated_timeout(&self, op: &Op<'_>) -> Option<Duration>;

    /// The process ID the tool itself reports for the session's daemon.
    ///
    /// `open` is the outcome of the command that started the session. The
    /// answer must come from session-specific evidence the tool produced,
    /// never from searching the process table by name.
    fn claimed_daemon(&self, session: &str, dirs: &ArmDirs, open: &Outcome) -> Option<u32>;

    /// Whether `command` is the command line this tool's daemon for `session`
    /// would have. Used to verify a claimed process ID.
    fn is_daemon_command(&self, session: &str, command: &str) -> bool;

    /// The tool's documented command for dismissing an open JavaScript dialog,
    /// for tools that do not dismiss dialogs on their own.
    fn dismiss_dialog_args(&self, _session: &str) -> Option<Vec<String>> {
        None
    }
}

/// Finds the ref of the first `role "name"` line in a snapshot.
///
/// Both measured tools print `role "name" [...ref=<token>...]`. Tokens are
/// alphanumeric, which covers frame-prefixed refs such as `f1e3`.
pub fn find_ref(snapshot: &str, role: &str, name: &str) -> Option<String> {
    let needle = format!("{role} \"{name}\"");
    snapshot.lines().find_map(|line| {
        let after = &line[line.find(&needle)? + needle.len()..];
        let token = &after[after.find("ref=")? + "ref=".len()..];
        let end = token
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(token.len());
        (end > 0).then(|| token[..end].to_owned())
    })
}

/// The first whitespace-delimited word that follows `after` in `text`.
fn word_after<'a>(text: &'a str, after: &str) -> Option<&'a str> {
    let rest = &text[text.find(after)? + after.len()..];
    rest.split_whitespace().next()
}

/// How long `playwright-cli` waits after each action for triggered work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    /// The tool's default of 500 ms.
    Default,
    /// `PLAYWRIGHT_MCP_TIMEOUT_SETTLE=0`.
    Zero,
}

/// Microsoft's `playwright-cli`.
#[derive(Debug, Clone)]
pub struct PlaywrightCli {
    program: PathBuf,
    browser: PathBuf,
    settle: Settle,
    pinned: Option<String>,
}

impl PlaywrightCli {
    /// `program` is the `playwright-cli` launcher. `browser` is the browser
    /// executable every arm shares. `pinned` is the version the lockfile names.
    pub fn new(program: PathBuf, browser: PathBuf, settle: Settle, pinned: Option<String>) -> Self {
        Self {
            program,
            browser,
            settle,
            pinned,
        }
    }
}

impl ToolAdapter for PlaywrightCli {
    fn tool(&self) -> &str {
        "playwright-cli"
    }

    fn arm(&self) -> &str {
        match self.settle {
            Settle::Default => "playwright-cli/default",
            Settle::Zero => "playwright-cli/settle0",
        }
    }

    fn program(&self) -> &Path {
        &self.program
    }

    fn browser(&self) -> &Path {
        &self.browser
    }

    fn pinned_version(&self) -> Option<&str> {
        self.pinned.as_deref()
    }

    fn env(&self, dirs: &ArmDirs) -> Vec<(String, String)> {
        let mut env = vec![
            (
                "PLAYWRIGHT_MCP_EXECUTABLE_PATH".to_owned(),
                self.browser.to_string_lossy().into_owned(),
            ),
            // Keeps the session registry inside the run instead of the user's
            // cache directory. It changes where files go and nothing else.
            (
                "PWTEST_DAEMON_SESSION_DIR".to_owned(),
                dirs.state.join("playwright").to_string_lossy().into_owned(),
            ),
            // Once a day the CLI asks npm for its newest version before an
            // `open`, over the network, and keeps the answer in the user's
            // cache directory. This is the CLI's own switch for that check,
            // the one it also applies under `CI`.
            ("NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned()),
        ];
        if self.settle == Settle::Zero {
            env.push(("PLAYWRIGHT_MCP_TIMEOUT_SETTLE".to_owned(), "0".to_owned()));
        }
        env
    }

    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String> {
        let mut args = vec![format!("-s={session}")];
        let rest: Vec<String> = match *op {
            Op::Open { url } => vec!["open".into(), url.into()],
            Op::Goto { url } => vec!["goto".into(), url.into()],
            Op::Snapshot => vec!["snapshot".into()],
            Op::ClickSelector { selector } => vec!["click".into(), selector.into()],
            Op::Click { target } => vec!["click".into(), target.into()],
            Op::Fill { target, value } => vec!["fill".into(), target.into(), value.into()],
            Op::Check { target } => vec!["check".into(), target.into()],
            Op::Press { key } => vec!["press".into(), key.into()],
            Op::Eval { expression } => vec!["eval".into(), format!("() => ({expression})")],
            Op::Close => vec!["close".into()],
        };
        args.extend(rest);
        args
    }

    fn config(&self) -> Value {
        json!({
            "settle_ms": match self.settle {
                Settle::Default => Value::from("default (500)"),
                Settle::Zero => Value::from(0),
            },
            "browser_selection": "PLAYWRIGHT_MCP_EXECUTABLE_PATH",
            "state_location": "PWTEST_DAEMON_SESSION_DIR",
            "stated_timeouts": "README: action 5000 ms, navigation 60000 ms. None stated for snapshot, eval, or close.",
        })
    }

    fn stated_timeout(&self, op: &Op<'_>) -> Option<Duration> {
        match op {
            Op::ClickSelector { .. }
            | Op::Click { .. }
            | Op::Fill { .. }
            | Op::Check { .. }
            | Op::Press { .. } => Some(Duration::from_millis(5_000)),
            Op::Open { .. } | Op::Goto { .. } => Some(Duration::from_millis(60_000)),
            Op::Snapshot | Op::Eval { .. } | Op::Close => None,
        }
    }

    fn claimed_daemon(&self, _session: &str, _dirs: &ArmDirs, open: &Outcome) -> Option<u32> {
        // `open` prints: ### Browser `<session>` opened with pid <n>.
        word_after(&open.stdout, "opened with pid ")?
            .trim_end_matches('.')
            .parse()
            .ok()
    }

    fn is_daemon_command(&self, session: &str, command: &str) -> bool {
        command
            .split_whitespace()
            .skip_while(|word| !word.ends_with("cliDaemon.js"))
            .nth(1)
            == Some(session)
    }

    fn dismiss_dialog_args(&self, session: &str) -> Option<Vec<String>> {
        Some(vec![format!("-s={session}"), "dialog-accept".to_owned()])
    }
}

/// Vercel Labs' `agent-browser`.
#[derive(Debug, Clone)]
pub struct AgentBrowser {
    program: PathBuf,
    /// The binary the launcher resolves to, which is what the daemon runs as.
    resolved: PathBuf,
    browser: PathBuf,
    observe: bool,
    pinned: Option<String>,
}

impl AgentBrowser {
    /// With `observe`, actions pass `--observe`, which makes the tool wait for
    /// the requests an action starts and report what changed. That arm is a
    /// reference: it shows the tool's opt-in behavior beside its defaults.
    pub fn new(program: PathBuf, browser: PathBuf, observe: bool, pinned: Option<String>) -> Self {
        let resolved = std::fs::canonicalize(&program).unwrap_or_else(|_| program.clone());
        Self {
            program,
            resolved,
            browser,
            observe,
            pinned,
        }
    }
}

impl AgentBrowser {
    fn socket_dir(dirs: &ArmDirs) -> PathBuf {
        dirs.state.join("agent-browser")
    }

    fn config_file(dirs: &ArmDirs) -> PathBuf {
        dirs.state.join("agent-browser.json")
    }
}

impl ToolAdapter for AgentBrowser {
    fn tool(&self) -> &str {
        "agent-browser"
    }

    fn arm(&self) -> &str {
        if self.observe {
            "agent-browser/observe"
        } else {
            "agent-browser/default"
        }
    }

    fn role(&self) -> Role {
        if self.observe {
            Role::Reference
        } else {
            Role::Primary
        }
    }

    fn program(&self) -> &Path {
        &self.program
    }

    fn browser(&self) -> &Path {
        &self.browser
    }

    fn pinned_version(&self) -> Option<&str> {
        self.pinned.as_deref()
    }

    fn env(&self, dirs: &ArmDirs) -> Vec<(String, String)> {
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        vec![
            (
                "AGENT_BROWSER_EXECUTABLE_PATH".to_owned(),
                text(self.browser.clone()),
            ),
            // Sockets, pid files, and session state stay inside the run.
            (
                "AGENT_BROWSER_SOCKET_DIR".to_owned(),
                text(Self::socket_dir(dirs)),
            ),
            // Loading only this empty file keeps the user's own
            // `~/.agent-browser/config.json` out of the measurement.
            (
                "AGENT_BROWSER_CONFIG".to_owned(),
                text(Self::config_file(dirs)),
            ),
        ]
    }

    fn prepare(&self, dirs: &ArmDirs) -> std::io::Result<()> {
        std::fs::create_dir_all(Self::socket_dir(dirs))?;
        std::fs::write(Self::config_file(dirs), "{}\n")
    }

    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String> {
        let mut args = vec!["--session".to_owned(), session.to_owned()];
        let at = |target: &str| format!("@{target}");
        let rest: Vec<String> = match *op {
            // `open` both starts the browser and navigates an existing session.
            Op::Open { url } | Op::Goto { url } => vec!["open".into(), url.into()],
            Op::Snapshot => vec!["snapshot".into()],
            Op::ClickSelector { selector } => vec!["click".into(), selector.into()],
            Op::Click { target } => vec!["click".into(), at(target)],
            Op::Fill { target, value } => vec!["fill".into(), at(target), value.into()],
            Op::Check { target } => vec!["check".into(), at(target)],
            Op::Press { key } => vec!["press".into(), key.into()],
            Op::Eval { expression } => vec!["eval".into(), expression.into()],
            Op::Close => vec!["close".into()],
        };
        args.extend(rest);
        if self.observe && op.is_action() {
            args.push("--observe".to_owned());
        }
        args
    }

    fn config(&self) -> Value {
        json!({
            "observe": self.observe,
            "browser_selection": "AGENT_BROWSER_EXECUTABLE_PATH",
            "state_location": "AGENT_BROWSER_SOCKET_DIR",
            "user_config": "replaced by an empty file through AGENT_BROWSER_CONFIG",
            "stated_timeouts": "--help: default action timeout 25000 ms. None stated for snapshot, eval, or close.",
        })
    }

    fn stated_timeout(&self, op: &Op<'_>) -> Option<Duration> {
        match op {
            Op::ClickSelector { .. }
            | Op::Click { .. }
            | Op::Fill { .. }
            | Op::Check { .. }
            | Op::Press { .. }
            | Op::Open { .. }
            | Op::Goto { .. } => Some(Duration::from_millis(25_000)),
            Op::Snapshot | Op::Eval { .. } | Op::Close => None,
        }
    }

    fn claimed_daemon(&self, session: &str, dirs: &ArmDirs, _open: &Outcome) -> Option<u32> {
        // The daemon writes its process ID beside the session's socket, inside
        // the arm's private state directory.
        let file = Self::socket_dir(dirs).join(format!("{session}.pid"));
        std::fs::read_to_string(file).ok()?.trim().parse().ok()
    }

    fn is_daemon_command(&self, _session: &str, command: &str) -> bool {
        // The daemon is the tool's own binary run with no arguments. The path
        // is compared whole, so a path that contains spaces still matches.
        command.trim() == self.resolved.to_string_lossy()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYWRIGHT_SNAPSHOT: &str = r#"### Snapshot r2
```yaml
- generic [active] [ref=f1e1]:
  - dialog "Cookie preferences" [ref=f1e2]:
    - button "Accept all" [ref=f1e3]
  - button "Disabled action" [disabled] [ref=f1e5]
  - link "Privacy policy" [ref=e12] [cursor=pointer]:
    - /url: /spa.html
```"#;

    const AGENT_BROWSER_SNAPSHOT: &str = r#"- main
  - heading "Create account" [level=1, ref=e1]
  - textbox "Email" [required, ref=e5]
  - checkbox "I accept the terms" [checked=false, ref=e3]
  - button "Create account" [ref=e4]"#;

    fn outcome(stdout: &str) -> Outcome {
        let started = std::time::Instant::now();
        Outcome {
            started,
            ended: started,
            read_failed: false,
            wall: Duration::ZERO,
            eof: Some(Duration::ZERO),
            exit: Some(0),
            timed_out: false,
            stdio_held_open: false,
            unreaped: false,
            stdout: stdout.to_owned(),
            stderr: String::new(),
            stdout_bytes: stdout.len() as u64,
            stderr_bytes: 0,
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    fn dirs(tag: &str) -> ArmDirs {
        ArmDirs::under(
            std::env::temp_dir().join(format!("snap-adapter-{tag}-{}", std::process::id())),
        )
    }

    #[test]
    fn finds_refs_in_both_snapshot_grammars() {
        let pw = |role, name| find_ref(PLAYWRIGHT_SNAPSHOT, role, name);
        assert_eq!(pw("button", "Accept all").as_deref(), Some("f1e3"));
        assert_eq!(pw("button", "Disabled action").as_deref(), Some("f1e5"));
        assert_eq!(pw("link", "Privacy policy").as_deref(), Some("e12"));
        assert_eq!(pw("button", "Missing"), None);

        let ab = |role, name| find_ref(AGENT_BROWSER_SNAPSHOT, role, name);
        assert_eq!(ab("textbox", "Email").as_deref(), Some("e5"));
        // A heading and a button share this name. The role selects the button.
        assert_eq!(ab("button", "Create account").as_deref(), Some("e4"));
        assert_eq!(find_ref("- button \"Go\"\n", "button", "Go"), None);
        assert_eq!(find_ref("- button \"Go\" [ref=]\n", "button", "Go"), None);
    }

    #[test]
    fn playwright_cli_command_lines_and_environment() {
        let tool = PlaywrightCli::new("pw".into(), "/b/chrome".into(), Settle::Zero, None);
        assert_eq!(tool.arm(), "playwright-cli/settle0");
        assert_eq!(tool.role(), Role::Primary);
        assert_eq!(
            tool.args("s1", &Op::Goto { url: "http://x/" }),
            strings(&["-s=s1", "goto", "http://x/"])
        );
        assert_eq!(
            tool.args(
                "s1",
                &Op::Fill {
                    target: "e6",
                    value: "a b"
                }
            ),
            strings(&["-s=s1", "fill", "e6", "a b"])
        );
        assert_eq!(
            tool.args("s1", &Op::Eval { expression: "1+1" }),
            strings(&["-s=s1", "eval", "() => (1+1)"])
        );
        assert_eq!(
            tool.args("s1", &Op::ClickSelector { selector: "#late" }),
            strings(&["-s=s1", "click", "#late"])
        );
        let private = dirs("pwenv");
        let env = tool.env(&private);
        assert!(env.contains(&("PLAYWRIGHT_MCP_TIMEOUT_SETTLE".to_owned(), "0".to_owned())));
        // The session registry is kept inside the run.
        let registry = private
            .state
            .join("playwright")
            .to_string_lossy()
            .into_owned();
        assert!(env.contains(&("PWTEST_DAEMON_SESSION_DIR".to_owned(), registry)));

        let default = PlaywrightCli::new("pw".into(), "/b/chrome".into(), Settle::Default, None);
        assert_eq!(default.arm(), "playwright-cli/default");
        assert!(
            default
                .env(&private)
                .iter()
                .all(|(key, _)| key != "PLAYWRIGHT_MCP_TIMEOUT_SETTLE")
        );
    }

    #[test]
    fn agent_browser_command_lines_and_the_observe_reference_arm() {
        let tool = AgentBrowser::new("ab".into(), "/b/chrome".into(), false, None);
        assert_eq!(
            (tool.arm(), tool.role()),
            ("agent-browser/default", Role::Primary)
        );
        assert_eq!(
            tool.args("s1", &Op::Goto { url: "http://x/" }),
            strings(&["--session", "s1", "open", "http://x/"])
        );
        assert_eq!(
            tool.args("s1", &Op::Check { target: "e3" }),
            strings(&["--session", "s1", "check", "@e3"])
        );

        let observe = AgentBrowser::new("ab".into(), "/b/chrome".into(), true, None);
        assert_eq!(
            (observe.arm(), observe.role()),
            ("agent-browser/observe", Role::Reference)
        );
        assert_eq!(
            observe.args("s1", &Op::Click { target: "e3" }),
            strings(&["--session", "s1", "click", "@e3", "--observe"])
        );
        assert_eq!(
            observe.args("s1", &Op::ClickSelector { selector: "#late" }),
            strings(&["--session", "s1", "click", "#late", "--observe"])
        );
        // Reading commands are unchanged.
        assert_eq!(
            observe.args("s1", &Op::Snapshot),
            strings(&["--session", "s1", "snapshot"])
        );
    }

    #[test]
    fn stated_timeouts_follow_each_tools_documentation() {
        let pw = PlaywrightCli::new("pw".into(), "/b".into(), Settle::Default, None);
        let ab = AgentBrowser::new("ab".into(), "/b".into(), false, None);
        let click = Op::Click { target: "e1" };
        let open = Op::Open { url: "http://x/" };
        assert_eq!(pw.stated_timeout(&click), Some(Duration::from_secs(5)));
        assert_eq!(pw.stated_timeout(&open), Some(Duration::from_secs(60)));
        assert_eq!(pw.stated_timeout(&Op::Eval { expression: "1" }), None);
        assert_eq!(ab.stated_timeout(&click), Some(Duration::from_secs(25)));
        assert_eq!(ab.stated_timeout(&Op::Snapshot), None);
    }

    #[test]
    fn playwright_daemon_is_the_process_its_own_open_reply_names() {
        let tool = PlaywrightCli::new("pw".into(), "/b".into(), Settle::Default, None);
        let open =
            outcome("### Browser `bench1` opened with pid 54052.\n### Ran Playwright code\n");
        assert_eq!(
            tool.claimed_daemon("bench1", &dirs("pw"), &open),
            Some(54052)
        );
        assert_eq!(
            tool.claimed_daemon("bench1", &dirs("pw"), &outcome("no pid here")),
            None
        );

        assert!(tool.is_daemon_command("bench1", "node /x y/cliDaemon.js bench1 --browser=chrome"));
        // A different session of the same tool, started by someone else.
        assert!(!tool.is_daemon_command("bench1", "node /x/cliDaemon.js bench10"));
        assert!(!tool.is_daemon_command("bench1", "node /x/other.js bench1"));
        assert!(!tool.is_daemon_command("bench1", "vim cliDaemon.js"));
    }

    #[test]
    fn agent_browser_daemon_is_the_process_its_own_pid_file_names() {
        let dirs = dirs("ab");
        let tool = AgentBrowser::new("/opt/my tools/ab".into(), "/b".into(), false, None);
        tool.prepare(&dirs).expect("prepare");
        let state = dirs.state.join("agent-browser");
        std::fs::write(state.join("mine.pid"), "4242\n").expect("write");
        // The tool is pointed at the private socket directory and at an empty
        // configuration file, so the user's own configuration is not loaded.
        let env = tool.env(&dirs);
        let value = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            value("AGENT_BROWSER_SOCKET_DIR"),
            Some(state.to_string_lossy().into_owned())
        );
        let config = value("AGENT_BROWSER_CONFIG").expect("config variable");
        assert_eq!(
            std::fs::read_to_string(config).expect("config file").trim(),
            "{}"
        );

        let open = outcome("");
        assert_eq!(tool.claimed_daemon("mine", &dirs, &open), Some(4242));
        // Another session has no pid file, so nothing is claimed for it.
        assert_eq!(tool.claimed_daemon("other", &dirs, &open), None);

        // The whole path is compared, including its space.
        assert!(tool.is_daemon_command("mine", "/opt/my tools/ab"));
        assert!(!tool.is_daemon_command("mine", "/opt/my"));
        assert!(!tool.is_daemon_command("mine", "/opt/my tools/ab --session theirs open x"));
        assert!(!tool.is_daemon_command("mine", "/usr/bin/ab"));
        std::fs::remove_dir_all(&dirs.root).expect("cleanup");
    }

    #[test]
    fn isolated_environment_keeps_the_real_home_and_drops_everything_else() {
        let dirs = ArmDirs::under(PathBuf::from("/tmp/sb-x/a0"));
        let env = isolated_env(&dirs, "/node/bin:/usr/bin");
        let get = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("PATH").as_deref(), Some("/node/bin:/usr/bin"));
        for name in ["TMPDIR", "TMP", "TEMP"] {
            assert_eq!(get(name).map(PathBuf::from), Some(dirs.root.join("t")));
        }
        // A different home would hide the login keychain from the browser on
        // macOS and raise a system dialog, so the caller's home is kept.
        assert_eq!(get("HOME"), std::env::var("HOME").ok());
        // Cargo sets CARGO_MANIFEST_DIR for the test process. Nothing outside
        // the short allowlist may reach a tool.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let allowed = ["PATH", "TMPDIR", "TMP", "TEMP", "LANG", "NO_COLOR"];
        assert!(env.iter().all(|(key, _)| {
            PASSED_THROUGH.contains(&key.as_str()) || allowed.contains(&key.as_str())
        }));
        assert_eq!(dirs.marker(), "/tmp/sb-x/a0/");
        assert_eq!(dirs.state, PathBuf::from("/tmp/sb-x/a0/s"));
        assert_eq!(dirs.work, PathBuf::from("/tmp/sb-x/a0/w"));
    }

    #[test]
    fn op_names_are_stable_and_actions_are_marked() {
        let ops = [
            Op::Open { url: "" },
            Op::Goto { url: "" },
            Op::Snapshot,
            Op::Click { target: "" },
            Op::Fill {
                target: "",
                value: "",
            },
            Op::Check { target: "" },
            Op::Press { key: "" },
            Op::Eval { expression: "" },
            Op::Close,
        ];
        let names: Vec<&str> = ops.iter().map(Op::name).collect();
        assert_eq!(
            names,
            [
                "open", "goto", "snapshot", "click", "fill", "check", "press", "eval", "close"
            ]
        );
        let actions: Vec<&str> = ops
            .iter()
            .filter(|op| op.is_action())
            .map(Op::name)
            .collect();
        assert_eq!(actions, ["click", "fill", "check", "press"]);
    }
}
