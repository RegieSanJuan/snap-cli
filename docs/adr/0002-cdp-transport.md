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
| Pipe (`--remote-debugging-pipe`) | Uses inherited endpoints and opens no DevTools TCP listener. On macOS the tested build exited on pipe EOF. Adopting it requires platform-specific endpoint setup, bounded NUL-delimited reads and writes, and tests for endpoint inheritance and shutdown across supported launch paths. |

## Decision

Use `WebSocketTransport` for MVP launches. Use a fresh private profile and Chrome's ephemeral loopback debug port. Validate the `DevToolsActivePort` contents, connect to the browser WebSocket on loopback, and bound startup and every CDP call with a deadline. Keep the endpoint local to the daemon and out of logs. The isolated directory also satisfies Chrome's current custom-profile requirement for debugging regular Chrome installations. [Chrome remote debugging guidance](https://developer.chrome.com/blog/remote-debugging-port)

Keep an internal `Transport` seam for framed send, receive, and close. The CDP connection owns request IDs, flattened session routing, and event dispatch. Keep process creation and teardown in `browser` and `platform`. The MVP starts with `Browser.close`, escalates to process-group signals or Windows job termination when needed, and then deletes the temporary profile. On macOS, use marker-verified stale-state reaping after an abrupt daemon exit. The WebSocket spike recorded port-file readiness at 190.01 ms and a successful browser process exit 162.66 ms after `Browser.close`. [ADR 0001 launch and teardown evidence](0001-cdp-client.md#headless-launch-capture-and-teardown)

## macOS pipe spike

Tested on macOS 27.2.1 (`26B131`), Darwin arm64, with the same Chrome for Testing 159.0.8154.6 binary and `rustc 1.100.1` host toolchain as [ADR 0001](0001-cdp-client.md#macos-spike-evidence). The controller used Python 3.9.6. Each run created a fresh temporary profile under `/tmp/goat-p0-04-spike/`.

```sh
cd /tmp/goat-p0-04-spike
spike_browser="$HOME/Library/Caches/ms-playwright/chromium-1255/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
python3 pipe.py close "$spike_browser" | tee pipe-close.log
python3 pipe.py kill "$spike_browser" | tee pipe-kill.log
```

The launcher mapped two anonymous pipes to Chrome's read fd 3 and write fd 4, closed the redundant ends, and executed the following arguments in a separate session and process group. `$profile` was the fresh profile path. The controller wrote `{"id":1,"method":"Browser.getVersion"}` followed by a NUL byte to Chrome's fd 3 and read a NUL-delimited reply from fd 4. It checked the response ID, product, and protocol version.

```sh
"$spike_browser" --headless --user-data-dir="$profile" \
  --remote-debugging-pipe --no-first-run --no-default-browser-check \
  --snap-cli-session=p0-04-spike about:blank
```

```text
close: fd3/fd4 id=1 product=Chrome/159.0.8154.6 protocol=1.3 first RTT=252.77 ms
close: close both client fds to browser exit=126.79 ms exit=0
close: browser group absent
close: profile removed
kill: fd3/fd4 id=1 product=Chrome/159.0.8154.6 protocol=1.3 first RTT=243.09 ms
kill: controller SIGKILL to browser group gone=99.16 ms controller exit=-9
kill: profile removed
```

The first-request RTT includes browser initialization. The close run timed from immediately before closing both controller endpoints to reaping the Chrome child. For the kill run, the supervisor sent `SIGKILL` to the controller PID only and polled `ps` for the separate Chrome group. It observed group disappearance within 99.16 ms without signaling Chrome. The Chrome exit status was unavailable after reparenting. `pgrep -fl p0-04-spike || true` returned no matches after all runs. The kernel closes the dead controller's descriptors and Chrome handled the resulting EOF in this build. These samples establish observed behavior on macOS arm64. Linux and Windows pipe behavior remain unverified on this host.

## Phase 2 adoption criteria

- Test the same WebSocket and pipe CDP contracts for flattened sessions, events, frame size limits, deadlines, cancellation, partial I/O, and connection loss. Verify that only the intended endpoints are inherited and that Chrome receives EOF after all controller copies close.
- On supported browser builds, prove both normal pipe close and controller crash leave no browser tree or profile within the teardown deadlines. Cover macOS and Linux, including supported Ubuntu launch paths from P1-06 and orphan assertions from P1-15. Include Windows handle inheritance and real-browser teardown in E2.8 before enabling pipe there. P1-04 owns Linux parent-death and Windows job-object lifecycle checks. [Platform verification matrix](0001-cdp-client.md#consequences-and-verification-gates)
- Compare startup and warm-command latency to the WebSocket baseline using the same CI fixtures, and confirm the P1-15 p50 target. Keep WebSocket for `--cdp-url` and for launch paths that fail the pipe checks. Keep explicit process-tree cleanup available for timeout, launch failure, and browser variants whose exit behavior differs.
