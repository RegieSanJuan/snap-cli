use super::*;
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;

pub(super) fn spawn_daemon(mut cmd: Command) -> io::Result<(Child, Detachment)> {
    let max_fd = fd_sweep_limit()?;
    // SAFETY: setsid and the descriptor sweep use only fork-safe syscalls
    // and captured scalars. Keep std's exec-error pipe open until exec.
    unsafe {
        cmd.pre_exec(move || {
            cvt(libc::setsid())?;
            mark_close_on_exec(max_fd)
        });
    }
    Ok((cmd.spawn()?, Detachment::Full))
}

fn fd_sweep_limit() -> io::Result<libc::c_int> {
    let mut limits = MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: getrlimit fills the correctly sized output on success.
    let limits = unsafe {
        cvt(libc::getrlimit(libc::RLIMIT_NOFILE, limits.as_mut_ptr()))?;
        limits.assume_init()
    };
    // Existing descriptors can outlive a lowered limit. Collect the current
    // high-water mark as well as the limit for concurrently opened FDs.
    #[cfg(target_os = "linux")]
    let directory = "/proc/self/fd";
    #[cfg(not(target_os = "linux"))]
    let directory = "/dev/fd";
    let highest_open = std::fs::read_dir(directory).and_then(|entries| {
        let mut highest = 2;
        for entry in entries {
            if let Ok(fd) = entry?.file_name().to_string_lossy().parse::<libc::c_int>() {
                highest = highest.max(fd);
            }
        }
        Ok(highest)
    });
    #[cfg(not(target_os = "linux"))]
    let highest_open = highest_open?;
    // A Linux close_range call below handles the full descriptor space even
    // when procfs is absent. If the fallback is needed, require a usable bound.
    #[cfg(target_os = "linux")]
    let highest_open = highest_open.unwrap_or(-1);
    let limit = limits.rlim_cur.min(libc::c_int::MAX as libc::rlim_t) as libc::c_int;
    Ok(
        if highest_open < 0 || limits.rlim_cur == libc::RLIM_INFINITY {
            -1
        } else {
            limit.max(highest_open.saturating_add(1))
        },
    )
}

fn mark_close_on_exec(max_fd: libc::c_int) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: close_range takes scalar arguments. CLOEXEC preserves the
        // child's exec-error pipe, and the range covers every fd above stdio.
        let result = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3_u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if result == 0 {
            return Ok(());
        }
    }
    if max_fd < 0 {
        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
    }
    for fd in 3..max_fd {
        loop {
            // SAFETY: fcntl supports testing raw descriptor numbers. An
            // unpopulated slot yields EBADF, with no Rust fd reference formed.
            let result = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            if result != -1 {
                break;
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EBADF) => break,
                Some(libc::EINTR) => continue,
                _ => return Err(error),
            }
        }
    }
    Ok(())
}

pub(super) fn open_null() -> io::Result<File> {
    File::options().write(true).open("/dev/null")
}

pub(super) fn redirect_stdout(null: File) -> io::Result<()> {
    // SAFETY: the File keeps its fd valid and dup2 replaces stdout atomically.
    cvt(unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) })
}

pub(super) struct Tree {
    child: Child,
    group: libc::pid_t,
    reaped: bool,
    termination: Option<KillOutcome>,
    confirmed: bool,
}

impl Tree {
    pub(super) fn spawn(mut cmd: Command, _rollback_deadline: Instant) -> io::Result<Self> {
        cmd.process_group(0);
        #[cfg(target_os = "linux")]
        {
            // SAFETY: getpid takes no arguments. The pre_exec closure uses only
            // fork-safe system calls and checks the parent after arming prctl.
            unsafe {
                let parent = libc::getpid();
                cmd.pre_exec(move || {
                    cvt(libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL as libc::c_ulong,
                        0_usize,
                        0_usize,
                        0_usize,
                    ))?;
                    if libc::getppid() != parent {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
        }
        let child = cmd.spawn()?;
        Ok(Self {
            group: child.id() as libc::pid_t,
            child,
            reaped: false,
            termination: None,
            confirmed: false,
        })
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn root_exited(&self) -> io::Result<bool> {
        if self.reaped {
            return Ok(true);
        }
        // SAFETY: siginfo is writable and zeroed for the WNOHANG case.
        // WNOWAIT keeps our exclusive child wait status and pins its PID.
        unsafe {
            let mut status: libc::siginfo_t = std::mem::zeroed();
            let result = libc::waitid(
                libc::P_PID,
                self.group as libc::id_t,
                &mut status,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            cvt(result)?;
            Ok(status.si_pid() != 0)
        }
    }

    pub(super) fn kill(&mut self, deadline: Instant) -> io::Result<KillOutcome> {
        if self.termination.is_none() {
            let now = Instant::now();
            // Reserve part of the caller's remaining budget for SIGKILL and reap.
            let term_until =
                now + (deadline.saturating_duration_since(now) / 2).min(Duration::from_secs(2));
            let outcome = if self.root_exited()? {
                KillOutcome::AlreadyExited
            } else if now < deadline {
                self.signal_group(libc::SIGTERM)?;
                if wait_until(term_until, || self.root_exited())? {
                    KillOutcome::Exited
                } else {
                    KillOutcome::Killed
                }
            } else {
                KillOutcome::Killed
            };
            // Sweep descendants even when the root exited gracefully.
            self.signal_group(libc::SIGKILL)?;
            self.termination = Some(outcome);
        }

        if !wait_until(deadline, || self.reap_root())? {
            return Ok(KillOutcome::Incomplete);
        }
        // Once reaped, only a read-only probe is safe. A recycled group or
        // unreaped descendant zombie can yield a conservative Incomplete.
        if !self.confirmed && !wait_until(deadline, || self.group_gone())? {
            return Ok(KillOutcome::Incomplete);
        }
        self.confirmed = true;
        Ok(self
            .termination
            .expect("termination recorded before waiting"))
    }

    fn reap_root(&mut self) -> io::Result<bool> {
        if !self.reaped {
            self.reaped = self.child.try_wait()?.is_some();
        }
        Ok(self.reaped)
    }

    fn signal_group(&self, signal: libc::c_int) -> io::Result<()> {
        debug_assert!(!self.reaped);
        group_signal(self.group, signal).map(|_| ())
    }

    fn group_gone(&self) -> io::Result<bool> {
        group_signal(self.group, 0)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // Do not signal if wait ownership has been lost, or the root was reaped.
        if !self.reaped && self.root_exited().is_ok() {
            let _ = self.signal_group(libc::SIGKILL);
            let _ = self.reap_root();
        }
    }
}

fn group_signal(group: libc::pid_t, signal: libc::c_int) -> io::Result<bool> {
    // SAFETY: group comes from a spawned child. Real signals are sent while
    // the group's original leader still pins its ID. Zero only probes.
    if unsafe { libc::killpg(group, signal) } == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(true),
        // Darwin also returns EPERM for zombie-only groups. Let the caller
        // reap the root and keep polling for ESRCH. A genuinely inaccessible
        // group will remain unverified and yield Incomplete at the deadline.
        #[cfg(target_os = "macos")]
        Some(libc::EPERM) => Ok(false),
        _ => Err(error),
    }
}

fn cvt(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn test_process_exited(pid: u32) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        // A dead orphan can remain a zombie until its adopter collects it.
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => Ok(stat
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z'))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: signal zero does not change the state of any process.
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        Ok(result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
    }
}
