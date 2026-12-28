# Snap CLI Architecture

Authoritative technical architecture for **Snap CLI** (published crate `snap-browser-cli`, binary `[[bin]] name = "snap-cli"`). Product roadmap, gates, and issue breakdown live in [PLAN.md](../PLAN.md). The direction is recorded in [ADR 0004](adr/0004-benchmark-first-direction.md).

On `main`, `platform` and `browser` are implemented. The other `snap-cli` modules below are the planned design for the Core stage. The benchmark in §5 is implemented.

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
- `crates/snap-testkit/` (`publish = false`) — offline HTML fixtures, the loopback `FixtureServer`, the deadline-bounded process runner, tool adapters, benchmark scenarios, raw result records, and reports (§5)
- `xtask/` (`publish = false`) — `cargo xtask bench | bench-report | bench-compare | bench-cleanup | fixtures`, through the alias in `.cargo/config.toml`

## 3. Core Invariants

1. **No Node.js or Python runtime** for built-in commands.
2. **Hard deadlines everywhere:** Every IPC call, CDP call, wait, and teardown step is deadline-bounded (`--timeout 15000` default; client enforces `deadline + 2s` wall clock).
3. **Strict driver seam:** No CDP types cross `src/driver/`. Engine logic is unit-tested against `FakeDriver`. A second production driver is out of scope until one is funded.
4. **No silent ref guessing:** Refs (`e12`, and `f1e3` inside a frame) are never reused within a session. A ref whose element or document was replaced fails fast with `STALE_REF` (exit `5`). It is never re-resolved by role and name.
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

## 4. Planned CLI Surface & Exit Codes

[PLAN.md §4](../PLAN.md#4-launch-cli-contract) is the contract. Command names, flags, session syntax, and ref grammar follow Playwright CLI. Output is Snap CLI's own.

- **Core commands:** `open`, `goto`, `snapshot`, `click`, `fill`, `check`, `press`, `eval`, `close`.
- **Global flags:** `-s=<name>` or `--session` (`SNAP_SESSION`), `--json` (`SNAP_JSON=1`), `--timeout` (`SNAP_TIMEOUT`, default `15000`), `--settle` (`SNAP_SETTLE`, default `0`), `--max-chars` (`SNAP_MAX_CHARS`, default `12000`), `--mode` (`SNAP_MODE`, default `interact`).
- **Settling:** an action waits for the navigation and requests it starts. `--settle <ms>` adds a fixed wait.
- **Failures** carry a class, a code, a retry hint, and the observation. A `TIMEOUT` also carries `details.phase` and `details.last_state`. The `target` class has two exit codes on purpose: 5 asks for a new snapshot, and 6 means the element exists and cannot be acted on yet.
- **Output modes:** text and `--json` are both unattended and share exit codes. `close` on an absent session exits 0.

| Exit | Class | Error codes |
|---|---|---|
| `0` | — | Success |
| `1` | `internal` | `INTERNAL` |
| `2` | `usage` | `USAGE` |
| `3` | `browser` | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` |
| `4` | `timeout` | `TIMEOUT` |
| `5` | `target` | `STALE_REF`, `REF_NOT_FOUND`, `INACCESSIBLE` |
| `6` | `target` | `NOT_ACTIONABLE`, `OCCLUDED` |
| `7` | `effect` | `NO_EFFECT` (`--expect-change` only) |
| `8` | `navigation` | `NAVIGATION_FAILED`, `NETWORK_FAILED` |
| `9` | `session` | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` |
| `10` | `policy` | `POLICY_DENIED` |
| `11` | `unknown` | `UNKNOWN` |

## 5. Benchmark

The benchmark measures any browser CLI against offline fixtures, judges each trial against independent evidence, and writes raw results. It is the instrument for every gate in [PLAN.md §7](../PLAN.md#7-gates). Nothing in it is linked into the `snap-cli` binary.

```text
cargo xtask bench
      │  options, run.json, scratch dirs, arm order, metadata.json
      ▼
┌───────────────┐  Op   ┌───────────────────┐ argv + isolated env ┌─────────────────────────┐
│ scenario::*   │ ────▶ │ adapter::         │ ───────────────────▶ │ process::run_contained  │──▶ tool ──▶ browser
│ (tool-neutral)│       │ ToolAdapter       │                      │ stops child on overrun  │        │
└──┬─────────┬──┘       └───────────────────┘                      └─────────────────────────┘        │
   │         │ what really happened in the page                                                        │
   │         └──────────── fixture::Witness ◀── fixture::FixtureServer ◀── events reported by the page ┘
   │ records                which processes are ours: process::ProcessTable (pid + start time)
   ▼
record::Recorder ──▶ results.jsonl, artifacts/ ──▶ report::Report ──▶ report.md, gate eligibility
```

| Module in `snap-testkit` | Interface | Hides |
|---|---|---|
| `fixture` | `FixtureServer::start`, `.url(path)`, `trait Witness { collect, left, request }` | Embedded pages, the generated catalog and nesting pages, the `/slow` endpoint, a `/refuse` redirect to the reserved client port of a loopback connection, the request log, requested event logs and one-shot reports on page departure, bounded reads, writes, and shutdown |
| `process` | `run`, `run_contained`, `ProcessTable::capture`, `Identity`, `KillPermit`, `kill_verified` | Process groups, kill and reap at the deadline, exit time against pipe end-of-file, capped capture, `ps` parsing, identity re-checks before a signal |
| `adapter` | `trait ToolAdapter`, `Op`, `ArmDirs`, `isolated_env`, `find_ref` | Each tool's command syntax, settings, stated timeouts, ref notation, and how the tool itself names its daemon |
| `scenario` | `Scenario::run(env, trials)`, `Scenario::cases()`, `Scenario::plan(trials)` | The scripts for every case, which processes a session owns, how a trial is judged, and which critical classes an observation matches |
| `record` | `Recorder::create`, `.write`, `read_records -> Records` | JSON Lines layout, schema and sequence stamping, owner-only files, integrity checks |
| `metrics`, `report` | `Summary`, `wilson_95`, `hang_threshold`, `Verdict`, `Report::from_records`, `repeatability`, `metadata_mismatches` | Percentiles, intervals, eligibility of samples, the rate's case set, coverage checks, Markdown tables |

Rules the benchmark keeps:

- **The adapter is the only seam for tools.** Scenarios never name a tool. `PlaywrightCli` and `AgentBrowser` are the adapters today, and Snap CLI is added in the Core stage.
- **The witness is the seam for evidence.** Scenarios ask a `Witness` what happened in a page. `FixtureServer` is the production adapter and tests use a scripted one, so verdict logic is covered without a browser.
- **Verdicts need independent evidence.** A trial is pass, fail, or inconclusive. A failed setup step or unreadable evidence is inconclusive. It is never a pass.
- **Edge cases use fresh control sessions.** A persisted restore swaps the target and starts the witness poll. A delayed button marks its arrival before insertion. Navigation checks join request timestamps to document evidence or recovery. A long session name must leave the control responsive and either open and close cleanly or be refused without a request or unexplained processes.
- **Deadlines cover exit and output.** The later of exit and pipe closure determines whether the command exceeded its deadline. The default runner stops only its overrunning child via the held handle. Helpers also have deadlines.
- **Disposable runs require two explicit settings.** Only `--disposable-runner` with `SNAP_BENCH_DISPOSABLE_RUNNER=1` gives the runner a `KillPermit` for group termination on overrun and verified session signals. Otherwise selected `frozen`, `daemon-kill` and `client-kill` trials are inconclusive. For client interruption the runner checks a pending fixture request and a live direct child with PID and start time, signals only the unreaped child handle and verifies the terminating signal. A pass requires the original daemon and a fresh witnessed page.
- **Session ownership requires evidence.** A tool must identify a new daemon for the session and its command line must match. Other processes must have been observed beneath an owned process with an exact profile argument inside the arm’s private directories. Each observation rechecks process ID, start time and ownership evidence. A signal requires a fresh, complete listing. Unattributed survivors make the leak check inconclusive. Only their executable file names are recorded.
- **The cleanup command never signals processes.** `bench-cleanup` checks the run identity and scratch marker, rejects symlinks, and requires a stopped runner, no surviving recorded daemon and no profile in use there.
- **Tools run isolated.** The environment is cleared to a short allowlist, tool state lives in directories created new for the run, and the user's tool configuration is not read. The home directory is kept, because a different home hides the macOS login keychain from the browser and raises a system dialog.
- **Raw results come first.** Each command is appended to `results.jsonl` as it finishes, in a run directory that is created new and readable only by its owner. Reports are derived and can be rebuilt.
- **Reports join commands to trial evidence.** Only confirmed effects contribute successful latency samples. Refusal probes have separate timings. Reports list every critical outcome, including auxiliary closes outside the rate.
- **Hosted G0** runs each pair sequentially on one disposable host. The [manual workflow](../benchmarks/README.md#hosted-g0) keeps evidence private, checks Linux per-class counts and requires both platform jobs to pass.
- **Gate checks fail closed.** The report checks `snap-bench/v3` record shapes, sequence, one final completion and coverage against the four-arm G0 manifest. It verifies run settings, pins, session evidence and cleanup independently of metadata eligibility flags. The manifest requires all 15 scenarios. Back and forward restores and slow and refused navigation have distinct case counts. The five added scenarios report critical outcomes outside the rate defined in PLAN §6.4. Gate comparisons require the same experiment and enforce 10% median drift. Only exploratory comparisons accept `--max-drift`.
- **Process observation is Unix-only for now.** On other systems ownership cannot be proven, the affected trials are inconclusive, and a run is not gate eligible.
