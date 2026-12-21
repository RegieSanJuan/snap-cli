//! The seam between the benchmark and the browser CLIs it measures.
//!
//! A [`ToolAdapter`] turns a tool-neutral [`Op`] into one command line for one
//! tool, and knows how to find that tool's daemon. Scenarios are written once
//! against this interface. Adding a tool, including Snap CLI itself, means
//! adding one adapter.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::process::ProcessTable;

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
            Op::Click { .. } => "click",
            Op::Fill { .. } => "fill",
            Op::Check { .. } => "check",
            Op::Press { .. } => "press",
            Op::Eval { .. } => "eval",
            Op::Close => "close",
        }
    }
}

/// Everything the benchmark needs to drive and observe one tool configuration.
pub trait ToolAdapter: Send + Sync {
    /// The tool's name, shared by all of its configurations.
    fn tool(&self) -> &str;

    /// A unique name for this tool configuration, such as `playwright-cli/settle0`.
    fn arm(&self) -> &str;

    /// The executable to run.
    fn program(&self) -> &Path;

    /// Arguments that print the tool's version and do no other work.
    fn version_args(&self) -> Vec<String> {
        vec!["--version".to_owned()]
    }

    /// Environment variables set for every command.
    fn env(&self) -> Vec<(String, String)>;

    /// The arguments for `op` in `session`.
    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String>;

    /// The non-default settings of this arm, recorded with every run.
    fn config(&self) -> Value;

    /// Finds the session's daemon among processes that appeared since `before`.
    fn daemon_pid(&self, session: &str, before: &ProcessTable, now: &ProcessTable) -> Option<u32>;

    /// The tool's documented command for dismissing an open JavaScript dialog,
    /// for tools that do not dismiss dialogs on their own.
    fn dismiss_dialog_args(&self, _session: &str) -> Option<Vec<String>> {
        None
    }

    /// Removes state this arm left outside the benchmark's working directory.
    fn cleanup(&self) {}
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
    arm: String,
}

impl PlaywrightCli {
    /// `program` is the `playwright-cli` launcher. `browser` is the browser
    /// executable every arm shares.
    pub fn new(program: PathBuf, browser: PathBuf, settle: Settle) -> Self {
        let arm = match settle {
            Settle::Default => "playwright-cli/default",
            Settle::Zero => "playwright-cli/settle0",
        };
        Self {
            program,
            browser,
            settle,
            arm: arm.to_owned(),
        }
    }
}

impl ToolAdapter for PlaywrightCli {
    fn tool(&self) -> &str {
        "playwright-cli"
    }

    fn arm(&self) -> &str {
        &self.arm
    }

    fn program(&self) -> &Path {
        &self.program
    }

    fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![(
            "PLAYWRIGHT_MCP_EXECUTABLE_PATH".to_owned(),
            self.browser.to_string_lossy().into_owned(),
        )];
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
            "settle_ms": match self.settle { Settle::Default => Value::from("default (500)"), Settle::Zero => Value::from(0) },
            "browser_selection": "PLAYWRIGHT_MCP_EXECUTABLE_PATH",
        })
    }

    fn dismiss_dialog_args(&self, session: &str) -> Option<Vec<String>> {
        Some(vec![format!("-s={session}"), "dialog-accept".to_owned()])
    }

    fn daemon_pid(&self, session: &str, _before: &ProcessTable, now: &ProcessTable) -> Option<u32> {
        let marker = format!("cliDaemon.js {session}");
        now.find(|info| {
            info.command.contains(&marker)
                && info
                    .command
                    .split_whitespace()
                    .skip_while(|word| !word.ends_with("cliDaemon.js"))
                    .nth(1)
                    == Some(session)
        })
        .map(|(pid, _)| pid)
        .next()
    }
}

/// Vercel Labs' `agent-browser`.
#[derive(Debug, Clone)]
pub struct AgentBrowser {
    program: PathBuf,
    browser: PathBuf,
    namespace: String,
}

impl AgentBrowser {
    /// `namespace` isolates this run's daemon sockets from the user's own
    /// `agent-browser` sessions and is removed by [`ToolAdapter::cleanup`].
    pub fn new(program: PathBuf, browser: PathBuf, namespace: String) -> Self {
        Self {
            program,
            browser,
            namespace,
        }
    }

    fn state_dir(&self) -> Option<PathBuf> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        Some(
            PathBuf::from(home)
                .join(".agent-browser")
                .join("namespaces")
                .join(&self.namespace),
        )
    }
}

impl ToolAdapter for AgentBrowser {
    fn tool(&self) -> &str {
        "agent-browser"
    }

    fn arm(&self) -> &str {
        "agent-browser/default"
    }

    fn program(&self) -> &Path {
        &self.program
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            (
                "AGENT_BROWSER_EXECUTABLE_PATH".to_owned(),
                self.browser.to_string_lossy().into_owned(),
            ),
            ("AGENT_BROWSER_NAMESPACE".to_owned(), self.namespace.clone()),
        ]
    }

    fn args(&self, session: &str, op: &Op<'_>) -> Vec<String> {
        let mut args = vec!["--session".to_owned(), session.to_owned()];
        let at = |target: &str| format!("@{target}");
        let rest: Vec<String> = match *op {
            // `open` both starts the browser and navigates an existing session.
            Op::Open { url } | Op::Goto { url } => vec!["open".into(), url.into()],
            Op::Snapshot => vec!["snapshot".into()],
            Op::Click { target } => vec!["click".into(), at(target)],
            Op::Fill { target, value } => vec!["fill".into(), at(target), value.into()],
            Op::Check { target } => vec!["check".into(), at(target)],
            Op::Press { key } => vec!["press".into(), key.into()],
            Op::Eval { expression } => vec!["eval".into(), expression.into()],
            Op::Close => vec!["close".into()],
        };
        args.extend(rest);
        args
    }

    fn config(&self) -> Value {
        json!({
            "namespace": self.namespace,
            "browser_selection": "AGENT_BROWSER_EXECUTABLE_PATH",
        })
    }

    fn daemon_pid(&self, _session: &str, before: &ProcessTable, now: &ProcessTable) -> Option<u32> {
        // The daemon is the tool's own binary re-executed without the session
        // on its command line, so the only reliable signal is a process of
        // that binary that did not exist before the session was opened.
        let program = std::fs::canonicalize(&self.program).unwrap_or_else(|_| self.program.clone());
        let program = program.to_string_lossy().into_owned();
        now.find(|info| info.command.split_whitespace().next() == Some(program.as_str()))
            .map(|(pid, _)| pid)
            .find(|pid| !before.contains(*pid))
    }

    fn cleanup(&self) {
        // Only the namespace directory this run named is removed. The parent
        // is removed as well when that leaves it empty.
        if let Some(dir) = self.state_dir() {
            let _ = std::fs::remove_dir_all(&dir);
            if let Some(parent) = dir.parent() {
                let _ = std::fs::remove_dir(parent);
            }
        }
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

    #[test]
    fn finds_refs_in_both_snapshot_grammars() {
        let pw = |role, name| find_ref(PLAYWRIGHT_SNAPSHOT, role, name);
        assert_eq!(pw("button", "Accept all").as_deref(), Some("f1e3"));
        assert_eq!(pw("button", "Disabled action").as_deref(), Some("f1e5"));
        assert_eq!(pw("link", "Privacy policy").as_deref(), Some("e12"));
        assert_eq!(pw("button", "Missing"), None);

        let ab = |role, name| find_ref(AGENT_BROWSER_SNAPSHOT, role, name);
        assert_eq!(ab("textbox", "Email").as_deref(), Some("e5"));
        assert_eq!(ab("checkbox", "I accept the terms").as_deref(), Some("e3"));
        // A heading and a button share this name. The role selects the button.
        assert_eq!(ab("button", "Create account").as_deref(), Some("e4"));
    }

    #[test]
    fn ignores_lines_without_a_ref() {
        assert_eq!(find_ref("- button \"Go\"\n", "button", "Go"), None);
        assert_eq!(find_ref("- button \"Go\" [ref=]\n", "button", "Go"), None);
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn playwright_cli_command_lines() {
        let tool = PlaywrightCli::new("pw".into(), "/b/chrome".into(), Settle::Zero);
        assert_eq!(tool.arm(), "playwright-cli/settle0");
        assert_eq!(
            tool.args("s1", &Op::Open { url: "http://x/" }),
            strings(&["-s=s1", "open", "http://x/"])
        );
        assert_eq!(
            tool.args("s1", &Op::Goto { url: "http://x/" }),
            strings(&["-s=s1", "goto", "http://x/"])
        );
        assert_eq!(
            tool.args("s1", &Op::Click { target: "f1e3" }),
            strings(&["-s=s1", "click", "f1e3"])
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
        assert!(
            tool.env()
                .contains(&("PLAYWRIGHT_MCP_TIMEOUT_SETTLE".to_owned(), "0".to_owned()))
        );
        assert!(tool.env().contains(&(
            "PLAYWRIGHT_MCP_EXECUTABLE_PATH".to_owned(),
            "/b/chrome".to_owned()
        )));

        let default = PlaywrightCli::new("pw".into(), "/b/chrome".into(), Settle::Default);
        assert_eq!(default.arm(), "playwright-cli/default");
        assert!(
            default
                .env()
                .iter()
                .all(|(key, _)| key != "PLAYWRIGHT_MCP_TIMEOUT_SETTLE")
        );
    }

    #[test]
    fn agent_browser_command_lines() {
        let tool = AgentBrowser::new("ab".into(), "/b/chrome".into(), "ns".into());
        assert_eq!(
            tool.args("s1", &Op::Goto { url: "http://x/" }),
            strings(&["--session", "s1", "open", "http://x/"])
        );
        assert_eq!(
            tool.args("s1", &Op::Check { target: "e3" }),
            strings(&["--session", "s1", "check", "@e3"])
        );
        assert_eq!(
            tool.args("s1", &Op::Eval { expression: "1+1" }),
            strings(&["--session", "s1", "eval", "1+1"])
        );
        assert_eq!(
            tool.args("s1", &Op::Close),
            strings(&["--session", "s1", "close"])
        );
        assert!(
            tool.env()
                .contains(&("AGENT_BROWSER_NAMESPACE".to_owned(), "ns".to_owned()))
        );
    }

    #[test]
    fn playwright_daemon_is_matched_by_exact_session_name() {
        let table = ProcessTable::parse(
            "  10 1 100 node /x/cliDaemon.js bench1 --browser=chrome\n  11 1 100 node /x/cliDaemon.js bench10\n  12 1 100 node /x/other.js bench1\n",
        );
        let tool = PlaywrightCli::new("pw".into(), "/b/chrome".into(), Settle::Default);
        let empty = ProcessTable::default();
        assert_eq!(tool.daemon_pid("bench1", &empty, &table), Some(10));
        assert_eq!(tool.daemon_pid("bench10", &empty, &table), Some(11));
        assert_eq!(tool.daemon_pid("bench", &empty, &table), None);
    }

    #[test]
    fn agent_browser_daemon_is_the_new_process_of_its_binary() {
        let before = ProcessTable::parse("  20 1 100 /t/ab\n");
        let now =
            ProcessTable::parse("  20 1 100 /t/ab\n  21 1 100 /t/ab\n  22 21 900 /b/chrome\n");
        let tool = AgentBrowser::new("/t/ab".into(), "/b/chrome".into(), "ns".into());
        assert_eq!(tool.daemon_pid("any", &before, &now), Some(21));
        assert_eq!(tool.daemon_pid("any", &now, &now), None);
    }

    #[test]
    fn op_names_are_stable() {
        let names: Vec<&str> = [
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
        ]
        .iter()
        .map(Op::name)
        .collect();
        assert_eq!(
            names,
            [
                "open", "goto", "snapshot", "click", "fill", "check", "press", "eval", "close"
            ]
        );
    }
}
