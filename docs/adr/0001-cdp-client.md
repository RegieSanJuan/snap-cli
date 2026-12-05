# ADR 0001 — CDP client

| Status | Date | Issue |
| --- | --- | --- |
| Accepted | 2026-12-05 | [P0-04](https://github.com/RegieSanJuan/snap-cli/issues/4) |

## Context

Snap CLI needs a small async client for a bounded set of CDP methods. The client must route flattened target sessions, enforce a deadline per request, tolerate protocol additions, and let the daemon own Chromium launch and teardown. The snapshot driver must combine accessibility and DOM metadata and expose driver-neutral data to the engine. [Architecture](../architecture.md)

## Options

| Option | Fit and trade-offs |
| --- | --- |
| Custom client using `tokio-tungstenite` and minimal `serde` structs | Gives us control of deadlines, cancellation, session routing, and decoding. We maintain the request table, event routing, and tests for the CDP methods we use. |
| `chromiumoxide` | Async Tokio client with broad generated CDP coverage and attach to an existing browser. Its connection requires a continuously polled handler. A fallback adapter must prove that it can enforce per-call deadlines, discard late replies, and tolerate browser version drift while Snap CLI owns process lifecycle. [Upstream repository](https://github.com/mattsse/chromiumoxide) |
| `headless_chrome` | High-level synchronous client with its own threads. Integrating with the daemon would require a blocking adapter and explicit tests of cancellation and teardown while a call is in flight. [Upstream repository](https://github.com/rust-headless-chrome/rust-headless-chrome) |

The spike exercised CDP directly. Binary size, build times, and Rust library performance remain unmeasured.

## Decision

Build a lean custom client. Keep WebSocket framing behind the internal `Transport` seam described in [ADR 0002](0002-cdp-transport.md). In `src/cdp/`, correlate replies by request ID, route flattened events by `sessionId`, and remove pending requests on deadline, cancellation, or disconnect. Decode the fields the client needs and handle unknown fields, events, and enum values without disrupting the connection. Keep browser process ownership in `browser` and `platform`.

The Chromium driver joins AX `backendDOMNodeId` to DOMSnapshot `nodes.backendNodeId` within the captured document. Treat the join as optional and only use matched DOM metadata for DOM-backed capabilities. The driver owns the join and exposes a driver-neutral tree through `BrowserDriver` so the engine can use `FakeDriver` in tests. [Accessibility protocol](https://chromedevtools.github.io/devtools-protocol/tot/Accessibility/#type-AXNode) · [DOMSnapshot protocol](https://chromedevtools.github.io/devtools-protocol/tot/DOMSnapshot/#type-NodeTreeSnapshot)

## macOS spike evidence

The spike used one Darwin arm64 host (macOS 27.2.1, build `26B131`). Browser discovery checked the system and user Applications directories and the existing Playwright cache. The selected binary was the arm64 Chrome for Testing in that cache. Node v22.23.3 and Python 3.9.6 ran the throwaway harnesses in `/tmp/goat-p0-04-spike/`.

```sh
uname -sm
sw_vers
"$HOME/.cargo/bin/rustc" --version
cd /tmp/goat-p0-04-spike
spike_browser="$HOME/Library/Caches/ms-playwright/chromium-1255/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
"$spike_browser" --version
node ws.mjs "$spike_browser" | tee websocket.log
python3 detach.py | tee detach.log
```

```text
Darwin arm64
ProductName:    macOS
ProductVersion: 27.2.1
BuildVersion:   26B131
rustc 1.100.1 (20ddd0171 2026-11-25)
Google Chrome for Testing 159.0.8154.6
```

### Headless launch, capture, and teardown

The WebSocket harness launched Chrome with the following arguments, where `$profile` was a fresh directory created by `mkdtemp` under the spike directory.

```sh
"$spike_browser" --headless --user-data-dir="$profile" \
  --remote-debugging-port=0 --no-first-run --no-default-browser-check \
  --snap-cli-session=p0-04-spike about:blank
```

The harness served an HTML form on `127.0.0.1:0` and polled `DevToolsActivePort` every 5 ms. It connected to the browser WebSocket on loopback, created an `about:blank` target, attached with `flatten: true`, then navigated the returned session to the fixture. It waited for the session's `Page.loadEventFired` before capturing AX and DOM. `DOMSnapshot.captureSnapshot` requested the computed styles `display` and `visibility`. Round trips use monotonic wall time from send to receipt of the correlated response.

```text
DevToolsActivePort ready=190.01 ms
WebSocket open from spawn=316.54 ms
Browser.getVersion RTT=1.36 ms
product=Chrome/159.0.8154.6 protocol=1.3
Target.createTarget RTT=17.39 ms
Target.attachToTarget RTT=6.66 ms
Page.enable RTT=3.13 ms
Page.navigate RTT=9.96 ms
Accessibility.enable RTT=1.49 ms
Accessibility.getFullAXTree RTT=4.35 ms
DOMSnapshot.captureSnapshot RTT=0.84 ms
AX nodes=20 with backend IDs=17 matched=15 without backend IDs=3
DOM documents=1 nodes=20
unmatched backend=12 role=generic ignored=false parent=textbox
unmatched backend=15 role=generic ignored=false parent=textbox
missing backend role=InlineTextBox
missing backend role=InlineTextBox
missing backend role=InlineTextBox
join textbox Email backend=3 DOM=INPUT type=email
join textbox Password backend=4 DOM=INPUT type=password
join checkbox Remember backend=5 DOM=INPUT type=checkbox
join button Submit backend=6 DOM=BUTTON type=submit
Browser.close RTT=1.14 ms
Browser.close to exit=162.66 ms code=0 signal=null
Browser.close to group absent=175.51 ms
WebSocket profile removed
```

All four controls joined to the expected tag and `type`. Two generic children of textboxes had backend IDs absent from the DOM snapshot, and three inline text boxes had no backend ID. An initial run found the same 15 matches out of 17 IDs and stopped at the harness's all-IDs-match assertion. The diagnostic rerun checked control identity and logged unmatched nodes individually. These are fixture measurements from one browser version. The launch times include startup, polling, and scheduling overhead.

### Detached child and caller pipe EOF

The supervising process captured a test caller's stdout and stderr through two pipes. The caller spawned a child with `setsid` via `start_new_session=True`, all three stdio fds redirected to `/dev/null`, and `close_fds=True`. It then closed its copies of stdout and stderr while staying alive. The harness observed both EOFs before signaling either group and verified group membership using `ps`.

```text
stdout EOF=24.48 ms stderr EOF=24.49 ms; parent and child alive
parent PGID=parent PID; child PGID=SID=child PID; groups distinct
parent group SIGKILL: parent exit=-9, detached child alive
child group SIGTERM: group absent after 10.68 ms
```

The separate pipe experiment reached CDP on fds 3/4. Explicitly closing the controller's pipe ends led to a browser exit in 126.79 ms. Killing the controller led to its Chrome process group disappearing in 99.16 ms. [ADR 0002 has the exact commands and outputs.](0002-cdp-transport.md#macos-pipe-spike)

After all experiments, the following commands produced no matching processes or profile directories.

```sh
pgrep -fl p0-04-spike || true
find /tmp/goat-p0-04-spike -mindepth 1 -maxdepth 1 -type d -print
```

## Consequences and verification gates

Reopen the client choice if P1-07 cannot meet the deadline, cancellation, malformed-message, disconnect, and flattened-session tests with one shared connection, or if supported-browser protocol drift repeatedly breaks required commands despite tolerant decoding. Evaluate `chromiumoxide` through a contained adapter. Adopt it only if it passes the same tests, preserves Snap CLI's launcher and teardown, and meets the P1-15 warm-session latency target of p50 under 150 ms on Linux CI. Compare release binary size and build time before changing dependencies. [Verification plan](../../PLAN.md#7-proposed-github-issue-breakdown)

| Platform | Evidence and follow-up |
| --- | --- |
| macOS arm64 | Launch, flattened CDP, snapshot joins, detached-child EOF and survival, and explicit teardown observed above. P1-04 and P1-06 verify the Rust implementations. P1-15 exercises daemon death, stale-state reaping, and orphan checks end to end. |
| Linux — **Not Verified on host** | P1-04 checks detached spawn, group escalation, and `PR_SET_PDEATHSIG` on daemon death. P1-06 checks browser discovery and launch, including Ubuntu AppArmor and snap-packaged Chromium behavior. P1-15 checks orphan cleanup and latency in Linux CI. Pipe behavior remains open for the Phase 2 transport evaluation. |
| Windows — **Not Verified on host** | P1-04 checks `DETACHED_PROCESS`, `CREATE_NEW_PROCESS_GROUP`, `CREATE_BREAKAWAY_FROM_JOB`, breakaway fallback, and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. E2.8 verifies real-browser discovery, launch, and crash cleanup end to end, plus the current-user-SID named-pipe DACL and `PIPE_REJECT_REMOTE_CLIENTS` on the CLI-to-daemon IPC path. P1-06 launch E2E covers Linux and macOS. |
