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

## Reproduce the platform spike

The disposable harness lives under `spike/` on `spike/cdp`. The [successful GitHub Actions run](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397) used [`3a7b1ebe58fde29560c45cf83057da6c4240de67`](https://github.com/RegieSanJuan/snap-cli/tree/3a7b1ebe58fde29560c45cf83057da6c4240de67/spike) on Ubuntu and Windows. The local macOS Edge run is attributed to [`92b804f55086d320b1ae6f8c55d82152dd5464c6`](https://github.com/RegieSanJuan/snap-cli/tree/92b804f55086d320b1ae6f8c55d82152dd5464c6/spike) by the original run report. The macOS log identifies the harness path and results. The report supplies the SHA.

Start from a parent directory with Git, Python 3.9+ and Node.js 22+. Use an installed Chromium-family browser. Linux requires a non-root user, a working Chrome sandbox and pidfd support. The harness checks installed paths and then PATH where applicable. `SPIKE_CHROME` can select a specific executable. Leave it unset to exercise discovery, or use the real Chrome ELF when overriding discovery for the Linux parent-death probe.

```sh
git clone --branch spike/cdp https://github.com/RegieSanJuan/snap-cli.git snap-cli-spike
cd snap-cli-spike
```

Run the following from that checkout on the corresponding OS. The hosted workflow sets `PYTHONDONTWRITEBYTECODE=1` and uses `RUNNER_TEMP` for the evidence file on both runners. The local examples use a writable temporary directory.

**Ubuntu 24.04**

```sh
git switch --detach 3a7b1ebe58fde29560c45cf83057da6c4240de67
PYTHONDONTWRITEBYTECODE=1 python -u spike/probe.py --evidence "${RUNNER_TEMP:-/tmp}/snap-cdp-evidence.log"
```

**Windows Server 2022 (PowerShell)**

```powershell
git switch --detach 3a7b1ebe58fde29560c45cf83057da6c4240de67
$env:PYTHONDONTWRITEBYTECODE = '1'
$evidence = Join-Path $env:TEMP 'snap-cdp-evidence.log'
python -u spike/probe.py --evidence $evidence
```

**macOS arm64**

```sh
git switch --detach 92b804f55086d320b1ae6f8c55d82152dd5464c6
python3 -B spike/probe.py --evidence /tmp/snap-p0-04-macos-edge.log
```

Each invocation appends results. Browser launches use a fresh isolated profile, headless mode and the browser sandbox. The WebSocket probe uses `--remote-debugging-port=0`, reads `DevToolsActivePort`, connects on loopback, and attaches to a target with `flatten: true`. It navigates to a form served on loopback and checks the AX roles, names and backend IDs of Email, Password, Remember and Submit. The earlier snapshot-join experiment below supplies the DOMSnapshot evidence. The selected log lines below and in [ADR 0002](0002-cdp-transport.md#observed-teardown) preserve observations after the hosted artifacts expire. Timings are individual samples.

## Ubuntu 24.04 spike evidence

The x86-64 runner (image `20261129.29.1`, kernel `7.0.0-1018-aws`, Python 3.12.3, Node v22.23.5) discovered the installed Chrome 158.0.8127.88 at `/opt/google/chrome/chrome`. The runner was non-root with AppArmor's unprivileged user namespace restriction enabled. A detached Python child had its own session and process group. It responded after the caller's isolated group was killed and both captured streams reached EOF. The full suite exited 0, including parent-death and both pipe probes. [Ubuntu job](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397/job/145716317481)

```text
{"event": "parent_stdio_eof", "parent_pid": 2172, "code": -9, "ms_from_spawn": 52.63, "ms_from_kill": 2.01, "stdout_bytes": 0, "stderr_bytes": 0, "stderr": ""}
{"event": "detached_child_alive_after_eof", "child_pid": 2173, "elapsed_ms": 153.65, "identity": {"pid": 2173, "state": "S", "ppid": 1, "pgid": 2173, "sid": 2173, "birth": "6407", "wait_status": 0}}

{"event":"devtools_active_port","host":"127.0.0.1","ready_ms_from_poll":6688.13}
{"event":"websocket_open","ms_from_poll":7616.28}
{"event":"cdp_version","product":"Chrome/158.0.8127.88","protocolVersion":"1.3"}
{"event":"cdp_reply","method":"Target.attachToTarget","ms":64.51,"ok":true}
{"event":"ax_fixture","nodes":20,"controls":[{"role":"textbox","name":"Email","backendDOMNodeId":3},{"role":"textbox","name":"Password","backendDOMNodeId":4},{"role":"checkbox","name":"Remember","backendDOMNodeId":5},{"role":"button","name":"Submit","backendDOMNodeId":6}]}

{"event": "summary", "results": {"discovery": "pass", "detach": "pass", "websocket": "pass", "pipe-close": "pass", "pipe-crash": "pass", "ws-crash": "pass", "pdeath": "pass"}, "exit_code": 0}
```

## Windows Server 2022 spike evidence

The AMD64 runner (build `10.0.20348`, image `20261129.381.1`, Python 3.12.10, Node v22.23.5) discovered the installed Chrome 158.0.8127.89. The enclosing runner Job denied breakaway with error 5. The retry used `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP` (`0x208`) and stayed in the enclosing Job. The test terminated the detaching caller and verified empty stdout/stderr EOF and a response from the surviving detached child. The full suite exited 0. The [transport ADR](0002-cdp-transport.md#windows-graceful-close-and-job-owner-death) records graceful close and the separate private-Job crash probe. [Windows job](https://github.com/RegieSanJuan/snap-cli/actions/runs/47533693397/job/145716317346)

```text
{"event": "chrome_installation", "executable": "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", "version": "158.0.8127.89"}

{"event": "parent_stdio_eof", "parent_pid": 7224, "code": 1, "ms_from_spawn": 109.0, "ms_from_kill": 0.0, "stdout_bytes": 0, "stderr_bytes": 0, "stderr": ""}
{"event": "detached_child_alive_after_eof", "child_pid": 6652, "elapsed_ms": 219.0, "identity": null}

{"event":"devtools_active_port","host":"127.0.0.1","ready_ms_from_poll":17.36}
{"event":"websocket_open","ms_from_poll":127.18}
{"event":"cdp_version","product":"Chrome/158.0.8127.89","protocolVersion":"1.3"}
{"event":"cdp_reply","method":"Target.attachToTarget","ms":6.9,"ok":true}
{"event":"ax_fixture","nodes":20,"controls":[{"role":"textbox","name":"Email","backendDOMNodeId":4},{"role":"textbox","name":"Password","backendDOMNodeId":5},{"role":"checkbox","name":"Remember","backendDOMNodeId":6},{"role":"button","name":"Submit","backendDOMNodeId":7}]}

{"event": "summary", "results": {"discovery": "pass", "detach": "pass", "websocket": "pass", "job-crash": "pass"}, "exit_code": 0}
```

## macOS arm64 spike evidence

The final local invocation in the Edge log used macOS 27.2.1, Python 3.9.6 and Node v22.23.3. Discovery considered Chrome, Chromium, Edge and Chrome for Testing in the system and user Applications directories. It selected the system Edge 158.0.4370.45 installed under `/Applications`. The launcher used a separate session and process group. The detached child responded after the caller group received `SIGKILL` and both caller streams reached EOF. An earlier sandbox-restricted attempt hit `/bin/ps: Operation not permitted` and an Edge exit of `-6`. The final invocation ran outside that tool sandbox with the browser sandbox enabled.

```text
{"event": "chrome_installation", "executable": "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge", "version": "Microsoft Edge 158.0.4370.45"}

{"event": "parent_stdio_eof", "parent_pid": 45985, "code": -9, "ms_from_spawn": 53.39, "ms_from_kill": 0.68, "stdout_bytes": 0, "stderr_bytes": 0, "stderr": ""}
{"event": "detached_child_alive_after_eof", "child_pid": 45986, "elapsed_ms": 162.92, "identity": {"pid": 45986, "ppid": 1, "pgid": 45986, "state": "Ss", "birth": "Sat Dec 5 22:34:32 2026"}}

{"event":"devtools_active_port","host":"127.0.0.1","ready_ms_from_poll":183.34}
{"event":"websocket_open","ms_from_poll":296.88}
{"event":"cdp_version","product":"Edg/158.0.4370.45","protocolVersion":"1.3"}
{"event":"cdp_reply","method":"Target.attachToTarget","ms":3.72,"ok":true}
{"event":"ax_fixture","nodes":23,"controls":[{"role":"textbox","name":"Email","backendDOMNodeId":3},{"role":"textbox","name":"Password","backendDOMNodeId":4},{"role":"checkbox","name":"Remember","backendDOMNodeId":5},{"role":"button","name":"Submit","backendDOMNodeId":6}]}

{"event": "summary", "results": {"discovery": "pass", "detach": "pass", "websocket": "pass", "pipe-close": "pass", "pipe-crash": "pass", "ws-crash": "pass"}, "exit_code": 0}
```

### Earlier AX-to-DOMSnapshot join samples

The original exploratory macOS run explicitly supplied the Playwright-cache Chrome for Testing 159.0.8154.6 binary to its harness. The reviewer separately supplied system Edge 158.0.4370.45 to the same original harness. Both trials joined the four fixture controls to the expected DOM tag and `type`. Chrome for Testing reported 20 AX nodes, 17 with backend IDs and 15 matched. Edge reported 23 AX nodes, 20 with IDs and 15 matched. Two unmatched Chrome for Testing IDs belonged to generic children of textboxes. Their origin remains unverified. The variation supports treating the join as optional.

```text
AX nodes=20 with backend IDs=17 matched=15 without backend IDs=3
DOM documents=1 nodes=20
unmatched backend=12 role=generic ignored=false parent=textbox
unmatched backend=15 role=generic ignored=false parent=textbox
join textbox Email backend=3 DOM=INPUT type=email
join textbox Password backend=4 DOM=INPUT type=password
join checkbox Remember backend=5 DOM=INPUT type=checkbox
join button Submit backend=6 DOM=BUTTON type=submit
```

## Consequences and verification gates

Reopen the client choice if P1-07 cannot meet the deadline, cancellation, malformed-message, disconnect, and flattened-session tests with one shared connection, or if supported-browser protocol drift repeatedly breaks required commands despite tolerant decoding. Evaluate `chromiumoxide` through a contained adapter. Adopt it only if it passes the same tests, preserves Snap CLI's launcher and teardown, and meets the P1-15 warm-session latency target of p50 under 150 ms on Linux CI. Compare release binary size and build time before changing dependencies. [Verification plan](../../PLAN.md#7-proposed-github-issue-breakdown)

| Platform | Remaining verification |
| --- | --- |
| macOS arm64 | P1-04 checks Rust detached spawning and process teardown. P1-06 covers launch E2E. P1-15 covers daemon death and stale-state cleanup end to end. |
| Linux | P1-04 checks Rust detached spawning, group escalation and parent death. P1-06 covers discovery and launch, including other Ubuntu AppArmor policies and snap-packaged Chromium paths. P1-15 covers orphan cleanup and latency in CI. |
| Windows | The spike supplies real-browser close and crash evidence. P1-04's Windows MVP check is `cargo test platform::` for Rust process setup and cleanup. E2.8 covers Windows E2E. Successful breakaway, standalone Windows launches outside the runner Job and Windows CDP pipe behavior remain unmeasured. |

The detachment probe uses a Python stand-in and has no inherited-stdio negative control. The browser suite covers one installed build per OS and one local AX fixture. It leaves Rust daemon IPC, cancellation, late replies, and cross-version behavior to the product tests. [Teardown-specific limits](0002-cdp-transport.md#limits-and-phase-2-adoption-criteria)
