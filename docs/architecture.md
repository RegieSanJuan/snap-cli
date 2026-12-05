# Snap CLI Architecture

Authoritative technical architecture for **Snap CLI** (published crate `snap-browser-cli`, binary `[[bin]] name = "snap-cli"`). Product roadmap, milestones, and issue breakdown live in [PLAN.md](../PLAN.md).

## 1. Runtime Topology

A short-lived CLI client communicates over local IPC with an auto-spawned, detached per-session background daemon (`snap-cli __daemon --session <name>`). Each session owns one Chromium process, one isolated temporary profile, one lean custom CDP connection, and its in-memory snapshot/ref registry.

```text
agent / human shell
       │  argv
       ▼
┌──────────────────┐   4-byte framed JSON (UDS / named pipe)   ┌──────────────────────────────────────────┐
│ snap-cli (client)│ ────────────────────────────────────────▶ │ snap-cli __daemon --session <name>       │
│  parse → call →  │ ◀──────────────────────────────────────── │  (detached, single-flight FIFO executor) │
│  render → exit   │          one request per connection       │  ┌────────────┐  ┌─────────────────────┐ │
└──────────────────┘                                           │  │ IPC server │→ │ Engine<D: Driver>   │ │
       │ (spawns if absent; waits on readiness pipe)           │  └────────────┘  └─────────┬───────────┘ │
       └──────────────────────────────────────────────────────▶│                  ChromiumDriver (CDP)    │
                                                               └──────────────────────────┬───────────────┘
                                                                                          ▼
                                                                          Chrome / Chromium / Edge / Brave
                                                                          (own process group / job object)
```

## 2. Rust Workspace Layout

Three-member Cargo workspace with **one published crate** (`crates/snap-cli/`), enforcing internal boundaries via `pub(crate)` deep modules:

- `crates/snap-cli/` — published crate (`snap-browser-cli`), `[[bin]] name = "snap-cli"`
  - `src/main.rs` — thin dispatch (`cli::run` or hidden `daemon::run`)
  - `src/cli/` — clap grammar, env fallbacks, text & `--json` (`snap-cli/v1`) renderers, exit-code mapping
  - `src/protocol/` — 4-byte BE length-prefixed JSON-RPC 2.0 frames (16 MiB cap), `ErrorCode` → exit code
  - `src/client/` — 4-step connect-or-spawn, `spawn.lock` coordination, readiness pipe, client wall clock (`deadline + 2s`)
  - `src/session/` — session name validation, OS state paths, `0700`/`0600` perms, `daemon.lock`/`spawn.lock`, atomic `state.json`, marker-verified `reap_stale`
  - `src/platform/` — daemon detachment, readiness pipe and browser containment. `ProcessTree::spawn` owns creation and containment ordering. `ProcessTree::kill` takes one absolute deadline ([ADR 0003](adr/0003-process-containment.md)).
  - `src/browser/` — system Chrome/Chromium/Edge/Brave discovery, `--browser-path`/`SNAP_BROWSER_PATH`, isolated profile launch, `DevToolsActivePort` polling, escalating shutdown
  - `src/cdp/` — lean custom CDP client over `tokio-tungstenite` behind an internal `Transport` seam, flattened sessions, per-call `Deadline`, tolerant decoding ([ADR 0001](adr/0001-cdp-client.md), [ADR 0002](adr/0002-cdp-transport.md))
  - `src/driver/` — driver-neutral `BrowserDriver` trait, `ChromiumDriver`, and test-only `FakeDriver`
  - `src/engine/` — snapshot collapsing/filtering/text+JSON rendering, monotonic `RefRegistry`, actionability retry loop, structured `Receipt`/`Effects`, `wait` predicates, keyboard chord parser
  - `src/daemon/` — `tokio` `current_thread` runtime, hello/token/peer-cred auth, single-flight FIFO executor, disconnect cancellation, idle timer (30 min), ordered teardown + panic hook
- `crates/snap-testkit/` (`publish = false`) — offline HTML fixtures (`signup.html`, `traps.html`, `spa.html`, `slow.html`), ephemeral localhost `FixtureServer`, and cross-platform orphan-process assertions
- `xtask/` (`publish = false`) — `cargo xtask demo | bench | e2e`

## 3. Core Invariants

1. **No Node.js or Python runtime** for built-in commands.
2. **Hard deadlines everywhere:** Every IPC call, CDP call, wait, and teardown step is deadline-bounded (`--timeout 15000` default; client enforces `deadline + 2s` wall clock).
3. **Strict driver seam:** No CDP types cross `src/driver/`. Engine logic is unit-tested against `FakeDriver` and ready for Phase 4 `BiDiDriver`.
4. **No silent ref guessing:** Monotonic `@eN` refs are never reused within a session. Old generation or detached nodes fail fast with `STALE_REF` (exit `5`).
5. **Detached daemon stdio and browser cleanup:** The daemon releases the caller's stdio pipes, and browser roots carry `--snap-cli-session=<name>` for marker-verified stale reaping after a crash.
6. **Secret hygiene:** `fill <target> -` reads from stdin; password inputs mask values as `••••` in snapshots and receipts; `0700`/`0600` Unix perms and current-user-SID Windows pipe DACL + 128-bit session token.
7. **Safety lints:** Workspace sets `unsafe_code = "deny"` with a module-level `allow` strictly confined to `src/platform/`.

### Process lifecycle

- `spawn_detached` supplies null stdin, a private stdout readiness pipe, and the opened daemon log as stderr. The client owns the readiness-read deadline. Once the listener is bound, the daemon calls `release_readiness_pipe` before spawning the browser or starting other stdout writers. It sends one short line and redirects stdout to the null device, giving the client EOF while the daemon stays alive.
- Unix daemon launch uses `setsid` and marks descriptors above stderr close-on-exec. This preserves the spawn error pipe until exec and releases it at exec. Linux uses `close_range` when available. The portable fallback sweeps the current descriptor range and also covers existing descriptors above a lowered soft limit.
- Unix browser roots start in their own process group. The daemon main thread must call `ProcessTree::spawn` on Linux because `PR_SET_PDEATHSIG(SIGKILL)` follows the spawning thread. The child checks its parent immediately after arming the signal. This mechanism covers the browser root. macOS has no equivalent parent-death signal, so crash recovery uses the marker-verified stale reaper.
- Windows detaches with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB`. If breakaway fails with `ERROR_ACCESS_DENIED`, it retries without breakaway and returns `Detachment::Partial` for the client to surface as `detached:"partial"`. The client clears inheritance on its original standard handles before spawn. Other handles must be opened non-inheritable. Each browser starts suspended, is assigned to its own private kill-on-close Job, then resumes.
- After the caller attempts `Browser.close`, Unix sends `SIGTERM`, reserves at least half the remaining budget for `SIGKILL` and exit verification, and pins the process-group ID by keeping the root unreaped through the last signal. Windows calls `TerminateJobObject` and checks the Job's active process count. That count can reach zero before a process handle signals exit. A due deadline still permits a hard-kill request without waiting. `Incomplete` leaves the caller free to retry verification with the same tree. Unix reports `Incomplete` if zombies or a reused group ID prevent confirmation after the root is reaped.

### Browser discovery and launch

- `browser::discover` resolves an explicit path, then `SNAP_BROWSER_PATH`, then the requested browser kind. With no selection, it tries Chrome, Chromium, Edge, and Brave in that order. An invalid override fails immediately. Within a browser kind, macOS searches the user's and system Applications directories before `PATH`. Linux searches `PATH` and the Chromium snap shim. Windows checks Program Files and LocalAppData installations, then the current-user and machine App Paths in both registry views, then `PATH`. Windows Chrome and Chromium can both ship as `chrome.exe`, so automatic discovery checks the executable’s `ProductName`. Custom builds with unrecognized product metadata can use an explicit executable path.
- `browser::launch` uses a unique profile in the OS temporary directory or under `~/snap/chromium/common/` for the snap shim. The profile is created with mode `0700` on Unix and a protected current-user DACL on Windows. Launch starts with `about:blank`, the session marker, headless mode unless headed was requested, and a default window size of `1280x720`. An exact `SNAP_NO_SANDBOX=1` opt-in adds `--no-sandbox` and emits a stderr warning.
- Launch requests an ephemeral loopback debugging port. It polls the profile's `DevToolsActivePort` for a nonzero 16-bit port and a browser WebSocket path with a complete UUID. The resulting endpoint uses `127.0.0.1` and stays private to the caller. Browser output is discarded to keep the endpoint out of logs. Startup and failed-launch rollback share the earlier of the caller’s deadline and the 20-second launch cap. Readiness reserves the last third of the available time, up to two seconds, for rollback. At expiry, rollback can still request hard termination and make an immediate verification or deletion attempt. It starts no new polling or retry window. Failed launches report incomplete cleanup with the profile path and any known browser PID. P1-05 passes the original command deadline so its two-second wall-clock allowance covers transport and scheduling. Synchronous process and filesystem calls that are already in progress cannot be interrupted by these deadlines.
- Launch and readiness polling block the calling thread. On Linux, the daemon must launch from its long-lived main thread because the browser’s parent-death signal follows the spawning thread. Run startup before serving requests on the single-threaded runtime. A short-lived `spawn_blocking` worker would tie parent-death behavior to the wrong thread.
- In `LaunchedBrowser::shutdown`, the async callback and the subsequent root-exit observation share the first third of the remaining budget, capped at two seconds. The caller enforces that sub-deadline for CDP I/O. `ProcessTree::kill` can use up to twice that phase length from shutdown entry, and profile removal can use the remainder of the original shutdown deadline. Root-exit polling, process teardown, and profile removal block the polling thread. Before polling shutdown on the daemon’s single-threaded runtime, stop accepting requests and drain or cancel in-flight work. The production CDP connection and version query land in P1-07.
- Shutdown reports close, process, and profile results independently. It removes the profile after containment confirms exit, with up to five 200 ms retries for transient Windows locks. If cleanup remains incomplete, the daemon can retry explicit shutdown or hand off to marker-verified stale-state recovery. `Drop` is a best-effort backstop with an immediate kill and exit check. It can leave a profile behind, so normal daemon teardown must call explicit shutdown.

## 4. MVP CLI Surface & Exit Codes

10 MVP commands: `open`, `goto` (auto-starts default session if absent), `snapshot`, `click`, `fill`, `press`, `wait`, `screenshot`, `status`, `close`. Global flags: `--session` (`SNAP_SESSION`), `--json` (`SNAP_JSON=1`), `--timeout` (`SNAP_TIMEOUT`), `-v`/`--verbose` (`SNAP_LOG=debug`). Targets accept `@eN` refs and `css=<selector>` escape hatches.

| Exit | Error codes |
|---|---|
| `0` | Success (also `status`/`close` on absent session) |
| `1` | `INTERNAL` |
| `2` | `USAGE` |
| `3` | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` |
| `4` | `TIMEOUT` |
| `5` | `STALE_REF`, `REF_NOT_FOUND` |
| `6` | `NOT_ACTIONABLE`, `OCCLUDED` |
| `7` | `NO_EFFECT` (`--expect-change` only) |
| `8` | `NAVIGATION_FAILED` |
| `9` | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` |
