# ADR 0003 — Browser process containment and teardown

- **Date** 2026-12-05
- **Status** Accepted

## Context

The detached daemon needs to shut down a browser and its descendants within a caller-supplied deadline. On Windows it must remain alive after termination to clean up the profile. The [P0-04 spike](0001-cdp-client.md) tested a suspended browser assigned to a private Job and observed its descendants exit after the controller was killed. [P1-04, issue #8](https://github.com/RegieSanJuan/snap-cli/issues/8) adopts per-browser containment.

## Options

A Job containing the daemon and browser covers the startup window, but `TerminateJobObject` would also terminate the daemon before profile cleanup. Nesting a browser Job inside a daemon-owned Job keeps the daemon out of browser teardown and adds an assignment and compatibility dependency. A separate Job for each browser keeps containment and teardown under the same handle, with a crash window before assignment.

## Decision

On Windows, the daemon creates an unnamed, non-inheritable Job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. It starts the browser suspended, assigns it to the Job, and resumes its primary thread. On assignment failure, it terminates the suspended process through the process handle. On resume failure, it terminates the assigned Job. Both rollback paths use the launch caller's absolute deadline to confirm cleanup. Once the caller attempts `Browser.close`, platform teardown terminates the Job and polls its active process count within the teardown deadline.

On Unix, the browser starts in a private process group. The platform layer keeps exclusive ownership of the root's wait status until all group signals have been sent. This pins the group's numeric identity during `SIGTERM` and `SIGKILL`. The Linux root also arms `PR_SET_PDEATHSIG(SIGKILL)` from the daemon's main thread and checks for reparenting immediately afterward.

## Consequences

- On Windows, loss of the sole Job handle after assignment triggers kernel cleanup. A daemon crash between suspended creation and assignment can leave a suspended browser root. Launch must include `--snap-cli-session=<name>` in the initial command line so the session layer can verify stale candidates. If the crash precedes PID persistence, a reaper that reads only the saved PID cannot find this root. The session and daemon integration owns recovery of matching candidates before profile removal.
- Linux parent-death signaling covers the browser root. On macOS, stale recovery after a daemon crash depends on marker verification. On both systems, group teardown covers processes that stay in the browser group. An unreaped descendant or reused group ID can produce an `Incomplete` result after the root is reaped.
- A Windows daemon that cannot break away remains in the enclosing Job. The platform reports partial detachment so the client can surface that condition. Browser containment still requires the browser Job assignment to succeed.
