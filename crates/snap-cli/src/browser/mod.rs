//! Discovery and ownership of an isolated Chromium-family process and profile.
// The daemon and CDP callers land in subsequent Phase 1 issues.
#![allow(dead_code)]

mod discover;
mod profile;

#[allow(unused_imports)]
pub(crate) use discover::{BrowserExe, BrowserKind, DiscoverOpts, DiscoveryError, discover};

use crate::platform::{KillOutcome, ProcessTree, wait_until};
use profile::Profile;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PHASE_LIMIT: Duration = Duration::from_secs(2);
const LAUNCH_LIMIT: Duration = Duration::from_secs(20);
const MAX_ENDPOINT_FILE: usize = 1024;

pub(crate) struct LaunchOpts<'a> {
    pub(crate) headed: bool,
    pub(crate) viewport: Option<(u32, u32)>,
    pub(crate) session: &'a str,
}

pub(crate) struct DevToolsEndpoint {
    addr: SocketAddrV4,
    path: String,
}

impl DevToolsEndpoint {
    pub(crate) fn addr(&self) -> SocketAddrV4 {
        self.addr
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid DevToolsActivePort file",
            )
        };
        if bytes.len() > MAX_ENDPOINT_FILE {
            return Err(invalid());
        }
        let mut lines = std::str::from_utf8(bytes).map_err(|_| invalid())?.lines();
        let port = lines.next().ok_or_else(invalid)?;
        let path = lines.next().ok_or_else(invalid)?;
        let id = path
            .strip_prefix("/devtools/browser/")
            .ok_or_else(invalid)?;
        if lines.next().is_some()
            || !port.bytes().all(|byte| byte.is_ascii_digit())
            || !browser_guid(id)
        {
            return Err(invalid());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(invalid)?;
        Ok(Self {
            addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            path: path.to_owned(),
        })
    }
}

fn browser_guid(id: &str) -> bool {
    // Chromium writes a UUID without a trailing newline. Its shape lets
    // us distinguish a complete endpoint from an interrupted write.
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

impl fmt::Debug for DevToolsEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevToolsEndpoint").finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) enum LaunchFailure {
    Discovery(DiscoveryError),
    Profile(io::Error),
    Spawn(io::Error),
    Readiness(io::Error),
    RootExited,
    ReadinessTimeout { invalid_file: bool },
}

#[derive(Debug)]
pub(crate) struct LaunchError {
    pub(crate) failure: LaunchFailure,
    pub(crate) cleanup: Option<Box<FailedLaunchCleanup>>,
}

#[derive(Debug)]
pub(crate) struct FailedLaunchCleanup {
    pub(crate) report: ShutdownReport,
    pub(crate) profile_path: PathBuf,
    /// A recovery candidate. Verify the session marker and process identity.
    pub(crate) browser_pid: Option<u32>,
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.failure {
            LaunchFailure::Discovery(error) => error.fmt(f),
            LaunchFailure::Profile(error) => {
                write!(f, "could not create isolated browser profile: {error}")
            }
            LaunchFailure::Spawn(error) => write!(f, "could not spawn browser: {error}"),
            LaunchFailure::Readiness(error) => {
                write!(f, "could not check browser readiness: {error}")
            }
            LaunchFailure::RootExited => f.write_str("browser exited before readiness"),
            LaunchFailure::ReadinessTimeout { invalid_file: true } => f.write_str(
                "browser launch deadline expired with an invalid DevToolsActivePort file",
            ),
            LaunchFailure::ReadinessTimeout {
                invalid_file: false,
            } => f.write_str("browser launch deadline expired waiting for DevToolsActivePort"),
        }?;
        if self.cleanup.is_some() {
            f.write_str("; browser cleanup incomplete")?;
        }
        Ok(())
    }
}

impl std::error::Error for LaunchError {}

pub(crate) struct LaunchedBrowser {
    tree: Option<ProcessTree>,
    profile: Profile,
    endpoint: DevToolsEndpoint,
    shutdown_started: bool,
}

#[derive(Debug)]
pub(crate) struct ShutdownReport {
    pub(crate) close: Option<io::Result<()>>,
    pub(crate) root_exited_before_escalation: bool,
    pub(crate) process: io::Result<KillOutcome>,
    /// `None` means removal was deferred until process exit can be confirmed.
    pub(crate) profile: Option<io::Result<()>>,
}

impl ShutdownReport {
    fn cleanup_complete(&self) -> bool {
        matches!(self.process, Ok(outcome) if outcome != KillOutcome::Incomplete)
            && matches!(self.profile, Some(Ok(())))
    }
}

/// Blocking startup. On Linux call from the long-lived daemon main thread,
/// since the kernel ties the browser's parent-death signal to that thread.
/// Schedule this outside active polling of the single-threaded daemon runtime.
pub(crate) fn launch(
    exe: &BrowserExe,
    opts: &LaunchOpts<'_>,
    deadline: Instant,
) -> Result<LaunchedBrowser, LaunchError> {
    let home = env::var_os("HOME");
    let deadline = deadline.min(Instant::now() + LAUNCH_LIMIT);
    let parent = exe
        .profile_parent(home.as_deref().map(Path::new))
        .map_err(profile_error)?;
    launch_in(
        exe,
        opts,
        &parent,
        no_sandbox_enabled(env::var_os("SNAP_NO_SANDBOX").as_deref()),
        deadline,
    )
}

fn profile_error(error: io::Error) -> LaunchError {
    LaunchError {
        failure: LaunchFailure::Profile(error),
        cleanup: None,
    }
}

fn launch_in(
    exe: &BrowserExe,
    opts: &LaunchOpts<'_>,
    parent: &Path,
    no_sandbox: bool,
    deadline: Instant,
) -> Result<LaunchedBrowser, LaunchError> {
    let timeout = || LaunchError {
        failure: LaunchFailure::ReadinessTimeout {
            invalid_file: false,
        },
        cleanup: None,
    };
    let now = Instant::now();
    if now >= deadline {
        return Err(timeout());
    }
    let ready_by = readiness_deadline(now, deadline);
    fs::create_dir_all(parent).map_err(profile_error)?;
    let mut profile = Profile::create(parent).map_err(profile_error)?;
    if Instant::now() >= ready_by {
        return Err(rollback(timeout().failure, None, &mut profile, deadline));
    }
    let mut command = Command::new(exe.path());
    command
        .args(launch_args(opts, profile.path(), no_sandbox))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if no_sandbox {
        eprintln!("Warning: SNAP_NO_SANDBOX=1 disables the browser sandbox.");
    }
    let tree = match ProcessTree::spawn(command, deadline) {
        Ok(tree) => tree,
        Err(error) => {
            return Err(rollback(
                LaunchFailure::Spawn(error),
                None,
                &mut profile,
                deadline,
            ));
        }
    };
    match wait_for_endpoint(&tree, profile.path(), ready_by) {
        Ok(endpoint) => Ok(LaunchedBrowser {
            tree: Some(tree),
            profile,
            endpoint,
            shutdown_started: false,
        }),
        Err(failure) => Err(rollback(failure, Some(tree), &mut profile, deadline)),
    }
}

fn readiness_deadline(now: Instant, deadline: Instant) -> Instant {
    deadline - (deadline.saturating_duration_since(now) / 3).min(PHASE_LIMIT)
}

fn no_sandbox_enabled(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

fn launch_args(opts: &LaunchOpts<'_>, profile: &Path, no_sandbox: bool) -> Vec<OsString> {
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(profile);
    let mut args = vec![
        profile_arg,
        format!("--snap-cli-session={}", opts.session).into(),
    ];
    args.extend(
        [
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-extensions",
            "--disable-sync",
            "--metrics-recording-only",
        ]
        .map(OsString::from),
    );
    if !opts.headed {
        args.push("--headless".into());
    }
    let (width, height) = opts.viewport.unwrap_or((1280, 720));
    args.push(format!("--window-size={width},{height}").into());
    if no_sandbox {
        args.push("--no-sandbox".into());
    }
    args.push("about:blank".into());
    args
}

fn wait_for_endpoint(
    tree: &ProcessTree,
    profile: &Path,
    deadline: Instant,
) -> Result<DevToolsEndpoint, LaunchFailure> {
    let file = profile.join("DevToolsActivePort");
    let mut invalid_file = false;
    loop {
        if Instant::now() >= deadline {
            return Err(LaunchFailure::ReadinessTimeout { invalid_file });
        }
        if tree.root_exited().map_err(LaunchFailure::Readiness)? {
            return Err(LaunchFailure::RootExited);
        }
        match read_endpoint(&file) {
            Ok(Some(endpoint)) if Instant::now() < deadline => return Ok(endpoint),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => invalid_file = true,
            Err(error) => return Err(LaunchFailure::Readiness(error)),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

fn read_endpoint(path: &Path) -> io::Result<Option<DevToolsEndpoint>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let read = || -> io::Result<DevToolsEndpoint> {
        let invalid_type = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "DevToolsActivePort must be a regular file",
            )
        };
        if !regular_endpoint_file(&fs::symlink_metadata(path)?) {
            return Err(invalid_type());
        }
        let file = options.open(path)?;
        if !regular_endpoint_file(&file.metadata()?) {
            return Err(invalid_type());
        }
        let mut contents = Vec::new();
        file.take((MAX_ENDPOINT_FILE + 1) as u64)
            .read_to_end(&mut contents)?;
        DevToolsEndpoint::parse(&contents)
    };
    match read() {
        Ok(endpoint) => Ok(Some(endpoint)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        #[cfg(windows)]
        Err(error)
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn regular_endpoint_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

impl LaunchedBrowser {
    pub(crate) fn endpoint(&self) -> &DevToolsEndpoint {
        &self.endpoint
    }

    pub(crate) fn profile_path(&self) -> &Path {
        self.profile.path()
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.tree.as_ref().map(ProcessTree::pid)
    }

    /// The async close callback and root-exit observation share the first
    /// third of the remaining time, capped at two seconds. The caller must
    /// enforce the callback deadline for its CDP I/O.
    ///
    /// Root polling, process teardown and profile removal block the polling
    /// thread. Stop accepting requests and drain or cancel in-flight work
    /// before polling this future on a single-threaded daemon runtime.
    /// Retry incomplete cleanup explicitly with a fresh deadline.
    pub(crate) async fn shutdown(
        &mut self,
        deadline: Instant,
        close: impl AsyncFnOnce(&DevToolsEndpoint, Instant) -> io::Result<()>,
    ) -> ShutdownReport {
        let now = Instant::now();
        let phase = (deadline.saturating_duration_since(now) / 3).min(PHASE_LIMIT);
        let graceful_tree = self.tree.as_ref().filter(|tree| {
            !self.shutdown_started && !phase.is_zero() && matches!(tree.root_exited(), Ok(false))
        });
        self.shutdown_started = true;
        let close_deadline = now + phase;
        let (close_result, root_exited) = if let Some(tree) = graceful_tree {
            let result = close(&self.endpoint, close_deadline).await;
            let exited = matches!(wait_until(close_deadline, || tree.root_exited()), Ok(true));
            (Some(result), exited)
        } else {
            (None, false)
        };
        let mut report = cleanup(
            &mut self.tree,
            &mut self.profile,
            deadline.min(now + phase * 2),
            deadline,
        );
        report.close = close_result;
        report.root_exited_before_escalation = root_exited;
        report
    }
}

impl Drop for LaunchedBrowser {
    fn drop(&mut self) {
        // Emergency termination and an immediate check only. If the tree
        // cannot be verified now, leave the profile for stale-state recovery.
        let now = Instant::now();
        let report = cleanup(&mut self.tree, &mut self.profile, now, now);
        if report.profile.is_none() {
            self.profile.preserve();
        }
    }
}

fn rollback(
    failure: LaunchFailure,
    mut tree: Option<ProcessTree>,
    profile: &mut Profile,
    deadline: Instant,
) -> LaunchError {
    // Preserve part of the remaining caller budget for profile cleanup.
    // ProcessTree still requests hard termination with a due deadline.
    let now = Instant::now();
    let process_deadline =
        deadline.min(now + (deadline.saturating_duration_since(now) / 2).min(PHASE_LIMIT));
    let browser_pid = tree.as_ref().map(ProcessTree::pid);
    let report = cleanup(&mut tree, profile, process_deadline, deadline);
    let cleanup = (!report.cleanup_complete()).then(|| {
        profile.preserve();
        Box::new(FailedLaunchCleanup {
            report,
            profile_path: profile.path().to_owned(),
            browser_pid,
        })
    });
    LaunchError { failure, cleanup }
}

fn cleanup(
    tree: &mut Option<ProcessTree>,
    profile: &mut Profile,
    process_deadline: Instant,
    profile_deadline: Instant,
) -> ShutdownReport {
    let process = tree
        .as_mut()
        .map_or(Ok(KillOutcome::AlreadyExited), |tree| {
            tree.kill(process_deadline)
        });
    let profile = if matches!(process, Ok(outcome) if outcome != KillOutcome::Incomplete) {
        *tree = None;
        Some(profile.remove(profile_deadline))
    } else {
        None
    };
    ShutdownReport {
        close: None,
        root_exited_before_escalation: false,
        process,
        profile,
    }
}

#[cfg(test)]
mod tests;
