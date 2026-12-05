# ADR 0002 — CDP transport for launched browsers

| Status | Date | Issue |
| --- | --- | --- |
| Accepted | 2026-12-05 | [P0-04](https://github.com/RegieSanJuan/snap-cli/issues/4) |

## Context

Snap CLI's daemon needs a browser-level CDP connection with bounded startup, I/O, and teardown. Phase 2 adds attachment to existing browsers via `--cdp-url`. A transport decision applies to daemon-to-browser traffic. CLI-to-daemon IPC has its own framing and authentication. [Architecture](../architecture.md)

## Options

| Transport | Fit and trade-offs |
| --- | --- |
| WebSocket (`--remote-debugging-port=0`) | Chrome chooses the port and writes `DevToolsActivePort` in the isolated profile. The same transport can support a supplied CDP URL later. A listening port is accessible to eligible local clients, and Snap CLI owns browser cleanup after daemon failure. |
| Pipe (`--remote-debugging-pipe`) | Uses inherited endpoints and opens no DevTools TCP listener. The tested macOS and Linux builds exited on pipe EOF. Adopting it requires platform-specific endpoint setup, bounded NUL-delimited reads and writes, and tests for endpoint inheritance and shutdown across supported launch paths. |

## Decision

Use `WebSocketTransport` for MVP launches. Use a fresh private profile and Chrome's ephemeral loopback debug port. Validate the `DevToolsActivePort` contents, connect to the browser WebSocket on loopback, and bound startup and every CDP call with a deadline. Keep the endpoint local to the daemon and out of logs. The isolated directory also satisfies Chrome's current custom-profile requirement for debugging regular Chrome installations. [Chrome remote debugging guidance](https://developer.chrome.com/blog/remote-debugging-port)

Keep an internal `Transport` seam for framed send, receive, and close. The CDP connection owns request IDs, flattened session routing, and event dispatch. Keep process creation and teardown in `browser` and `platform`. The MVP starts with `Browser.close`, escalates to process-group signals or Windows job termination when needed, and then deletes the temporary profile. On macOS, use marker-verified stale-state reaping after an abrupt daemon exit.

## Observed teardown

The OS-specific commands and pinned harness revisions are in [ADR 0001](0001-cdp-client.md#reproduce-the-platform-spike). The excerpts below are selected raw log lines, with nested controller and CDP lines unescaped. Timings are individual observations and include polling or scheduling where indicated. The harness removes its temporary work directory and profile after observing process exits. Profile removal is a separate cleanup action.

### Windows graceful close and Job owner death

On Windows Server 2022, the controller launched Chrome suspended, assigned it to a private, unnamed, non-inherited Job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and then resumed it. The controller alone held the Job handle. The observer opened individual process handles for the root and other members. [Successful Windows job](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397/job/145716317346)

In the graceful trial, CDP acknowledged `Browser.close` and the root exited with status 0 in 469 ms while the controller still held the Job. PID 4232 was still listed in the Job at that point. The observer eventually saw all 15 tracked members exit, with Job cleanup available after release. The ordering below establishes graceful root exit. The final member observations include Job release.

```text
{"event":"cdp_reply","method":"Browser.close","ms":8.08,"ok":true}
{"event": "chrome_exit_before_cleanup", "pid": 6992, "code": 0, "elapsed_ms": 469.0}
{"event": "job_members_before_close", "pids": [4232]}
{"event": "close_proof_published", "pid": 6992, "code": 0, "close_outcome": "cdp_reply", "job_held": true}
{"event": "job_release", "root_exit_code": 0}
{"event": "observer_close_proof", "pid": 6992, "code": 0, "close_outcome": "cdp_reply", "job_held": true}
```

In the separate crash trial, the observer had handles to a live root (PID 2296) and seven other live members. It terminated only the controller, releasing the last Job handle. By 407 ms, the observer had recorded all eight processes exited, including the observation window. The zero exit codes in this trial were observed after forced teardown.

```text
{"event": "job_member_handles_opened", "pids": [2296, 3368, 4176, 4224, 4420, 4608, 6880, 8040]}
{"event": "controller_kill", "pid": 5144, "action": "TerminateProcess(1)"}
{"event": "controller_exit", "code": 1, "elapsed_ms": 0.0}
{"event": "final_job_handle_observation", "rows": [{"pid": 2296, "live": false, "exit_code": 0}, {"pid": 3368, "live": false, "exit_code": 0}, {"pid": 4176, "live": false, "exit_code": 0}, {"pid": 4224, "live": false, "exit_code": 0}, {"pid": 4420, "live": false, "exit_code": 0}, {"pid": 4608, "live": false, "exit_code": 0}, {"pid": 6880, "live": false, "exit_code": 0}, {"pid": 8040, "live": false, "exit_code": 0}]}
```

### Linux WebSocket, pipe and parent death

On Ubuntu 24.04, the WebSocket close received a CDP reply and the tracked browser root exited with status 0. In an uncoupled WebSocket crash trial, the root and 14 other processes were live at the pre-reap observation 22.05 ms after the controller was killed. The scoped reaper left no observed live members at 412.69 ms. [Successful Ubuntu job](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397/job/145716317481)

```text
{"event":"cdp_reply","method":"Browser.close","ms":18.17,"ok":true}
{"event": "chrome_exit_before_cleanup", "pid": 2175, "code": 0, "elapsed_ms": 213.99}
{"event": "observer_close_proof", "pid": 2175, "code": 0, "close_outcome": "cdp_reply", "job_held": false}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 548.07, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
```

The pipe controller mapped Chrome's read/write descriptors to fd 3/4 and exchanged a NUL-framed `Browser.getVersion` request and reply. Explicitly closing both controller endpoints produced root exit 0 in 165.85 ms, and no live members were observed at 503.06 ms. Killing only the pipe controller closed its endpoints on process death. The browser root was first seen as a zombie with wait status 0 at 179.83 ms, and no live tracked processes remained at 510.41 ms. Neither pipe trial needed emergency process cleanup.

```text
{"event": "pipe_version", "framing": "NUL", "id": 1, "elapsed_ms": 302.43, "product": "Chrome/158.0.8127.88", "protocol": "1.3"}
{"event": "chrome_exit_before_cleanup", "pid": 2374, "code": 0, "elapsed_ms": 165.85}
{"event": "observer_close_proof", "pid": 2374, "code": 0, "close_outcome": "pipe_closed", "job_held": false}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 503.06, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}

{"event": "pipe_version", "framing": "NUL", "id": 1, "elapsed_ms": 251.2, "product": "Chrome/158.0.8127.88", "protocol": "1.3"}
{"event": "controller_kill", "pid": 2523, "action": "SIGKILL"}
{"event": "controller_exit", "code": -9, "elapsed_ms": 2.53}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 510.41, "exited_observations": [{"pid": 2524, "state": "Z", "ppid": 1, "pgid": 2524, "sid": 2524, "birth": "7553", "wait_status": 0, "live": false, "first_observed_ms": 179.83}, {"pid": 2649, "state": "Z", "ppid": 2537, "pgid": 2524, "sid": 2524, "birth": "7595", "wait_status": 0, "live": false, "first_observed_ms": 179.84}, {"pid": 2650, "state": "Z", "ppid": 2537, "pgid": 2524, "sid": 2524, "birth": "7596", "wait_status": 0, "live": false, "first_observed_ms": 179.85}, {"pid": 2652, "state": "Z", "ppid": 2537, "pgid": 2524, "sid": 2524, "birth": "7597", "wait_status": 0, "live": false, "first_observed_ms": 179.85}], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
{"event": "probe_end", "name": "pipe-crash", "result": "pass", "elapsed_ms": 866.98}
```

In the parent-death trial the isolated launcher armed `PR_SET_PDEATHSIG(SIGKILL)` before executing the actual Chrome ELF. The harness verified that browser root PID 2846 was a direct child of controller PID 2845 and observed 15 live tree members before teardown. It killed only the controller. It observed no live tracked members at 365.61 ms, including the observation window and before emergency cleanup. Linux clears the parent-death signal setting across fork, so the tree result is an observation for this Chrome build and launch path.

```text
{"event": "controller_kill", "pid": 2845, "action": "SIGKILL"}
{"event": "controller_exit", "code": -9, "elapsed_ms": 5.77}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 365.61, "exited_observations": [{"pid": 2899, "state": "Z", "ppid": 2868, "pgid": 2846, "sid": 2846, "birth": "7755", "wait_status": 0, "live": false, "first_observed_ms": 35.03}, {"pid": 2916, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7758", "wait_status": 0, "live": false, "first_observed_ms": 35.05}, {"pid": 2955, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7768", "wait_status": 0, "live": false, "first_observed_ms": 35.05}, {"pid": 2957, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7768", "wait_status": 0, "live": false, "first_observed_ms": 35.05}, {"pid": 2981, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7783", "wait_status": 0, "live": false, "first_observed_ms": 35.05}, {"pid": 2982, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7784", "wait_status": 0, "live": false, "first_observed_ms": 35.05}, {"pid": 2990, "state": "Z", "ppid": 2871, "pgid": 2846, "sid": 2846, "birth": "7785", "wait_status": 0, "live": false, "first_observed_ms": 35.05}], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
{"event": "probe_end", "name": "pdeath", "result": "pass", "elapsed_ms": 925.79}
```

### macOS WebSocket crash and pipe

The system Edge run on the earlier pinned revision recorded a successful `Browser.close` reply and a zero root exit in 356.44 ms before harness cleanup.

```text
{"event":"cdp_reply","method":"Browser.close","ms":2.6,"ok":true}
{"event": "chrome_exit_before_cleanup", "pid": 45995, "code": 0, "elapsed_ms": 356.44}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 760.89, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
```

In the uncoupled WebSocket crash trial, killing only the controller left 14 live Edge processes after 27.61 ms. The root had been reparented to PID 1. The reaper scoped membership to the launch's session or profile marker, the anchored isolated group, and tracked ancestry. It rechecked PID and recorded start time before signaling each observed live member. By 779.60 ms, including the observation window, it found no live tracked processes. This trial exercised a harness reaper after controller death. The Rust stale-state reaper remains a product test.

```text
{"event": "controller_kill", "pid": 46140, "action": "SIGKILL"}
{"event": "controller_exit", "code": -9, "elapsed_ms": 1.31}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 779.6, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
```

Edge replied over fd 3/4 in both pipe trials. Explicitly closing both controller endpoints yielded browser root exit 0 in 396.82 ms. After `SIGKILL` of the controller alone, the observer found no live members at 725.83 ms, including the observation window. The reparented root's exit status was unavailable. The earlier exploratory Chrome for Testing trial also observed exit after closing both controller descriptors and after controller death.

```text
{"event": "pipe_version", "framing": "NUL", "id": 1, "elapsed_ms": 276.92, "product": "Edg/158.0.4370.45", "protocol": "1.3"}
{"event": "chrome_exit_before_cleanup", "pid": 46076, "code": 0, "elapsed_ms": 396.82}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 817.34, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}

{"event": "pipe_version", "framing": "NUL", "id": 1, "elapsed_ms": 269.47, "product": "Edg/158.0.4370.45", "protocol": "1.3"}
{"event": "controller_kill", "pid": 46105, "action": "SIGKILL"}
{"event": "controller_exit", "code": -9, "elapsed_ms": 1.41}
{"event": "post_teardown_observation", "rows": [], "no_live_observed": true, "elapsed_ms": 725.83, "exited_observations": [], "exit_status_note": "raw wait_status only meaningful for Linux zombies"}
```

### Earlier hosted failures

Both earlier runs passed their Ubuntu probes and failed on the Windows WebSocket close path.

- At `92b804f` Windows reached CDP but the `Browser.close` command hit its four-second reply deadline. The controller logged root exit 0 in its cleanup path before Job release. That harness did not record WebSocket disconnects, so the run could not distinguish a disconnect from a socket that stayed open through the deadline. `b2edf40` classified reply, disconnect and deadline separately and required a zero root exit within a bounded wait while the Job was held. [First hosted run](https://github.com/RegieSanJuan/snap-cli/actions/runs/47532043920)
- At `b2edf40` the AX probe passed, but CDP PIDs 7600 and 7644 were absent from the later Job snapshot. The observer rejected the mismatch before opening process handles. The probe's subsequent profile deletion failed with Windows access error 5 and masked the membership error. The process states between the two snapshots were unobserved. [Second hosted run](https://github.com/RegieSanJuan/snap-cli/actions/runs/47532973977)
- `3a7b1eb` reconciles a PID missing from the Job snapshot against its process status and membership in the exact Job while the controller still holds the Job handle. A live process outside the Job fails the probe. It records probe and cleanup errors independently and retries transient Windows access or sharing failures within a bound. It also requires the observer to check the controller's close proof. The third run passed both Windows paths and recorded a real CDP close reply followed by zero root exit before Job release. Its Windows trials had no CDP PIDs missing from the Job snapshots, so that reconciliation branch and cleanup retries remain unexercised by the successful run. [Third hosted run](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397)

## Limits and Phase 2 adoption criteria

- The spike reports processes found by scoped observation within a bounded window. Linux zombies are recorded separately from live members. On Windows, exit evidence covers the processes whose handles the observer opened after readiness. If readiness fails, that observation is unavailable. A PID reused before a Windows handle is opened can cause an unrelated process to be observed.
- Test the same WebSocket and pipe CDP contracts for flattened sessions, events, frame size limits, deadlines, cancellation, partial I/O, and connection loss. Verify that only the intended endpoints are inherited and that Chrome receives EOF after all controller copies close.
- On supported browser builds, verify that normal pipe close and controller crash leave no live browser tree within the teardown deadline, and that the daemon or recovery path removes the profile. Cover macOS and Linux, including the supported Ubuntu launch paths from P1-06 and orphan assertions from P1-15. Test Windows handle inheritance and real-browser teardown in E2.8 before enabling pipe there. [Platform verification matrix](0001-cdp-client.md#consequences-and-verification-gates)
- Compare startup and warm-command latency to WebSocket with the same CI fixtures, and confirm the P1-15 p50 target. Keep WebSocket for `--cdp-url` and for launch paths that fail the pipe checks. Keep explicit process-tree cleanup available for timeout, launch failure, and browser variants whose exit behavior differs.
