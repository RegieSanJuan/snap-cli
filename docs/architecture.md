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
  - `src/platform/` — isolated OS process code (`unsafe` allowed only here): POSIX `setsid` + fd close + `process_group(0)` + Linux `PR_SET_PDEATHSIG`; Windows breakaway + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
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
5. **No inherited stdio or orphan browsers:** Daemons detach cleanly (`setsid` / Windows breakaway) and close inherited fds so AI agent tool runners never hang waiting for pipe EOF. Browser children carry `--snap-cli-session=<name>` for safe reaping.
6. **Secret hygiene:** `fill <target> -` reads from stdin; password inputs mask values as `••••` in snapshots and receipts; `0700`/`0600` Unix perms and current-user-SID Windows pipe DACL + 128-bit session token.
7. **Safety lints:** Workspace sets `unsafe_code = "deny"` with a module-level `allow` strictly confined to `src/platform/`.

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
