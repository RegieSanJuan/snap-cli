use super::*;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, DETACHED_PROCESS,
    GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SUSPEND_RESUME,
};

pub(super) fn spawn_daemon(mut cmd: Command) -> io::Result<(Child, Detachment)> {
    // Command supplies fresh stdio handles. Stop CreateProcess from also
    // copying the short-lived client's original agent-pipe handles.
    for slot in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: standard handles remain installed in the client. This only
        // changes their inheritance attribute, and skips missing descriptors.
        unsafe {
            let handle = GetStdHandle(slot);
            if valid(handle) {
                check(SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0))?;
            }
        }
    }

    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    match cmd
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Ok(child) => Ok((child, Detachment::Full)),
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            Ok((cmd.creation_flags(flags).spawn()?, Detachment::Partial))
        }
        Err(error) => Err(error),
    }
}

pub(super) fn open_null() -> io::Result<File> {
    File::options().write(true).open("NUL")
}

pub(super) fn redirect_stdout(null: File) -> io::Result<()> {
    // SAFETY: the daemon owns its private stdout pipe and is still single-
    // threaded for stdout. Transfer NUL to the standard slot only on success,
    // then close the original pipe to deliver EOF.
    unsafe {
        let old = GetStdHandle(STD_OUTPUT_HANDLE);
        check(SetStdHandle(STD_OUTPUT_HANDLE, null.as_raw_handle()))?;
        let _ = null.into_raw_handle();
        if valid(old) {
            check(CloseHandle(old))?;
        }
    }
    Ok(())
}

pub(super) struct Tree {
    child: Child,
    job: OwnedHandle,
    termination: Option<KillOutcome>,
}

impl Tree {
    pub(super) fn spawn(mut cmd: Command, rollback_deadline: Instant) -> io::Result<Self> {
        let job = new_job()?;
        let child = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
        let mut tree = Self {
            child,
            job,
            termination: None,
        };
        // SAFETY: both handles are live and owned by this tree. No child code
        // runs before assignment. A daemon crash between spawn and assignment
        // can leave a suspended root for the marker-verified stale reaper.
        let assigned = unsafe {
            check(AssignProcessToJobObject(
                tree.job.as_raw_handle(),
                tree.child.as_raw_handle(),
            ))
        };
        if let Err(error) = assigned {
            // The unassigned process is still suspended. Kill via its own
            // handle, and use the caller's deadline to confirm rollback.
            let cleanup = tree.child.kill().and_then(|()| {
                wait_until(rollback_deadline, || Ok(tree.child.try_wait()?.is_some()))
            });
            return Err(rollback_error(error, cleanup));
        }
        if let Err(error) = resume_primary_thread(tree.pid()) {
            let cleanup = tree
                .kill(rollback_deadline)
                .map(|outcome| outcome != KillOutcome::Incomplete);
            return Err(rollback_error(error, cleanup));
        }
        Ok(tree)
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn root_exited(&self) -> io::Result<bool> {
        has_exited(&self.child)
    }

    pub(super) fn kill(&mut self, deadline: Instant) -> io::Result<KillOutcome> {
        if self.termination.is_none() {
            self.termination = Some(if self.empty()? {
                KillOutcome::AlreadyExited
            } else {
                // SAFETY: this Job is private to the spawned browser tree.
                check(unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) })?;
                KillOutcome::Killed
            });
        }
        if wait_until(deadline, || self.empty())? {
            Ok(self
                .termination
                .expect("termination recorded before waiting"))
        } else {
            Ok(KillOutcome::Incomplete)
        }
    }

    fn empty(&self) -> io::Result<bool> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the output buffer matches the requested accounting class.
        check(unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        })?;
        Ok(info.ActiveProcesses == 0)
    }

    #[cfg(test)]
    pub(super) fn open_member(&self, pid: u32) -> io::Result<OwnedHandle> {
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;

        let process = open_for_exit_test(pid)?;
        // SAFETY: both handles are live and member is a writable BOOL.
        unsafe {
            let mut member = 0;
            check(IsProcessInJob(
                process.as_raw_handle(),
                self.job.as_raw_handle(),
                &mut member,
            ))?;
            if member == 0 {
                return Err(io::Error::other("child is outside the browser Job"));
            }
            Ok(process)
        }
    }
}
// Dropping Tree closes the sole, non-inherited Job handle. The kernel kills
// its members without waiting, including when the entire daemon is killed.

#[cfg(test)]
pub(super) fn open_for_exit_test(pid: u32) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    // SAFETY: only read/wait rights for a PID reported by a test helper.
    unsafe {
        own(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        ))
    }
}

fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: null attributes make the Job handle non-inheritable, and a
    // null name creates a private Job. The size and pointer match the class.
    unsafe {
        let job = own(CreateJobObjectW(null(), null()))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ))?;
        Ok(job)
    }
}

fn resume_primary_thread(pid: u32) -> io::Result<()> {
    // Command keeps the process handle but closes the primary thread handle.
    // SAFETY: the snapshot is owned, entries have the required size, and the
    // primary thread is the only thread before this process executes code.
    unsafe {
        let snapshot = own(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        check(Thread32First(snapshot.as_raw_handle(), &mut entry))?;
        loop {
            if entry.th32OwnerProcessID == pid {
                let thread = own(OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    entry.th32ThreadID,
                ))?;
                // Validate ownership again in case the thread ID changed between
                // the snapshot and OpenThread. The process handle pins its PID.
                if GetProcessIdOfThread(thread.as_raw_handle()) == pid {
                    return match ResumeThread(thread.as_raw_handle()) {
                        1 => Ok(()),
                        u32::MAX => Err(io::Error::last_os_error()),
                        _ => Err(io::Error::other("unexpected primary-thread suspend count")),
                    };
                }
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            if Thread32Next(snapshot.as_raw_handle(), &mut entry) == 0 {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "suspended primary thread not found",
                    ))
                } else {
                    Err(error)
                };
            }
        }
    }
}

pub(super) fn has_exited(handle: &impl AsRawHandle) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    // SAFETY: the borrowed process handle is live. Zero requests a poll.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn rollback_error(original: io::Error, cleanup: io::Result<bool>) -> io::Error {
    match cleanup {
        Ok(true) => original,
        Ok(false) => io::Error::other(format!("{original}; child rollback deadline expired")),
        Err(error) => io::Error::other(format!("{original}; child rollback failed: {error}")),
    }
}

fn valid(handle: HANDLE) -> bool {
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}

unsafe fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if !valid(handle) {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers pass only freshly acquired handles and transfer ownership.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
