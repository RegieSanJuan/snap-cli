# Snap CLI (`snap-cli`) — Architecture, MVP Spec, Release Plan & Issue Breakdown

| | |
|---|---|
| **Status** | Approved baseline · Phase 0–4 issues filed on GitHub |
| **Date** | 2026-12-05 |
| **Repo** | `https://github.com/RegieSanJuan/snap-cli.git` (private, unborn `main`, 0 commits) |

**Goal:** A single, standalone Rust executable (`snap-cli`) that lets AI coding agents (and humans) drive a real Chromium browser with compact snapshots, verified action receipts, fail-fast refs, and zero zombie processes. Needs no Node.js or Python runtime.

**Architecture:** A thin CLI client talks over local IPC to a per-session background daemon. The daemon owns the Chromium process, a lean custom CDP connection, and snapshot/ref state. A driver-neutral engine (snapshot, refs, actionability, receipts) sits behind an internal `BrowserDriver` seam — Chromium/CDP in MVP, WebDriver BiDi in Phase 4.

**Tech stack:** Rust (edition 2024, MSRV 1.85), `tokio` (current-thread runtime in daemon), `tokio-tungstenite`, `serde`/`serde_json`, `clap`, `thiserror`, `tracing`, `fs4` (file locks), `rustix` (Unix), `windows-sys` (Windows). Tests use `assert_cmd`, `insta`, `tiny_http` (fixtures), `sysinfo` (orphan checks), and `hyperfine` (latency). Releases use `dist` (`cargo-dist`).

## Global Constraints

- Binary name: `snap-cli` (`[[bin]] name = "snap-cli"`). `crates.io` package name is **not** `snap-cli`/`snap_cli` (taken); see §8.
- Built-in commands need no Node.js or Python runtime.
- License: dual `MIT OR Apache-2.0` (`LICENSE-MIT` and `LICENSE-APACHE` at repo root).
- MVP has exactly 10 commands: `open`, `goto`, `snapshot`, `click`, `fill`, `press`, `wait`, `screenshot`, `status`, `close` (+ global `--session`, `--json`, `--timeout`).
- Tier-1 release targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc` (+ static Linux musl extras).
- CI (MVP): build + unit tests on macOS, Linux, and Windows; real headless-Chromium E2E on Linux and macOS (Windows E2E in Phase 2).
- Latency target: < 150 ms p50 for a warm-session IPC command excluding page load (Linux CI).
- No command may hang: every CDP call, IPC call, and wait has a hard deadline.
- Repo writes, commits, pushes, and issue creation wait for Regie's approval.

---

## 1. Product Vision & Agent-First Edge

**Vision:** `snap-cli` is the browser tool an AI agent can call 200 times in a session without blowing its context window, misreading a no-op as success, or leaving 14 orphan Chrome processes behind. It is Playwright-inspired (refs from an accessibility snapshot, actionability checks, `storageState`, traces) while fixing the failure modes coding agents hit in practice.

| # | Pain point (Reddit + `microsoft/playwright-cli` issues) | Stock `playwright-cli` / Playwright MCP | `snap-cli` |
|---|---|---|---|
| 1 | **Snapshot token bloat** (5k–15k+ tokens/step) | Full ARIA YAML snapshot returned after most actions | Snapshots only on demand. Compact one-line-per-node grammar collapses ignored/generic nodes; `--interactive`, `--depth`, and `--max-chars` (default 12,000 chars with truncation footer/hint) bound output. Strict `--json`; `snapshot --diff` in Phase 2. Screenshots write to disk, never base64 on stdout. |
| 2 | **Silent drift / false positives** | Actions report ok once input dispatches | Every `click`/`fill`/`press` returns a **structured receipt** (`url_before`/`url_after`, `value_after`, `changed`, `effects[]`). Hit-test catches occlusion (`OCCLUDED` names covering element). `--expect-change` turns no-ops into exit 7 (`NO_EFFECT`). |
| 3 | **Stale/dead refs across navigations & SPA re-renders** (`#42777`) | Ref resolves to wrong node or hangs until timeout | Monotonic refs (`@e1`, `@e2`, …) never reused within a session, stamped with document **generation** (bumps on cross-document nav). Old-generation or detached nodes fail fast with `STALE_REF` (exit 5) + hint `snap-cli snapshot`. Same-doc `pushState` preserves connected refs. |
| 4 | **Zombie Chrome, lock collisions, hanging commands** (`#475`, `#483`, `#489`, `#1458`, `#41530`) | Shared browser/profile locks, hanging CLI calls, leaked Chrome processes | Hard deadline on every CDP/IPC call + client wall clock. Truly detached daemon (`setsid`, no inherited stdio fds, Windows breakaway + self-job). Teardown escalates `Browser.close` → `SIGTERM` → `SIGKILL` on process group + temp profile delete. Linux `PDEATHSIG`, Windows job object, macOS stale-lock reaper. Isolated `--session <name>` prevents lock collisions. |
| 5 | **Auth / fresh-profile friction, flaky `--cdp` attach** | Attaching hangs on suspended tabs | Phase 2 adds `--cdp-url` attach with **per-target timeouts** (skips suspended/discarded tabs) + `--profile <dir>` dedicated persistent profiles (Chrome 136+ safe). |

Additional differentiators:
- **Single static-feel binary:** ~5–8 MB, no `npm i`, shell/PowerShell installers.
- **Agent-safe secrets:** `fill @e2 -` reads from stdin (never in argv/`ps`/history); password values render as `"••••"` in snapshots & receipts.
- **Dialogs never freeze sessions:** `alert`/`confirm`/`prompt` are auto-handled in MVP and reported in `effects`.

---

## 2. Settled Decisions Summary

| ID | Topic | Decision |
|---|---|---|
| N1 | Name / repo / binary | **Snap CLI**. Repo & binary `snap-cli` (avoids Ubuntu `/usr/bin/snap`). |
| N2 | `crates.io` | `snap_cli` is taken (`-`/`_` equivalent). Publish under another crate name with `[[bin]] name = "snap-cli"`. **Checked 2026-12-05: `snap-browser-cli`, `snap-browser`, `snapcli` are available.** Walkthrough in §8. |
| Q1 | Positioning | Agent-first, Playwright-inspired, standalone Rust, zero Node/Python; selective interop later, not flag parity. |
| Q2 | Session architecture | Auto-spawned background daemon per named session over local IPC (UDS on macOS/Linux, named pipe on Windows), idle timeout + `close` / `close --all`. |
| Q3 | Browser provisioning | MVP auto-detects system Chrome/Chromium/Edge/Brave + `--browser-path` / `SNAP_BROWSER_PATH` (headless default, `--headed`). Phase 2 adds `snap-cli install` (Chrome for Testing). |
| Q4 | MVP command surface | 10 commands: `open`, `goto`, `snapshot`, `click`, `fill`, `press`, `wait`, `screenshot`, `status`, `close` + `--session`, `--json`, `--timeout`. |
| Q5 | MVP success criteria | Local demo form on ephemeral localhost port for demo + offline CI E2E (happy path, stale refs, traps, zero orphans, warm p50 < 150 ms). |
| Q6 | Snapshot / refs / receipts | AXTree + DOMSnapshot enrichment, monotonic `@eN` refs (`backendNodeId`, generation-scoped), compact text + `--json` + filters, structured receipts & typed errors. |
| Q7 | Roadmap | Phase 2: agent power & daily workflows; Phase 3: mocking, tracing, video, codegen; Phase 4: Firefox/WebKit via BiDi behind `BrowserDriver` + selective Playwright compat. |
| Q8 | License / platforms | Dual `MIT OR Apache-2.0`; 5 Tier-1 targets; CI unit tests on macOS/Linux/Windows, E2E on Linux + macOS (Windows E2E in Phase 2). |
| Q9 | Distribution | Tagged GitHub Releases (`v0.1.0+`) via `dist` (archives, SHA256, shell/PowerShell installers); optional Homebrew tap & `crates.io` once public. |

---

## 3. System Architecture & Rust Workspace Design

### 3.1 Runtime topology

```text
 agent / human shell
        │  argv
        ▼
┌──────────────────┐   framed JSON over UDS / named pipe   ┌──────────────────────────────────────────┐
│ snap-cli (client)│ ─────────────────────────────────────▶ │ snap-cli __daemon --session <name>       │
│  short-lived     │ ◀───────────────────────────────────── │  (detached, one per session)             │
│  parse → call →  │      one request per connection        │  ┌────────────┐  ┌─────────────────────┐ │
│  render → exit   │                                        │  │ server +   │→ │ Engine<D: Driver>   │ │
└──────────────────┘                                        │  │ executor   │  │ snapshot/refs/acts  │ │
        │ (spawns if absent, waits on readiness pipe)       │  └────────────┘  └─────────┬───────────┘ │
        └──────────────────────────────────────────────────▶│                  ChromiumDriver (CDP)    │
                                                            └──────────────────────────┬───────────────┘
                                                                     WebSocket (MVP) / │ pipe (D2 spike)
                                                                                       ▼
                                                                      Chrome/Edge/Brave/Chromium
                                                                      (own process group / job, temp profile)
```

### 3.2 Workspace layout

**Recommendation:** A **3-member workspace with one published package** (`crates/snap-cli/`), enforcing boundaries via `pub(crate)` deep modules while keeping `crates/snap-testkit/` and `xtask/` as `publish = false`. Single published package avoids multi-crate release coordination on `crates.io`.

```text
snap-cli/                                   # repo root
├── Cargo.toml                              # [workspace], workspace.package, workspace.dependencies, workspace.lints
├── Cargo.lock                              # committed (binary project)
├── rust-toolchain.toml                     # pinned stable, rustfmt + clippy
├── rustfmt.toml · deny.toml · .editorconfig
├── dist-workspace.toml                     # added in P1-17
├── LICENSE-MIT · LICENSE-APACHE · README.md · CHANGELOG.md · CONTRIBUTING.md · SECURITY.md
├── .github/
│   ├── workflows/{ci.yml, e2e.yml, release.yml}
│   ├── ISSUE_TEMPLATE/{bug.yml, feature.yml} · pull_request_template.md · dependabot.yml
├── docs/
│   ├── architecture.md · cli-reference.md · agents.md · schema/snap-cli-v1.json · adr/0001-cdp-client.md …
├── crates/
│   ├── snap-cli/                           # THE published crate (D3 name), [[bin]] name="snap-cli"
│   │   ├── src/
│   │   │   ├── main.rs                     # ≤40 lines: dispatch cli::run or daemon::run (__daemon)
│   │   │   ├── cli/      {mod,args,render_text,render_json,exit}.rs
│   │   │   ├── protocol/ {mod,frame,messages,error}.rs
│   │   │   ├── client/   {mod,spawn}.rs
│   │   │   ├── daemon/   {mod,server,executor,lifecycle}.rs
│   │   │   ├── session/  {mod,paths,state,lock,reap}.rs
│   │   │   ├── platform/ {mod,unix,windows}.rs
│   │   │   ├── browser/  {mod,discover,launch}.rs
│   │   │   ├── cdp/      {mod,transport,connection,events}.rs + methods/{target,page,runtime,dom,dom_snapshot,accessibility,input,browser}.rs
│   │   │   ├── driver/   {mod,fake}.rs + chromium/{mod,lifecycle,capture,interact}.rs
│   │   │   └── engine/   {mod,refs,wait}.rs + snapshot/{model,collapse,filter,text,json}.rs + act/{actionability,receipt,keyboard}.rs
│   │   └── tests/        cli_contract.rs · e2e.rs (required-features = ["e2e"]) · e2e/{flow,stale,orphans,hang,traps}.rs
│   └── snap-testkit/                       # publish = false — fixture server, HTML fixtures, orphan checks
│       ├── src/{lib,server,orphans}.rs
│       └── fixtures/{signup.html,traps.html,spa.html,slow.html}
└── xtask/                                  # publish = false — `cargo xtask demo | bench | e2e`
```

### 3.3 Deep module map

| Module | Narrow interface | Hides |
|---|---|---|
| `cli` | `cli::run(argv) -> ExitCode` | clap grammar, env fallbacks, text/JSON rendering, error→exit mapping, `goto` auto-start |
| `protocol` | `Request`, `Response`, `ErrorCode`, `write_frame`/`read_frame`, `PROTOCOL_VERSION` | 4-byte length-prefixed framing, 16 MiB cap, versioned serde, hello/token handshake |
| `client` | `SessionClient::{connect, connect_or_spawn, call}` | socket paths, spawn lock, readiness pipe, stale reaping, client wall-clock cap |
| `session` | `SessionDir::resolve`, `SessionState::{read,write}`, `DaemonLock::try_acquire`, `reap_stale`, `list` | OS state roots, macOS 104-byte `sun_path` fallback, perms (0700/0600, Windows ACL), pid/marker verification |
| `platform` | `spawn_detached`, `release_readiness_pipe`, `ProcessTree::{spawn, pid, root_exited, kill}` | `setsid`, descriptor inheritance, `PR_SET_PDEATHSIG`, process groups, Windows creation flags and per-browser Jobs |
| `browser` | `discover`, `launch` → `LaunchedBrowser::shutdown(deadline, close)` | per-OS search paths/registry, Chrome flags, `DevToolsActivePort` polling, bounded CDP close callback, profile cleanup retries |
| `cdp` | `CdpConnection::connect`, `.attach_page`, `CdpSession::send::<M>(params, dl)`, `.events()` | WebSocket I/O, id correlation, flattened session multiplexing, tolerant decoding, late-reply dropping |
| `driver` | `trait BrowserDriver`, `NodeHandle`, `RawTree`, `ElementState`, `Effects` | CDP target attach, generation tracking, AX/DOMSnapshot merge, hit-test occlusion, input dispatch, dialog auto-handling |
| `engine` | `Engine::<D>::{goto, snapshot, act, wait, screenshot, status}` | node collapsing, filters, monotonic ref registry, text grammar, actionability retry loop, receipt/effect computation, key chords |
| `daemon` | `daemon::run(DaemonConfig) -> !` | accept loop, hello auth, single-flight FIFO executor, disconnect cancellation, idle timer, signal/panic teardown |

### 3.4 CDP layer recommendation

| Criterion | **Custom lean client** (`tokio-tungstenite` + minimal serde structs) | `chromiumoxide` | `headless_chrome` |
|---|---|---|---|
| Binary size & compile time | Smallest & fastest (~30 typed CDP methods) | Large & slow (full generated `chromiumoxide_cdp`) | Medium–large |
| Timeout / cancel safety | Full control: per-call `Deadline`, dropped futures clean up pending id | Global timeout + polled `Handler` owned by crate | Sync thread-based; poor fit for tokio cancellation |
| Chrome version drift | Tolerant decoding (ignore unknown fields/events, `Other(String)` enums) | Strict generated types prone to Chrome drift decode errors | Same class of risk |
| Process / BiDi control | 100% ours via `browser`/`platform` and `BrowserDriver` | Library owns launcher/types; wrapping costs similar effort | Library owns launcher/sync threads |

**Recommendation: build the custom lean CDP client (~2–3k LOC)** behind an internal `Transport` seam (`WebSocketTransport` in MVP; `PipeTransport` optional via D2). `chromiumoxide` remains a contained fallback if spike P0-04 shows unexpected friction. Documented in `docs/adr/0001-cdp-client.md`.

Key MVP CDP methods: `Target.{createTarget,attachToTarget(flatten:true),setDiscoverTargets}`, `Page.{enable,navigate,setLifecycleEventsEnabled,captureScreenshot,getLayoutMetrics,handleJavaScriptDialog}`, `Runtime.{enable,evaluate,callFunctionOn}`, `DOM.{getDocument,resolveNode,describeNode,getContentQuads,getNodeForLocation,scrollIntoViewIfNeeded,focus}`, `DOMSnapshot.captureSnapshot`, `Accessibility.{enable,getFullAXTree,getPartialAXTree}`, `Input.{dispatchMouseEvent,dispatchKeyEvent,insertText}`, `Browser.{close,getVersion,setDownloadBehavior}`, plus lifecycle/navigation/dialog/crash/network events.

### 3.5 Session daemon & IPC architecture

- **Wire protocol:** 4-byte big-endian `u32` length + UTF-8 JSON-RPC 2.0 (capped at 16 MiB before allocation). One request per short-lived connection in MVP; length-prefixing supports Phase 2 streaming (`console --follow`). Client disconnect cancels the in-flight command at the next await point. Protocol mismatch returns `PROTOCOL_MISMATCH` (exit 9).
- **Auth:** Unix `0700` dir / `0600` socket + `peer_cred()` uid match; Windows named pipe explicit current-user-SID DACL + `PIPE_REJECT_REMOTE_CLIENTS`; plus 128-bit session `token` file checked in `hello`.
- **State paths** (session name regex `^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$`, overridable via `SNAP_STATE_DIR`):
  - Linux: `$XDG_RUNTIME_DIR/snap-cli` (fallback `/tmp/snap-cli-$UID`, verifying owner/mode/non-symlink) → `<root>/s/<hash12(name)>.sock`
  - macOS: `$TMPDIR/snap-cli` → `<root>/s/<hash12(name)>.sock` (fallback `/tmp/snap-cli-$UID` if `sun_path` > 100 bytes)
  - Windows: `%LOCALAPPDATA%\snap-cli` → `\\.\pipe\snap-cli-<hash12(userSID)>-<hash12(name)>`
- **Connect-or-spawn:** (1) connect + `hello` (1 s cap); (2) acquire `spawn.lock` (bounded by deadline) and retry (1); (3) non-blocking `daemon.lock` — if acquired, daemon died → `reap_stale` (kill browser pid only if cmdline contains `--snap-cli-session=<name>`, remove stale socket/profile); if lock held, return `DAEMON_UNREACHABLE` (exit 9); (4) spawn detached `snap-cli __daemon`, read one JSON readiness line (`{"ready":true}` or `{"error":...}`), then connect.
- **Process detachment and browser containment** ([ADR 0003](docs/adr/0003-process-containment.md)):
  - POSIX: `setsid()`, mark inherited fds ≥ 3 close-on-exec, stdin `/dev/null`, private readiness pipe redirected to `/dev/null` after ready, stderr to rotated `daemon.log` (5 MiB cap). Browser launch uses `process_group(0)`, Linux `PR_SET_PDEATHSIG(SIGKILL)` from the daemon main thread, and the marker flag `--snap-cli-session=<name>`.
  - Windows: `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB` (retry on `ERROR_ACCESS_DENIED` without breakaway and report `detached:"partial"`). Start the browser suspended, assign it to a private `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job held by the daemon, then resume it.
- **Hard timeouts:** Default `--timeout 15000` ms (`SNAP_TIMEOUT`); client wall-clock cap `deadline + 2 s` → `TIMEOUT` (exit 4). Internal caps: hello 1 s, `Browser.close` 2 s, teardown steps 2 s each, launch 20 s.
- **Graceful teardown (`close`, idle 30 min default, signals, panic hook):** stop accepting → cancel in-flight → `Browser.close` (2 s) → `ProcessTree::kill` with one absolute deadline for escalation and exit verification → delete temp profile (5×200 ms retry) → unlink socket/state/token → exit 0.

### 3.6 Snapshot, ref & action-receipt engine

1. **Capture (main frame in MVP; iframes Phase 2):** merge `Accessibility.getFullAXTree` + `DOMSnapshot.captureSnapshot` (bounds, visibility, computed styles, values, attrs) into driver-neutral `RawTree`.
2. **Collapse & classify:** drop `ignored` nodes (hoisting children), collapse unnamed single-child `generic`/`none`, fold redundant `StaticText`, truncate names at 80 chars. Omit hidden nodes; mark off-viewport nodes `offscreen`. Classify interactive by role, `tabindex >= 0`, or non-inherited `cursor:pointer`.
3. **Monotonic refs:** `(generation, backendNodeId)` keeps the same `@eN` across snapshots in the same generation; counter never reuses IDs within a session. Cross-document navigation bumps `generation`. Stale generation or detached node fails fast with `STALE_REF` (exit 5) — **never silently re-queries by role/name**.
4. **Filters:** `--interactive` (keeps interactive + named context ancestors), `--depth N`, `--max-chars N` (default 12,000; `0` = unlimited, truncates cleanly at whole line with footer).
5. **Actionability (retried 50→100 ms until deadline):** attached (`STALE_REF`), visible (`hidden`), stable across 2 RAFs on `click` (`unstable`), enabled (`disabled`), editable on `fill` (`not_editable`), scroll into view, hit-test `DOM.getNodeForLocation` on `click` (`OCCLUDED` naming occluder).
6. **Effect observation & receipt:** snapshot pre-state + isolated-world `MutationObserver` → run action → settle (wait for committed navigation or 50 ms quiet window up to 500 ms) → report `effects ⊆ {navigation, url_change, dom_mutation, value_change, focus_change, checked_change, dialog, popup}` and `changed = !effects.is_empty()`. `--expect-change` with `changed=false` exits 7 (`NO_EFFECT`).

### 3.7 Internal `BrowserDriver` trait seam

```rust
pub(crate) trait BrowserDriver {
    async fn navigate(&mut self, url: &str, until: LoadState, dl: Deadline) -> Result<Navigation, DriverError>;
    async fn page_info(&mut self, dl: Deadline) -> Result<PageInfo, DriverError>;
    async fn capture(&mut self, dl: Deadline) -> Result<RawTree, DriverError>;
    async fn resolve_css(&mut self, selector: &str, dl: Deadline) -> Result<Vec<NodeHandle>, DriverError>;
    async fn probe(&mut self, node: &NodeHandle, dl: Deadline) -> Result<ElementState, DriverError>;
    async fn begin_observe(&mut self, target: Option<&NodeHandle>, dl: Deadline) -> Result<ObserveToken, DriverError>;
    async fn perform(&mut self, node: Option<&NodeHandle>, action: &Action, dl: Deadline) -> Result<(), DriverError>;
    async fn end_observe(&mut self, token: ObserveToken, settle: Settle, dl: Deadline) -> Result<Effects, DriverError>;
    async fn poll(&mut self, cond: &WaitCondition, dl: Deadline) -> Result<WaitProbe, DriverError>;
    async fn screenshot(&mut self, opts: &ShotOpts, dl: Deadline) -> Result<Image, DriverError>;
    async fn shutdown(self, grace: Duration) -> ShutdownReport;
}
```

Real seam from day one: `ChromiumDriver` in production, `FakeDriver` in unit tests. Phase 4 `BiDiDriver` implements `capture` via JS-computed AX approximation (since WebDriver BiDi lacks a full AX-tree dump).

---

## 4. MVP CLI Contract (`v0.1.0`)

### 4.1 Global flags & JSON envelope

- `--session <name>` (`SNAP_SESSION`, default `default`)
- `--json` (`SNAP_JSON=1`) — single JSON envelope on stdout for success & error (`schema: "snap-cli/v1"`)
- `--timeout <ms>` (`SNAP_TIMEOUT`, default `15000`)
- `-v, --verbose` (`SNAP_LOG=debug`, diagnostics to stderr only)

### 4.2 Commands (10 MVP commands)

| Command | Syntax | Key behavior |
|---|---|---|
| `open` | `snap-cli open [<url>] [--headed] [--browser chrome\|chromium\|edge\|brave] [--browser-path <p>] [--viewport <W>x<H>] [--idle-timeout <dur>]` | Starts/reuses session (default viewport `1280x720`). Reports `ignored_options` if reused with conflicting flags. |
| `goto` | `snap-cli goto <url> [--wait-until load\|domcontentloaded\|networkidle\|commit]` | Default `load`. Auto-starts session if none exists (D4). Receipt: `url_before/after`, `status`, `title`, `generation`. |
| `snapshot` | `snap-cli snapshot [--interactive] [--depth <n>] [--max-chars <n>]` | Compact text default + `--json` flat document-order `nodes` with `depth`. |
| `click` | `snap-cli click <target> [--expect-change]` | Actionability checks + structured receipt. |
| `fill` | `snap-cli fill <target> <value\|-> [--expect-change]` | `-` reads stdin; passwords masked as `••••`; reports `value_after` & `value_matches`. |
| `press` | `snap-cli press <key> [--target <target>] [--expect-change]` | Named keys, printable ASCII, chords (`Control+a`, `ControlOrMeta+Enter`). |
| `wait` | `snap-cli wait <ms>` \| `--text <s>` \| `--text-gone <s>` \| `--target <t> [--state ...]` \| `--url <glob>` \| `--load ...` | `TIMEOUT` includes `details.last_state`. |
| `screenshot` | `snap-cli screenshot [<path>] [--full-page] [--target <t>] [--format png\|jpeg]` | Client writes file relative to caller cwd; prints path/bytes/dimensions (never base64). |
| `status` | `snap-cli status [--all]` | Session, pids, browser version, URL, generation, last `snapshot_id`, idle remaining. Missing session exits 0 (`running:false`). |
| `close` | `snap-cli close [--all] [--force]` | Teardown receipt (`browser_exit`, `profile_removed`). Missing session exits 0 (idempotent). |

### 4.3 Example outputs

```text
$ snap-cli snapshot
# s3 · http://127.0.0.1:51234/signup.html · "Create account — Snap Demo" · 11 nodes (5 interactive)
heading "Create account" level=1
form "Sign up"
  textbox "Email" @e1 required type=email value=""
  textbox "Password" @e2 required type=password
  checkbox "I accept the terms" @e3 unchecked
  button "Create account" @e4
  alert "Enter a valid email address"
link "Privacy policy" @e5 href=/privacy.html
```

```text
$ snap-cli fill @e1 ada@example.com
ok fill @e1 textbox "Email" · value_after="ada@example.com" · changed (value_change, dom_mutation×2) · 61ms

$ snap-cli click @e9
error OCCLUDED: @e9 button "Delete" is covered by dialog "Cookie preferences" (div#cookie-banner)
hint: dismiss the covering element first (see `snap-cli snapshot --interactive`)
# exit code: 6
```

### 4.4 Exit codes

| Exit | Error codes | Meaning |
|---|---|---|
| `0` | — | Success |
| `1` | `INTERNAL` | Bug (includes `daemon.log` path) |
| `2` | `USAGE` | Invalid flags, session name, or target |
| `3` | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` | Browser missing/failed/crashed |
| `4` | `TIMEOUT` | Deadline exceeded (`details.phase`, `details.last_state`) |
| `5` | `STALE_REF`, `REF_NOT_FOUND` | Run `snap-cli snapshot` |
| `6` | `NOT_ACTIONABLE` (`hidden\|disabled\|not_editable\|unstable\|ambiguous`), `OCCLUDED` | Element cannot be acted on |
| `7` | `NO_EFFECT` | `--expect-change` set, action ran with zero observable effect |
| `8` | `NAVIGATION_FAILED` | `net::ERR_*`, invalid URL, aborted navigation |
| `9` | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` | `open` first, or `close --force` |

---

## 5. Demo Form Flow & Verification Strategy

- **Self-contained offline fixtures (`crates/snap-testkit/fixtures/`):**
  - `signup.html`: email/password/terms/submit, invalid-email `role=alert`, DOM-replacing success state (`Welcome, Ada!`) — tests full happy path + detached stale ref.
  - `traps.html`: cookie banner overlay, disabled button, no-op button, 800 ms delayed element, 300 ms animated element, `alert()` button, `target=_blank` link.
  - `spa.html`: `pushState` route change keeping nodes + subtree re-render detaching nodes.
  - `slow.html` + `/slow?ms=N`: navigation timeout & `networkidle`.
- **10 automated test groups:** `flow::happy_path`, `stale::after_dom_replacement`, `stale::after_navigation` + `pushstate_keeps_refs`, `traps` (occluded/disabled/no-effect/wait/dialog), `orphans::close_leaves_nothing`, `orphans::daemon_sigkill`, `orphans::parallel_sessions` (4 concurrent), `hang::frozen_daemon` (`SIGSTOP` exits 4 in ≤3.5 s), `hang::agent_pipe_eof` (proves zero inherited stdio), and `cli_contract` (all 3 OSes, no browser needed).
- **Benchmarks & DoD (`v0.1.0`):** `cargo xtask bench` (`hyperfine`) gates Linux warm p50 < 150 ms; stripped binary target ≤ 10 MB; zero orphan processes/temp dirs after E2E sweep; `docs/cli-reference.md` + `docs/agents.md` + `README.md` quickstart verified by `cargo xtask demo`; `v0.1.0` tagged release with all 5 Tier-1 targets + SHA256 + installers.

---

## 6. Phased Roadmap

| Phase | Target | Scope | Key Exit Criteria |
|---|---|---|---|
| **Phase 0 — Bootstrap & CI** | ~2–4 days | Workspace skeleton, dual license, toolchain/lints/cargo-deny, 3-OS CI, templates, throwaway 3-OS CDP/detach spike (`ADR-0001`, `ADR-0002`). | 3-OS CI green on `snap-cli --version`; spike ADRs merged (settles D2). |
| **Phase 1 — MVP `v0.1.0`** | ~4–6 weeks | Full §3–§5 core: daemon/IPC, discovery/launch, lean CDP, `BrowserDriver` + `FakeDriver`, snapshot/refs, 10 commands, receipts, demo fixtures, E2E/orphan/hang/bench CI, docs, `dist` release. | §5 MVP DoD green on Linux + macOS E2E, 3-OS unit/contract tests, Linux p50 < 150 ms, `v0.1.0` release artifacts built. |
| **Phase 2 — Agent Power & Daily Workflows** | `v0.2.x`–`v0.4.x` | `snapshot --diff`, `--within @eN`, `batch`, `--cdp-url` (per-target timeout for suspended tabs), `--profile`, `snap-cli install` (Chrome for Testing), tabs & iframes (`@f1e3`), storage (`storageState`), console/network ring buffers, emulation, PDF, `select`/`check`/`hover`/`type`/`upload`/`scroll`, Windows E2E. | All Phase 2 epics E2E-tested; Windows E2E green; 30-tab attach < 3 s. |
| **Phase 3 — Mocking, Observability & Recording** | `v0.5.x`–`v0.7.x` | `route` (Fetch interception + HAR replay), `trace start/stop` (+ Playwright `.zip` interop spike), `video start/stop` (pure-Rust encoder, feature-gated if >2 MB), `record`/`codegen`. | Offline mocked fixture passes; codegen round-trips demo flow. |
| **Phase 4 — Cross-Browser & Compat** | Post-Phase 3 | `BiDiDriver` (Firefox, WebKit if practical) behind `BrowserDriver`, JS-computed AX approximation, selective Playwright locators (`role=`, `text=`). | Demo flow passes on Firefox with documented capability matrix; zero Node.js. |
| **Release Track** | Parallel | Private `v0.1.0` → Security audit & Go Public → `crates.io` (`v0.2+`) + OIDC Trusted Publishing → Homebrew tap (`RegieSanJuan/homebrew-tap`) → optional code signing. | Public installers + `cargo install` verified clean. |

*Note on private-repo CI minutes:* Run Linux E2E on every PR; run macOS E2E (10× billing multiplier) on `main`, nightly, and `e2e-macos`-labelled PRs.

---

## 7. Proposed GitHub Issue Breakdown

### Phase 0 — `M0 Bootstrap` (4 issues)

| ID | Title | Tier | Deps | Owned paths |
|---|---|---|---|---|
| **P0-01** | Workspace skeleton, dual licensing & repo hygiene | T1 | — | `/Cargo.toml`, `/rust-toolchain.toml`, `/LICENSE-{MIT,APACHE}`, `/README.md`, `crates/snap-cli/`, `crates/snap-testkit/`, `/xtask/` |
| **P0-02** | CI: fmt, clippy, 3-OS test matrix, MSRV & `cargo-deny` | T2 | P0-01 | `/.github/workflows/ci.yml`, `/deny.toml`, `/.github/dependabot.yml` |
| **P0-03** | Issue/PR templates, labels & docs skeleton | T1 | P0-01 | `/.github/ISSUE_TEMPLATE/*`, `/.github/pull_request_template.md`, `/docs/*` |
| **P0-04** | Technical spike: launch + CDP + AXTree + detach on 3 OSes (throwaway branch `spike/cdp`) | T3 | P0-01 | `spike/` (unmerged), `/docs/adr/0001-cdp-client.md`, `/docs/adr/0002-cdp-transport.md` |

### Phase 1 — `M1 MVP v0.1.0` (17 issues, dependency-ordered)

```text
P1-01 testkit ─┐
P1-02 protocol ─┬─ P1-05 client ───────────────┐
P1-03 session ──┤                              │
P1-04 platform ─┴─ P1-06 browser ─ P1-07 cdp ─ P1-08 driver core ─ P1-09 daemon ─ P1-10 cli+open/status/close
                                                     │                                   │
                                   P1-11 snapshot engine ─ P1-12 goto+wait ─ P1-13 actions+receipts ─ P1-14 screenshot
                                                                                         │
                                         P1-15 E2E+orphans+hang+bench ─ P1-16 docs ─ P1-17 release v0.1.0
```

| ID | Title | Tier | Deps | Owned paths | Key verification |
|---|---|---|---|---|---|
| **P1-01** | Test kit: offline fixtures, `FixtureServer` & orphan assertions | T2 | P0-01 | `crates/snap-testkit/**`, `/xtask/src/main.rs` | `cargo test -p snap-testkit` |
| **P1-02** | IPC protocol: length-prefixed frames, messages, error & exit codes | T2 | P0-01 | `src/protocol/**` | `cargo test protocol::` (16 MiB cap, round-trip, exit map) |
| **P1-03** | Session paths, state file, locks & stale reaper | T2 | P0-01 | `src/session/**` | `cargo test session::` (0700/0600, macOS 100B fallback, lock release) |
| **P1-04** | Platform: detached spawn, process-tree kill & browser child setup | T3 | P0-01, P0-04 | `src/platform/**` | `cargo test platform::` on 3 OSes (survives parent group kill, escalation) |
| **P1-05** | Client: connect, connect-or-spawn & wall-clock deadlines | T2 | P1-02..04 | `src/client/**` | `cargo test client::` against fake tokio listener |
| **P1-06** | Browser discovery, launch & graceful shutdown | T2 | P1-04 | `src/browser/**` | Unit tests (fake FS) + Linux/macOS launch E2E |
| **P1-07** | Lean CDP client (flattened sessions, deadlines, tolerant decode) | T3 | P0-04, P1-06 | `src/cdp/**` | `cargo test cdp::` vs mock WS server (timeouts, garbage, drops) |
| **P1-08** | `BrowserDriver` trait, `ChromiumDriver` core & `FakeDriver` | T3 | P1-07 | `src/driver/**` | Driver E2E (`signup.html` capture, generation vs pushState, occlusion) |
| **P1-09** | Daemon: IPC server, single-flight FIFO executor, idle & teardown | T3 | P1-02..04, P1-08 | `src/daemon/**`, `src/main.rs` | `cargo test daemon::` (`FakeDriver`: queue, cancel, idle, teardown) |
| **P1-10** | CLI surface, text/JSON renderers, exit codes + `open`/`status`/`close` | T2 | P1-05, P1-09 | `src/cli/**`, `tests/cli_contract.rs`, `/docs/schema/snap-cli-v1.json` | 3-OS `cli_contract` + E2E `open_status_close` |
| **P1-11** | Snapshot engine: collapse, classify, monotonic refs, filters & renderers | T3 | P1-08, P1-10 | `src/engine/{mod,refs}.rs`, `src/engine/snapshot/**` | `cargo insta test` (4 `FakeDriver` trees) + E2E text/JSON |
| **P1-12** | `goto` (with D4 auto-start) + `wait` (all predicates) | T2 | P1-11 | `src/engine/wait.rs`, `src/cli/args.rs` | E2E `goto_*`, `wait_delayed`, `slow::goto_timeout` |
| **P1-13** | Actions: actionability retry loop, `click`/`fill`/`press`, receipts & `--expect-change` | T3 | P1-11 | `src/engine/act/**`, `src/driver/chromium/interact.rs` | `FakeDriver` retry tests + E2E `happy_path`, `stale::*`, `traps::*` |
| **P1-14** | `screenshot` (viewport, `--full-page`, `--target`, PNG/JPEG) | T1 | P1-11 | `src/engine/mod.rs`, `src/driver/chromium/capture.rs` | E2E PNG magic bytes & dimensions, written relative to caller cwd |
| **P1-15** | Full E2E suite, orphan/hang tests & Linux latency bench in CI | T2 | P1-12..14 | `tests/e2e/**`, `/.github/workflows/e2e.yml`, `/xtask/src/{bench,e2e}.rs` | `cargo xtask e2e` + green CI + p50 < 150 ms |
| **P1-16** | Docs: README quickstart, CLI reference & `<120`-line agent guide | T1 | P1-15 | `/README.md`, `/docs/{cli-reference,agents,architecture}.md` | `cargo xtask demo` matches README verbatim |
| **P1-17** | Release pipeline (`dist`) & `v0.1.0` pre-release/release | T2 | P1-15 | `/dist-workspace.toml`, `/.github/workflows/release.yml`, `/CHANGELOG.md` | `dist plan`, `v0.1.0-rc.1` 7 archives + checksums + `--version` smoke test |

### Phase 2–4 & Release Epics

- **M2 (`Phase 2`):** **E2.1** Token economy (`snapshot --diff`, `--within`, `batch` T3) · **E2.2** Real-browser workflows (`--cdp-url` T3, `--profile`, storage/`storageState`) · **E2.3** Managed browsers (`snap-cli install` CfT T3, `doctor`) · **E2.4** Tabs & iframes (`@f1e3` T3) · **E2.5** Console & network ring buffers · **E2.6** Interaction breadth (`select`/`check`/`hover`/`type`/`upload`/`scroll`/`dialog`) · **E2.7** Emulation & PDF · **E2.8** Windows E2E.
- **M3 (`Phase 3`):** **E3.1** Network mocking (`route` Fetch domain T3, HAR) · **E3.2** Tracing (+ Playwright `.zip` interop spike T3) · **E3.3** Video (`startScreencast` → pure-Rust WebM/GIF) · **E3.4** Action recording / codegen.
- **M4 (`Phase 4`):** **E4.1** WebDriver BiDi driver (`BiDiDriver` T3, JS AX approx T3, Firefox) · **E4.2** Selective Playwright compatibility (`role=`/`text=` locators, `storageState`/trace parity).
- **Release:** **R1** Security audit (T3) & Go Public · **R2** `crates.io` initial publish + OIDC Trusted Publishing · **R3** Homebrew tap (`RegieSanJuan/homebrew-tap`) & optional `scoop`/`winget` · **R4** Optional macOS notarization & Windows Authenticode.

---

## 8. Packaging, Release Engineering & Guided `crates.io` Walkthrough

- **GitHub Releases (`dist`):** `cargo install cargo-dist --locked` → `dist init` (GitHub CI, `shell` + `powershell` installers, 5 Tier-1 targets + `x86_64/aarch64-unknown-linux-musl` static extras = 7 archives + `.sha256` checksums). While repo is private, test via `gh release download`; shell/PowerShell installers activate cleanly once public.
- **Linux `gnu` vs `musl`:** Ship `*-linux-gnu` as Tier-1 (built on `ubuntu-22.04`, glibc 2.35 baseline) + `*-linux-musl` static extras for Alpine/distroless/older glibc (benchmark musl allocator; adopt `mimalloc` if p50 regresses >10%).
- **Dual-license files:** Root `LICENSE-MIT` + `LICENSE-APACHE`, `license = "MIT OR Apache-2.0"`, standard Apache-2.0 contribution clause in `README.md`.
- **`crates.io` package naming (verified 2026-12-05):** `snap-cli`/`snap_cli` is taken; **`snap-browser-cli`** (recommended), `snap-browser`, and `snapcli` are free. With `[package] name = "snap-browser-cli"` and `[[bin]] name = "snap-cli"`, users run `cargo install snap-browser-cli` and invoke `snap-cli`.

### Step-by-step `crates.io` publishing guide (for when you're ready)

1. **Account:** Sign in at `https://crates.io` with GitHub and verify your email in *Account Settings*.
2. **Scoped API token (first publish only):** *Account Settings → API Tokens → New Token* (`publish-new`, `publish-update`, pattern `snap-browser-cli`, 30-day expiry) → run `cargo login` locally (stored in `~/.cargo/credentials.toml`; never commit).
3. **Metadata check:** Confirm `description`, `license = "MIT OR Apache-2.0"`, `repository`, `readme`, ≤5 `keywords`, `categories`, `rust-version`, and `exclude` (omit fixtures).
4. **Dry run:** `cargo package -p snap-browser-cli --list` and `cargo publish -p snap-browser-cli --dry-run`.
5. **First publish:** `cargo publish -p snap-browser-cli` *(permanent — versions can only be yanked, never overwritten)*.
6. **Verify:** In a clean shell, run `cargo install snap-browser-cli && snap-cli --version`.
7. **Switch to Trusted Publishing (OIDC):** On the crate's `crates.io` settings, link `RegieSanJuan/snap-cli` + `publish.yml` so GitHub Actions publishes with zero stored tokens; then revoke the temporary step-2 token.
8. **Future releases:** Bump version, update `CHANGELOG.md`, push tag `vX.Y.Z` → `dist` builds prebuilt binaries and `publish.yml` publishes to `crates.io`.

---

## 9. Open Technical Decisions for Final Sign-Off

| ID | Decision | Recommendation | Rationale |
|---|---|---|---|
| **D1** | Accept `css=<selector>` escape-hatch targets alongside `@eN` refs in MVP? | **Yes** (with actionability + receipts, no staleness guarantee) | Helps humans and scripted CI (~1 day cost) while `docs/agents.md` steers coding agents to `@eN` refs. |
| **D2** | CDP transport for launched browsers: WebSocket (`--remote-debugging-port=0`) vs `--remote-debugging-pipe`? | **WebSocket in MVP** behind internal `Transport` seam; evaluate pipe in Phase 2 via spike P0-04 | One transport shared with `--cdp-url`; pipe can later give macOS kernel-level orphan guarantees without opening a localhost port. |
| **D3** | `crates.io` package name (`[[bin]] name = "snap-cli"` stays unchanged) | **`snap-browser-cli`** | Verified free today, descriptive, avoids confusion with existing `snap_cli`. |
| **D4** | Should `goto` auto-start a session with defaults when none exists? | **Yes, `goto` only** (`auto_started: true` in receipt; other commands return `SESSION_NOT_FOUND`) | Saves agents a round-trip on the most common first step without letting `click`/`fill` silently spawn browsers. |
