# Snap CLI reference

> **Phase 0 status.** Only `--help` and `--version` are implemented in P0-01.
> The commands, flags, and output below are planned for Phase 1 (`v0.1.0`).

See [PLAN.md §4](../PLAN.md#4-mvp-cli-contract-v010) for the MVP contract.

## Global flags and environment

| Flag | Environment | Planned behavior |
| --- | --- | --- |
| `--session <name>` | `SNAP_SESSION` | Selects a named session. Defaults to `default`. |
| `--json` | `SNAP_JSON=1` | Writes one JSON envelope to stdout on success or error. |
| `--timeout <ms>` | `SNAP_TIMEOUT` | Sets the deadline in milliseconds. Defaults to `15000`. |
| `-v`, `--verbose` | `SNAP_LOG=debug` | Writes diagnostics to stderr. |

`open` resolves `--browser-path`, then `SNAP_BROWSER_PATH`, then `--browser`.
With no selection, it tries Chrome, Chromium, Edge, and Brave in that order.
An invalid path override or an unavailable requested browser returns `BROWSER_NOT_FOUND`.
`SNAP_STATE_DIR` overrides the session state directory.
`SNAP_NO_SANDBOX=1` opts out of Chromium's sandbox and emits a warning to stderr.

## JSON envelope

The planned JSON envelope identifies its format with `"schema": "snap-cli/v1"`.
The version marker is shared by successful results and errors. Phase 1 issue
P1-10 owns the full schema. Error details include `details.phase` and
`details.last_state` for timeouts where applicable.

## MVP commands

Run these subcommands with `snap-cli`.

| Syntax | Planned behavior |
| --- | --- |
| `open [<url>] [--headed] [--browser chrome\|chromium\|edge\|brave] [--browser-path <p>] [--viewport <W>x<H>] [--idle-timeout <dur>]` | Starts or reuses a session. Defaults to headless with a `1280x720` viewport. Reports `ignored_options` when reusing a session with conflicting options. |
| `goto <url> [--wait-until load\|domcontentloaded\|networkidle\|commit]` | Auto-starts the session if needed. Defaults to waiting for `load`. Reports `url_before`, `url_after`, `status`, `title`, and `generation`. |
| `snapshot [--interactive] [--depth <n>] [--max-chars <n>]` | Returns compact text by default or flat, document-order JSON `nodes` with `depth`. The text limit defaults to 12,000 characters. Use `--max-chars 0` for unlimited text. |
| `click <target> [--expect-change]` | Checks actionability and returns an action receipt. |
| `fill <target> <value\|-> [--expect-change]` | Reads stdin when the value is `-`. Reports `value_after` and `value_matches`, with password values masked as `••••`. |
| `press <key> [--target <target>] [--expect-change]` | Accepts named keys, printable ASCII, and chords such as `Control+a` and `ControlOrMeta+Enter`. Returns an action receipt. |
| `wait <ms>` \| `wait --text <s>` \| `wait --text-gone <s>` \| `wait --target <t> [--state ...]` \| `wait --url <glob>` \| `wait --load ...` | Waits for the selected duration or predicate. A timeout includes `details.last_state`. |
| `screenshot [<path>] [--full-page] [--target <t>] [--format png\|jpeg]` | Writes a file relative to the caller's working directory and reports its path, byte count, and dimensions. |
| `status [--all]` | Reports session and process details, browser version, URL, generation, last `snapshot_id`, and remaining idle time. An absent session reports `running:false` and exits 0. |
| `close [--all] [--force]` | Tears down the session and reports `browser_exit` and `profile_removed`. An absent session exits 0. |

Targets accept snapshot refs such as `@e1` and explicit selectors such as
`css=#email`. Action receipts report `changed` and `effects`. A successful
action can have no observable effect, so use `--expect-change` when a change is
required. See the [agent guide](agents.md) for the snapshot and action loop.

## Exit codes

| Exit | Error codes | Meaning |
| --- | --- | --- |
| 0 | | Success, including `status` or `close` on an absent session. |
| 1 | `INTERNAL` | Internal error. Includes the path to `daemon.log`. |
| 2 | `USAGE` | Invalid flags, session name, or target. |
| 3 | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` | The browser is missing, failed to launch, or crashed. |
| 4 | `TIMEOUT` | The command exceeded its deadline. |
| 5 | `STALE_REF`, `REF_NOT_FOUND` | Take a new snapshot and select a current ref. |
| 6 | `NOT_ACTIONABLE`, `OCCLUDED` | The target cannot be acted on. |
| 7 | `NO_EFFECT` | An action with `--expect-change` ran with no observable effect. |
| 8 | `NAVIGATION_FAILED` | Invalid URL, network error, or aborted navigation. |
| 9 | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` | The session is missing, unreachable, or using an incompatible protocol. |
