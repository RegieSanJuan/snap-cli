//! Daemon detachment and browser-process containment.
#![allow(unsafe_code)]
// The client, browser and daemon callers land in subsequent Phase 1 issues.
#![cfg_attr(not(test), allow(dead_code))]

use std::fs::File;
use std::io::{self, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_browser;
#[cfg(windows)]
pub(crate) use windows_browser::{
    browser_app_paths, browser_product_name, create_private_dir, profile_nonce,
    transient_profile_lock,
};

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Detachment {
    Full,
    #[cfg(windows)]
    Partial,
}

pub(crate) struct DetachedChild {
    pub(crate) pid: u32,
    pub(crate) ready: ChildStdout,
    pub(crate) detachment: Detachment,
}

/// For the short-lived client. The caller owns the deadline for reading `ready`.
pub(crate) fn spawn_detached(mut cmd: Command, log: File) -> io::Result<DetachedChild> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(log);
    let (mut child, detachment) = os::spawn_daemon(cmd)?;
    Ok(DetachedChild {
        pid: child.id(),
        ready: child.stdout.take().expect("stdout configured to be piped"),
        detachment,
    })
}

/// The daemon calls this once, before spawning children or starting stdout writers.
/// Send one short readiness line to the waiting client, then give it EOF.
pub(crate) fn release_readiness_pipe(line: &[u8]) -> io::Result<()> {
    let null = os::open_null()?;
    let mut stdout = io::stdout().lock();
    let written = stdout.write_all(line).and_then(|()| stdout.flush());
    let redirected = os::redirect_stdout(null);
    written.and(redirected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillOutcome {
    AlreadyExited,
    #[cfg(unix)]
    Exited,
    Killed,
    Incomplete,
}

pub(crate) struct ProcessTree(os::Tree);

impl ProcessTree {
    /// Call from the long-lived daemon main thread. On Linux the kernel
    /// delivers the parent-death signal when the spawning thread exits.
    /// `rollback_deadline` bounds cleanup if Windows containment setup fails.
    pub(crate) fn spawn(cmd: Command, rollback_deadline: Instant) -> io::Result<Self> {
        os::Tree::spawn(cmd, rollback_deadline).map(Self)
    }

    pub(crate) fn pid(&self) -> u32 {
        self.0.pid()
    }

    pub(crate) fn root_exited(&self) -> io::Result<bool> {
        self.0.root_exited()
    }

    /// Call after the application's graceful close attempt. All polls share
    /// this absolute deadline. A due deadline still permits a hard-kill request
    /// without waiting. Keep the tree to retry verification after `Incomplete`.
    /// On Windows, success means the Job reports zero active processes. An
    /// individual process handle can signal after that accounting update.
    pub(crate) fn kill(&mut self, deadline: Instant) -> io::Result<KillOutcome> {
        self.0.kill(deadline)
    }

    #[cfg(all(test, windows))]
    fn open_member(&self, pid: u32) -> io::Result<std::os::windows::io::OwnedHandle> {
        self.0.open_member(pid)
    }
}

pub(crate) fn wait_until(
    deadline: Instant,
    mut ready: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    loop {
        if ready()? {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests;
