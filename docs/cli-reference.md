# Snap CLI reference

> **Status.** Only `--help` and `--version` are implemented. Everything below
> is the planned launch contract. It is built only if the benchmark gates in
> [PLAN.md §7](../PLAN.md#7-gates) pass.

Command names, flags, session syntax, and ref grammar follow Playwright CLI, so
an agent that knows `playwright-cli` can use the same command lines. The output
format is Snap CLI's own. See [PLAN.md §4](../PLAN.md#4-launch-cli-contract)
for the contract.

## Global flags and environment

| Flag | Environment | Planned behavior |
| --- | --- | --- |
| `-s=<name>`, `--session <name>` | `SNAP_SESSION` | Selects a named session. Defaults to `default`. |
| `--json` | `SNAP_JSON=1` | Writes one JSON document to stdout on success or failure. |
| `--timeout <ms>` | `SNAP_TIMEOUT` | Sets the deadline in milliseconds. Defaults to `15000`. |
| `--settle <ms>` | `SNAP_SETTLE` | Adds a fixed wait after each action. Defaults to `0`. |
| `--max-chars <n>` | `SNAP_MAX_CHARS` | Caps page output. Defaults to `12000`. `0` removes the cap. |
| `--mode inspect\|interact` | `SNAP_MODE` | Selects the policy mode. Defaults to `interact`. |
| `-v`, `--verbose` | `SNAP_LOG=debug` | Writes diagnostics to stderr. |

`open` resolves `--browser-path`, then `SNAP_BROWSER_PATH`, then `--browser`.
With no selection, it tries Chrome, Chromium, Edge, and Brave in that order.
`SNAP_STATE_DIR` overrides the session state directory.
`SNAP_NO_SANDBOX=1` opts out of Chromium's sandbox and emits a warning to stderr.

## Core commands

| Syntax | Planned behavior |
| --- | --- |
| `open [url]` | Starts or reuses the session's browser. Headless by default. |
| `goto <url>` | Navigates the session. |
| `snapshot` | Prints the page as one line per element: `- role "name" [attributes] [ref=e12]`. Output is capped by `--max-chars`, with a notice when truncated. |
| `click <ref>` | Checks that the element is attached, visible, enabled, and not covered, then clicks it. |
| `fill <ref> <text>` | Replaces the value of an editable element. `-` reads the text from stdin. |
| `check <ref>` | Checks a checkbox or radio button. |
| `press <key>` | Presses a named key or chord such as `Enter` or `Control+a`. |
| `eval <func>` | Evaluates `() => expression` in the page and prints the result. |
| `close` | Closes the browser and ends the session. An absent session exits 0. |

Refs come from the most recent snapshot. A ref inside a frame carries a frame
prefix, such as `f1e3`. A ref whose element or document was replaced fails with
`STALE_REF` and no input is sent. It is never matched to another element by
role and name, even when a replacement looks identical.

After an action, the command waits for the navigation and requests the action
started, then returns a receipt of what changed. `--settle <ms>` adds a fixed
wait for pages that update on a timer. `--expect-change` turns an action with
no observable effect into exit 7.

## Policy modes

`--mode inspect` refuses `click`, `fill`, `check`, `press`, `eval`, uploads, and
dialog acceptance, and blocks page requests other than GET and HEAD. `--mode
interact` allows the core workflow. A denial returns `POLICY_DENIED`.

No mode guarantees that browsing has no side effects. A GET can change server
state, the page's own scripts still run, and network egress is bounded only by
the machine. [PLAN.md §5](../PLAN.md#5-launch-capabilities) lists what is and
is not enforceable.

## Redaction

Password field values, configured secrets, `Authorization`, `Cookie` and
`Set-Cookie` headers, and sensitive URL parameters are redacted by default in
output, receipts, logs, and saved artifacts. Screenshots, visible page text,
and `eval` results are not covered.

## Failures and exit codes

With `--json`, a failure carries `class`, `code`, `retryable`, a hint, and what
was observed. It does not state whose fault the failure was. A `TIMEOUT` also
carries `details.phase`, the step that was running, and `details.last_state`.

Text and JSON modes use the same exit codes, and neither ever prompts. The
`target` class has two exit codes on purpose: 5 asks for a new snapshot, and 6
means the element exists and cannot be acted on yet.

| Exit | Class | Codes | Meaning |
| --- | --- | --- | --- |
| 0 | | | Success, including `close` on an absent session. |
| 1 | `internal` | `INTERNAL` | Internal error. Includes the path to `daemon.log`. |
| 2 | `usage` | `USAGE` | Invalid flags, session name, or target. |
| 3 | `browser` | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` | The browser is missing, failed to launch, or crashed. |
| 4 | `timeout` | `TIMEOUT` | The command exceeded its deadline. |
| 5 | `target` | `STALE_REF`, `REF_NOT_FOUND`, `INACCESSIBLE` | Take a new snapshot and select a current ref. |
| 6 | `target` | `NOT_ACTIONABLE`, `OCCLUDED` | The target cannot be acted on. |
| 7 | `effect` | `NO_EFFECT` | An action with `--expect-change` ran with no observable effect. |
| 8 | `navigation` | `NAVIGATION_FAILED`, `NETWORK_FAILED` | Invalid URL, network error, or aborted navigation. |
| 9 | `session` | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` | The session is missing, unreachable, or using an incompatible protocol. |
| 10 | `policy` | `POLICY_DENIED` | The policy mode refused the command or request. |
| 11 | `unknown` | `UNKNOWN` | The failure matched no class. |
