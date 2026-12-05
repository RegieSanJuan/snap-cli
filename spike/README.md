# P0-04 Chromium platform evidence

This disposable harness uses the host's installed Chromium-family browser, Python 3.9 or newer, and Node.js 22 or newer. On Linux, run as a non-root user with a working Chrome sandbox and kernel support for pidfds. Every browser probe creates a fresh temporary profile. CDP uses loopback WebSocket or inherited pipes. The AX fixture is served on an ephemeral IPv4 loopback port.

Run from the repository root on macOS or Linux.

```sh
python3 -B spike/probe.py --evidence /tmp/snap-cdp-evidence.log
```

Run from the repository root in Windows PowerShell.

```powershell
python -B spike/probe.py --evidence "$env:TEMP\snap-cdp-evidence.log"
```

Each invocation appends its own results. Discovery checks installed paths and then PATH where applicable. Set `SPIKE_CHROME` to a specific installed executable to repeat a trial. For Linux parent-death evidence, use the actual ELF executable instead of a wrapper that forks.

| Probe | Evidence |
| --- | --- |
| Discovery | Selected executable, installed version, OS and runtime details |
| Detached launch | Native launch flags, parent kill, stdout and stderr EOF, and a child response after EOF |
| WebSocket | DevToolsActivePort readiness, browser WebSocket, CDP version, four named AX controls, and graceful exit |
| Pipe close and crash (POSIX) | NUL-framed CDP version over fd 3/4, tree observation after descriptor close and controller kill |
| Uncoupled WebSocket crash (POSIX) | Surviving Chrome root after controller kill, followed by marker-scoped reaping |
| Parent-death signal (Linux) | Chrome spawned with `PR_SET_PDEATHSIG(SIGKILL)`, direct parent verified, and live tree observed after the controller alone receives SIGKILL |
| Job Object (Windows) | Suspended Chrome assigned to an unnamed `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job before resuming. The observer holds individual process handles and checks exit after terminating the sole Job handle owner |

The harness records live PID observations before emergency action. The Linux scan follows a per-launch environment marker, isolated process group, ancestry, and prior PID/start-time observations. On Windows, the controller checks CDP PIDs absent from the later Job snapshot for exit or membership in the exact Job. A live CDP process outside the Job fails the probe. The observer retains handles it can open from the readiness inventory and requires a live root and descendant before teardown. POSIX zombies are reported separately from live processes, and final exit status is available only when the process is still waitable or observed as a Linux zombie.

The WebSocket close probe logs a CDP reply, transport disconnect, or command deadline separately from the Chrome root's exit. A reply or disconnect must be followed by an observed zero exit status within the process wait deadline. The controller records the close outcome and zero root exit before releasing the Windows Job Object, and the observer checks that record. Process observations after Job release include the effects of Job cleanup. Windows profile deletion gets a bounded retry for access and sharing errors. The evidence log records probe and profile cleanup failures independently.

Linux parent-death signals are cleared on fork. The Chrome root can die while a descendant survives, which fails the tree criterion. An external supervisor or delegated cgroup would be a separate cleanup mechanism to evaluate if the hosted run shows survivors. Windows logs a denied breakaway attempt and retries native detached startup inside the enclosing runner job. If runner or sandbox job restrictions prevent Chrome from launching inside the test job, repeat on a disposable Windows Server 2022 VM without an enclosing job and keep the Chrome sandbox enabled.

Pushing to `refs/heads/spike/cdp` triggers `.github/workflows/spike-cdp.yml`. Its Ubuntu 24.04 and Windows Server 2022 jobs run independently and upload only the evidence log, including failed probes. GitHub runner cleanup occurs after these observations.
