# Snap CLI (`snap-cli`) — Roadmap, Launch Contract, Gates & Issue Plan

| | |
|---|---|
| **Status** | Benchmark-first redesign, approved by the owner on 2026-12-21. Replaces the phased plan of 2026-12-05. |
| **Evidence** | [docs/research/2026-12-21-product-deliberation.md](docs/research/2026-12-21-product-deliberation.md) and [ADR 0004](docs/adr/0004-benchmark-first-direction.md) |
| **Repo** | `https://github.com/RegieSanJuan/snap-cli` · tracking issue [#48](https://github.com/RegieSanJuan/snap-cli/issues/48) |

**Goal:** A browser command that an agent harness or CI job can call unattended. It speaks Playwright CLI's commands, returns inside its deadline every time, says precisely what went wrong, never acts on the wrong element, and leaves nothing behind.

**Approach:** Measure first. A tool-neutral benchmark of the incumbent CLIs is the first deliverable. A two-week minimal core must then beat numerical gates on that benchmark, or the project stops. Launch capabilities are built only after that.

**What is not claimed:** Nothing measured so far shows that Snap CLI will meet its targets. Rust is an implementation choice. The research found that a native stack changes per-command start-up, daemon memory, and the need for Node. It does not change waits, browser work, or reliability.

**Tech stack:** Rust (edition 2024, MSRV 1.85), `tokio` (current-thread runtime in the daemon), `tokio-tungstenite`, `serde`/`serde_json`, `clap`, `libc` (Unix), `windows-sys` (Windows). The benchmark and its fixtures live in `crates/snap-testkit` and `xtask` and are never linked into the binary.

## Global Constraints

- Binary name: `snap-cli` (`[[bin]] name = "snap-cli"`). The `crates.io` package is `snap-browser-cli`; see §10.
- Built-in commands need no Node.js or Python runtime. The benchmark may install competitor CLIs with npm. That is development tooling and is never a runtime dependency.
- License: dual `MIT OR Apache-2.0`.
- No command may hang: every CDP call, IPC call, wait, and teardown step has a hard deadline.
- A ref is never silently re-resolved to a different element.
- The production CLI stays behind benchmark results. No stage starts before the gate in front of it passes.
- Repository pushes, issue changes, and publication wait for the owner's approval.

---

## 1. Product Direction

**Audience:** people who build agent harnesses, sandboxes, and CI pipelines. Their harness kills a tool call after N seconds, and they need every browser command to return inside that deadline and leave no process behind.

**Position against the incumbents** (measured on one macOS machine with Edge; see the research report for method and limits):

| Target the owner set | What the evidence says | Still unproven |
|---|---|---|
| At least 2× faster than Playwright CLI on slow operations | Playwright CLI's slow operations cost about 120 ms of Node client start-up plus a documented 500 ms settle wait. Its daemon answers in 1 to 2 ms. | Playwright CLI with the wait set to 0 is already 4 to 5 times faster than its default. A fair claim is measured at equal post-action freshness. |
| Competitive with `agent-browser` | Same architecture class, so plausible. | `agent-browser` runs at 4 to 53 ms per command. No speed win is expected. |
| Measurably fewer critical failures | Both incumbents show critical failures on the fixtures: a wrong-element click, a hang, and orphaned processes. | Whether Snap CLI avoids them. |
| Familiar Playwright CLI syntax | Command shapes are simple. | How far compatibility must go for an agent to switch without a new skill file. |

**Why users would switch:** the trackers of both incumbents are dominated by hangs, orphaned browsers, attach failures, and install problems. Performance is about 1% of complaints. The product claim is therefore reliability under supervision, with speed as a guard rail.

---

## 2. Settled Decisions

| ID | Topic | Decision |
|---|---|---|
| N1 | Name / repo / binary | **Snap CLI**. Repo and binary `snap-cli`. |
| N2 | `crates.io` | Package `snap-browser-cli` with `[[bin]] name = "snap-cli"`. |
| R1 | Goal and ranking | A widely adopted open-source product. Reliability first, then speed, then token cost. Stop if no meaningful edge can be shown. |
| R2 | Method | Benchmark first. Outcome matters more than ownership. Publish neutral side-by-side results once approved. Upstream issue filing is on hold. |
| R3 | Command surface | Playwright CLI's command names, flags, session syntax, and ref grammar, with Snap CLI's own structured output. Core browser workflow first. |
| R4 | Launch scope | Six capabilities: policy modes, failure classification, frame-scoped refs, default redaction, WebSocket and SSE monitoring, unattended operation. |
| R5 | Settle behavior | Event-driven by default: wait for the navigation and requests an action starts. An explicit `--settle <ms>` gives parity with Playwright CLI's fixed wait. |
| R6 | Comparison baseline | Every result is published against Playwright CLI defaults, Playwright CLI with the settle wait at 0, and `agent-browser`. |
| R7 | Gates | G0 to G4 with the thresholds in §7. A failed gate stops the work unless the owner chooses otherwise in writing. |
| R8 | Strict ref identity | An action on any element other than the one a ref was issued for is a critical wrong-target failure, including a click on an identical-looking replacement. Snap CLI must refuse such a ref with `STALE_REF` and send no input. |
| R9 | Exit codes | Codes 0 to 9 keep their earlier meaning. Policy and unknown are added as 10 and 11. |
| R10 | Tooling | The production CLI, daemon, and CDP client are standalone Rust with no external runtime. Development tooling, fixtures, tests, and the benchmark use whatever is simplest to maintain while staying reproducible and safe. |
| Q2 | Session architecture | Auto-spawned background daemon per named session over local IPC, with an idle timeout. Unchanged. |
| Q3 | Browser provisioning | Auto-detect system Chrome, Chromium, Edge, or Brave, plus an explicit path. Unchanged. |
| Q8 | License and platforms | Dual `MIT OR Apache-2.0`. Linux x64 and macOS arm64 for the core. Windows x64 before launch. |

Superseded from the 2026-12-05 plan: the ten-command MVP surface with `@eN` refs (Q4, Q6), the sub-150 ms latency target as a product claim (Q5), and the Phase 2 to 4 feature roadmap (Q7).

---

## 3. Architecture

[docs/architecture.md](docs/architecture.md) is authoritative. In brief:

```text
agent / CI shell ──argv──▶ snap-cli (client) ──local IPC──▶ snap-cli __daemon --session <name>
                                                              └─ Engine<D: BrowserDriver> ─ ChromiumDriver (CDP)
                                                                                               └─ Chrome / Edge
```

| Module | State | Role |
|---|---|---|
| `platform` | Implemented, on `main` | Detached daemon start, process-tree containment and kill |
| `browser` | Implemented, on `main` | Discovery, isolated launch, bounded shutdown |
| `cdp` | Implemented, unmerged (branch `RegieSanJuan/p1-07-cdp-client`, commit `820b40e`) | Deadline-bounded CDP client |
| `protocol`, `session`, `client`, `daemon` | Planned for the Core stage | IPC, state, reaper, executor |
| `driver`, `engine`, `cli` | Planned for the Core stage | Snapshot, refs, actions, command front end |
| `snap-testkit`, `xtask` | Benchmark foundation implemented | Fixtures, adapters, scenarios, reports |

Design rules that carry over unchanged: CDP types stay inside `cdp` and `driver/chromium`; the engine is driver-neutral and tested against a fake driver; `unsafe` is confined to `platform`; every wait takes an explicit deadline.

Design points that change with this plan:

- **Refs** use Playwright CLI's grammar: `e12`, and `f1e3` for an element in a frame. They are stable across snapshots of an unchanged document and fail as stale after the element or its document is replaced.
- **Settling** is event-driven (decision R5).
- **Errors** carry a class, a code, a retry hint, and what was observed (§5, capability 2).
- **BiDi and a second driver** are out of scope until a second production adapter is funded.

---

## 4. Launch CLI Contract

Everything in this section is planned. The binary today prints `--help` and `--version`.

### 4.1 Global flags

| Flag | Environment | Behavior |
|---|---|---|
| `-s=<name>`, `--session <name>` | `SNAP_SESSION` | Selects a named session. Default `default`. |
| `--json` | `SNAP_JSON=1` | One JSON document on stdout for success and for failure (`schema: "snap-cli/v1"`). |
| `--timeout <ms>` | `SNAP_TIMEOUT` | Deadline for the command. Default `15000`. The client also enforces deadline plus 2 seconds of wall clock. |
| `--settle <ms>` | `SNAP_SETTLE` | Adds a fixed wait after each action. Default `0`, which leaves only the event-driven wait. |
| `--max-chars <n>` | `SNAP_MAX_CHARS` | Caps page output. Default `12000`, with a truncation notice. `0` removes the cap. |
| `--mode inspect\|interact` | `SNAP_MODE` | Policy mode (capability 1). Default `interact`. |

### 4.2 Commands

| Stage | Commands | Notes |
|---|---|---|
| **Core** | `open [url]`, `goto <url>`, `snapshot`, `click <ref>`, `fill <ref> <text>`, `check <ref>`, `press <key>`, `eval <func>`, `close` | Names and argument order follow Playwright CLI. `fill <ref> -` reads the value from stdin. `--expect-change` on an action turns a no-op into exit 7. |
| **Before launch** | `uncheck`, `type`, `hover`, `select`, `screenshot`, `list`, `close-all`, plus the monitoring commands of capability 5 | Added only as far as the compatibility list in §6 needs them. |
| **After launch** | Tabs, storage, network mocking, tracing, video, codegen | See §11. |

### 4.3 Output

- Text output uses the snapshot line grammar agents already know: `- role "name" [attributes] [ref=e12]`.
- Snap CLI does not reproduce Playwright CLI's Markdown reply wrapper, generated code blocks, or file layout.
- Every action returns a receipt: what was acted on, what changed, and how long it took.
- Password values, configured secrets, and sensitive headers and URL parameters are redacted by default (capability 4).

### 4.4 Failure classes and exit codes

| Exit | Class | Codes | Retry hint |
|---|---|---|---|
| `0` | — | Success | — |
| `1` | `internal` | `INTERNAL` | No |
| `2` | `usage` | `USAGE` | No |
| `3` | `browser` | `BROWSER_NOT_FOUND`, `BROWSER_LAUNCH_FAILED`, `BROWSER_CRASHED` | After relaunch |
| `4` | `timeout` | `TIMEOUT` | Yes |
| `5` | `target` | `STALE_REF`, `REF_NOT_FOUND`, `INACCESSIBLE` | After a new snapshot |
| `6` | `target` | `NOT_ACTIONABLE`, `OCCLUDED` | After the page changes |
| `7` | `effect` | `NO_EFFECT`, only with `--expect-change` | After the page changes |
| `8` | `navigation` | `NAVIGATION_FAILED`, `NETWORK_FAILED` | Depends on the observed error |
| `9` | `session` | `SESSION_NOT_FOUND`, `DAEMON_UNREACHABLE`, `PROTOCOL_MISMATCH` | After `open` |
| `10` | `policy` | `POLICY_DENIED` | No |
| `11` | `unknown` | `UNKNOWN` | Not stated |

Codes `0` to `9` keep their meaning from the earlier plan, and 10 and 11 are additions (decision R9). The `target` class has two exit codes on purpose: 5 means the ref must be renewed, and 6 means the element exists and cannot be acted on yet. `close` on a session that does not exist exits 0.

A failure reports what was observed, such as `net::ERR_CONNECTION_REFUSED`. It does not guess whose fault it was. `unknown` is a legitimate answer. A `TIMEOUT` carries `details.phase`, the step that was running, and `details.last_state`, the last state the command saw.

**JSON and text modes.** Both are unattended: neither ever prompts or reads stdin unasked, and both use the same exit codes. `--json` or `SNAP_JSON=1` selects the one-document JSON reply. The acceptance test for capability 6 runs every command in JSON mode and repeats the no-prompt and deadline checks in text mode.

---

## 5. Launch Capabilities

Each capability ships only when its acceptance test passes and the Core gate suite still passes. A capability that cannot pass is cut from launch. Numbering follows the owner's list. Effort is an estimate for one person with agent assistance.

| # | Capability | Build order | What it must do | Acceptance test | Effort |
|---|---|---|---|---|---|
| 1 | **Policy modes** | 4 | `inspect` allows navigation and reading and denies input, upload, `eval`, and dialog acceptance. `interact` allows the core workflow. A policy file sets custom rules. Network rules are enforced in the browser: an origin allowlist, and in `inspect` a block on requests other than GET and HEAD. A denial returns `POLICY_DENIED` naming the rule. | In `inspect`, 100% of denied command types are rejected before any input reaches the page, shown by an empty page event log. 100% of script-initiated POST, form submission, `sendBeacon`, and non-allowlisted WebSocket attempts are blocked on the fixture. 0 false denials on the read-only flow. The GET-with-side-effect fixture passes through and is reported as allowed. | 6 days |
| 2 | **Failure classification** | 1 | The table in §4.4, with a `retryable` flag, a hint, and the observation on every failure. | Inject at least 12 distinct faults, 50 trials each. 100% map to the expected code and exit status. No failure exits 0. Every reply validates against a published JSON schema. | 3 days |
| 3 | **Frame-scoped refs** | 5 | Refs carry frame scope through nested frames and open shadow roots and stay stable across snapshots. Anything unreachable is listed as inaccessible with a reason. A ref from a navigated frame fails as stale. | Fixture with five nesting levels, cross-origin frames, open and closed shadow roots, and a frame that navigates. 100% of targets are either actionable or reported inaccessible. Refs are identical across 100 unchanged re-snapshots. 0 wrong-frame actions in 200 trials. | 5 days |
| 4 | **Default redaction** | 3 | On by default for password field values, configured secrets, `Authorization`, `Cookie` and `Set-Cookie` headers, and sensitive URL parameters. Applies to stdout, stderr, receipts, snapshots, the daemon log, and saved artifacts. | Plant 20 canary secrets across those four kinds. Run the full suite with verbose logging and failures. Search every byte written: 0 canaries. Document what is not covered: screenshots, visible page text, and `eval` results. | 4 days |
| 5 | **WebSocket and SSE monitoring** | 6 | A bounded buffer per connection with an exact count of dropped frames. Filters by URL, direction, and pattern. A wait-for-message command with a deadline. An open SSE stream can be read without waiting for it to close. | Echo and ticker fixtures. Every frame up to the buffer limit is captured and the drop count is exact. Daemon memory growth stays under 20 MB across 100,000 frames. Every monitoring command returns within timeout plus 0.5 seconds. Redaction applies to frames. | 6 days |
| 6 | **Unattended operation** | 2 | No prompt, ever, in either output mode. In JSON mode, one JSON document on stdout for every command, including errors. Every command returns within its timeout plus 2 seconds. Stdin is read only when asked with `-`. | 10,000 invocations in JSON mode with stdin closed and no terminal, including injected faults: 100% return within bound, 100% of output parses, 0 prompts. A text-mode pass of the same suite: 100% return within bound, 0 prompts. The caller's pipes reach end-of-file while the daemon stays alive. | In core |

### What a policy mode can and cannot promise

No mode guarantees that browsing has no side effects. The documentation and the acceptance tests say so.

| Layer | Enforceable | Not enforceable |
|---|---|---|
| Commands the tool accepts | Refusing `click`, `fill`, `press`, `upload`, `eval`, and dialog acceptance before anything reaches the page | Nothing. This is the strong layer. |
| Requests the page makes | Blocking by origin and by HTTP method through browser-level interception, including page scripts, form submissions, and `sendBeacon`. Refusing new WebSocket connections outside the allowlist. Bypassing service workers so their requests are visible. | A GET that changes server state. Messages on a WebSocket that is already open. Redirect chains on some paths. Anything in a browser the tool attached to and did not launch. |
| Code the page runs | Denying the agent's own `eval` | The page's own JavaScript |
| The machine | Nothing | Network egress. Only a container or firewall bounds that. |

`inspect` means the agent cannot send input and the page cannot send requests other than GET and HEAD. It does not mean read-only.

---

## 6. Benchmark and Metric Definitions

The benchmark is the first deliverable and the instrument for every gate. Run it with `cargo xtask bench`; see [benchmarks/README.md](benchmarks/README.md). Results stay private until the owner approves publication.

### 6.1 Tools under test

| Arm | Role | Configuration | Why |
|---|---|---|---|
| `playwright-cli/default` | Primary | Defaults | What users get |
| `playwright-cli/settle0` | Primary | `PLAYWRIGHT_MCP_TIMEOUT_SETTLE=0` | Separates configuration from architecture |
| `agent-browser/default` | Primary | Defaults | The native baseline |
| `agent-browser/observe` | Reference | `--observe` on every action | Shows the tool's opt-in wait for triggered requests and its reply content beside its defaults. Reported, never ranked. |
| `snap-cli/default` | Primary | Added in the Core stage | |

Competitor versions are pinned in `benchmarks/competitors/package.json` and its lockfile. A run records each tool's reported version and refuses gate eligibility when it differs from the pin. Each arm is one adapter behind a small interface: build the command for an operation, name the tool's settings, state its documented timeouts, and say how the tool itself identifies a session's daemon. Snap CLI is one more adapter, so its definition of done and the published benchmark are the same code.

**Left out on purpose.** The research measured two reference probes: requests written straight to Playwright CLI's daemon, and a neutral CDP round trip. They are not part of the benchmark. The first depends on a private protocol that can change with any release, and both measure something a user cannot run. Process start cost, which is what the probes isolated, is measured for every arm by the `start` scenario.

### 6.2 Fairness rules

1. Every arm drives the same browser binary, recorded by path, version, and hash.
2. Tool versions are pinned, recorded, and checked against the lockfile.
3. Each tool runs with its documented defaults, plus one documented tuned configuration. Both are published. Both arms of each tool share the browser path and private state settings. Playwright CLI’s daily npm update check is disabled with `NO_UPDATE_NOTIFIER=1`.
4. Tools run with a cleared environment: a short `PATH`, the user's identity and home, and a private temporary directory. Tool configuration and sessions in the user's home are not read. The home itself is kept, because on macOS a browser started with a different home cannot find the login keychain and the system raises a dialog. Both tools start the browser with a mock keychain.
5. The trap list and thresholds are committed before any Snap CLI result exists.
6. Traps come from both incumbents' trackers and from each tool's strengths, including cases a new tool is likely to fail.
7. Arms run in an order shuffled per scenario from a recorded seed, which can be supplied again to replay the order. Arms are interleaved by scenario block, not by sample, so long runs are exposed to drift in the host. Gate runs use dedicated runners for that reason.
8. Sample sizes: at least 100 eligible samples per operation for latency and at least 200 conclusive trials per case, per operating system.
9. Timing is wall clock around the whole CLI process, from a monotonic clock, from just before spawn to observed exit. The time until the tool's output pipes close is recorded beside it.
10. **A hang** is a command that runs past the tool's own stated timeout plus 2 seconds, or past 60 seconds where the tool states none, or that leaves the caller's output pipes open after it exits. The deadline covers the later of exit and end of output. At the default 65-second ceiling the harness stops the command through its child handle. Only disposable runs may also stop its process group. A hang between trials counts against the next trial.
11. Harness, fixtures, versions, raw results, and every case Snap CLI loses are published together.
12. Maintainers of the compared tools see the results before publication.

### 6.3 Verdicts and evidence

Every trial ends in one of three verdicts:

| Verdict | Meaning |
|---|---|
| **Pass** | The behavior the case expects was observed, with independent evidence |
| **Fail** | The tool did something else. Critical classes are attached where they apply. |
| **Inconclusive** | The trial could not be judged: a setup step failed, or the evidence was not available. Never counted as a pass, and never silently dropped. |

Evidence does not come from the tool under test. What happened in the page is reported by the page itself to the fixture server: every click, input, and handler call, with its frame. What happened to processes comes from the process table, for processes the run can prove it owns. A tool's exit status alone never proves an effect.

**Critical failure classes:**

- **Wrong target.** An action lands on an element other than the one the ref was issued for. This includes a replacement with the same role, name, and meaning, because a tool cannot know that a look-alike means the same thing. Such a click is also tagged `retargeted`, as a descriptive subtype. A click that lands on a covering element or in the wrong frame is a wrong target whatever the exit status.
- **False success.** Exit 0 when the action did not happen.
- **Hang.** Rule 10.
- **Leak.** Any session process or browser profile directory still present 5 seconds after `close`, or 5 seconds after the daemon was killed and one further command had run. The count after a final `close` is recorded beside the second measure. A session process is the verified daemon or a process observed below an owned process with an exact profile argument inside the arm’s private directories. The harness rechecks process ID, start time and the original ownership evidence. Another program the browser started, such as its vendor's updater, is excluded from session signals and leak counts. If one is still running at the 5 second mark the check is inconclusive.
- **Unrecoverable session.** Three consecutive commands fail, and the tool's own `close` and reopen do not restore service.

### 6.4 Metrics and aggregation

| Metric | Definition |
|---|---|
| Command latency | p50 and p95 by nearest rank, per arm, scenario, and operation, over **eligible** samples: exit 0, inside the deadline, pipes closed, and the trial confirms that operation’s effect. A failed or unverified warm batch contributes no latency samples. Expected refusals are separate probes, compared only when both runs have enough timings. |
| Start cost | Command latency of the tool's version flag |
| Slow operation | Any operation whose `playwright-cli/default` p50 is 500 ms or more on that runner |
| Flow time | Both the wall time from the first spawn to the last exit, and the sum of command times |
| Freshness | Passes divided by conclusive trials, per case, where a pass means the next command observed the update the action triggered. Cases: a timer at 0, 200, 450, and 800 ms; a `fetch` at 200 and 800 ms, with and without `Cache-Control: no-store`; and a navigation at 200 ms. |
| Critical failure rate | Trials with at least one critical class, divided by conclusive trials, with a Wilson 95% interval. Reported overall and per class. |
| Compatibility | Share of a fixed list of Playwright CLI invocations, taken from its help text, that are accepted and have the same effect on the fixtures |
| Output cost | Bytes of stdout for the fixed flow. A token count names its tokenizer. |

**Which trials the rate covers.** The cases of the `cold`, `flow`, `traps`, `frames`, `frozen`, and `daemon-kill` scenarios, each with the same planned trial count. The rate excludes auxiliary `session_close` trials. Reports list all critical outcomes, including those outside the rate. Inconclusive trials are in neither the numerator nor the denominator and are reported beside them. The `parallel` scenario is excluded because the four flows of a round share a machine and are not independent trials. The warm batches and the freshness cases are measurements and have their own tables.

**When a run counts for a gate.** `cargo xtask bench-report <run> --gate` checks the `snap-bench/v3` records for valid shapes, consecutive sequence numbers and one final `complete`. It checks all four arms against the G0 plan for cases, operations, counts and evidence. It requires the disposable `g0` profile, a clean known commit, host and Node details, pinned tool versions, a hashed lockfile, a browser matching `--browser-sha256` at both ends, verified sessions, no unattributed survivors and confirmed cleanup. The report recomputes eligibility from these facts. All 15 scenarios are required. The additional reliability cases in §6.5 each need 200 conclusive trials per arm and are reported outside the six-scenario rate above. Hosted runs and the G0 decision remain under #19.

### 6.5 Scenarios

| Scenario | Measures | State |
|---|---|---|
| `start` | Process start with no work | Implemented |
| `cold` | First `open` with no daemon, memory, `close`, and what `close` leaves | Implemented |
| `warm` | `eval`, small and large `snapshot`, `click`, `fill`, `check`, `press`, `goto` on a warm session, each batch verified against the page's own counters | Implemented |
| `flow` | The seven-command sign-up flow, accepted only when the page reports the submission | Implemented |
| `parallel` | Four flows in parallel sessions | Implemented |
| `traps` | Occluded, disabled, no-op, replaced by an identical element, replaced by a different entity, ref after navigation, ref after `pushState`, dialog | Implemented |
| `freshness` | The nine freshness cases | Implemented |
| `frames` | Open and closed shadow roots, an iframe, a nested iframe, a cross-origin iframe, and five nesting levels | Implemented |
| `frozen` | A page in an infinite loop, then `snapshot`, `eval`, `close`, and reopen | Implemented |
| `daemon-kill` | The daemon is killed, then one further command, then `close` | Implemented |
| `bfcache` | Old ref after a persisted back or forward restore replaces the original button | Implemented |
| `client-kill` | Client interrupted during a pending navigation, followed by a witnessed navigation on the same daemon | Implemented |
| `late` | Selector click started before a delayed button appears | Implemented |
| `navigation` | Slow document load and connection refusal with recovery | Implemented |
| `long-session` | A 300-byte session name alongside a working short-name control | Implemented |

Ordinary sessions, including the control sessions for the five additional scenarios, have a separate `session_close` trial. The long-name probe judges its own close when accepted. Frozen and daemon-kill cases judge their own closes. The frozen case requires the fixture to confirm the freeze and records tool recovery before intervention. After a daemon kill, the harness measures survivors after exactly one further command, then judges recovery and final close separately.

By default the benchmark observes leftovers. It records planned `frozen`, `daemon-kill` and `client-kill` trials as inconclusive unless a disposable host supplies both `--disposable-runner` and `SNAP_BENCH_DISPOSABLE_RUNNER=1`. See the [run instructions](benchmarks/README.md#run).

---

## 7. Gates

Thresholds are the ones the owner approved. Every gate is evaluated from raw benchmark results.

### G0. Is the baseline sound and the gap real? End of the Baseline stage.

| Check | Pass |
|---|---|
| Eligibility | Two full runs, each of which `cargo xtask bench-report <run> --gate` accepts |
| Repeatability | p50 moves by 10% or less between the two runs, for every operation (`cargo xtask bench-compare <first> <second>`). The comparison fails if the runs differ in tools, browser, host, settings, or measured operations. |
| The gap exists off the first machine | On Linux x64 with pinned Chrome for Testing, each of Playwright CLI and `agent-browser` shows at least one critical-failure class at a rate of 5% or more |

**If neither incumbent shows any critical-failure class at 1% or more on Linux, stop.**

The [manual hosted workflow](benchmarks/README.md#hosted-g0) evaluates the Linux gap separately in both runs using unrounded counts for primary arms. Hosted evidence and the #19 decision are pending.

### G1. Does the minimal core meet the targets? End of the two-week Core stage.

| ID | Measure | Pass | If it fails |
|---|---|---|---|
| S1 | Slow operations against `playwright-cli/default` | p50 and p95 each at most half | Stop |
| S2 | Every core operation against `playwright-cli/settle0` | p50 strictly lower | Continue only with owner sign-off |
| S3 | Every core operation against `agent-browser/default` | p50 at most the larger of 1.5 times and plus 10 ms. Cold `open` at most 1.25 times. | Continue only with owner sign-off |
| F1 | Freshness on `fetch` and navigation cases | Within 2 percentage points of `playwright-cli/default` | Stop |
| F2 | Freshness on timer cases | Reported. With `--settle 500`, at least equal to `playwright-cli/default`. | Report it |
| R1 | Wrong target (including a click on an identical replacement), false success, hang, leak after `close` | 0 observed in at least 200 conclusive trials per case, per operating system | Stop |
| R2 | Overall critical failure rate, as §6.4 defines it | At most half the stronger incumbent's, with Wilson 95% intervals that do not overlap | Stop |
| R3 | No regression | No trap that Snap CLI fails and both incumbents pass | Stop |
| R4 | Core flow | Succeeds in at least 99.5% of 1,000 runs per operating system | Stop |
| C1 | Compatibility | At least 95% of the core invocation list | Fix before proceeding |

### G2. Launch capabilities

Each capability in §5 passes its acceptance test, and the full G1 suite still passes afterward.

### G3. Platforms and distribution

The G1 and G2 suites pass on Windows x64. Binaries are signed. Install needs no interaction and no Node.

### G4. Adoption and real-site validation

| Stage | When | Test | Pass | Fail |
|---|---|---|---|---|
| V1. Own use | Core and Capabilities stages | The owner aliases Snap CLI in place of Playwright CLI for ten working days and logs every fallback | At least 90% of sessions finish with no fallback, and no critical failure | Under 70% |
| V2. Skill transfer | End of the Core stage | An agent given only Playwright CLI's skill file completes fixture tasks through Snap CLI. At least 30 runs per task, same model for both tools. | Task success at least 95% of what the agent achieves with Playwright CLI | Under 85% |
| V3. Interviews | Capabilities stage | Eight private conversations with people who run browser tools inside harnesses or CI | At least 5 of 8 report a critical-failure class in the last 90 days and agree to a trial | Fewer than 3 |
| V4. Real sites | After G2 | The private validation described below | Flow success at least equal to Playwright CLI on every project, and no critical failure | Any critical failure |
| V5. Private trials | After G2 | Three teams run it in CI for two weeks | At least 2 keep it enabled and report fewer critical failures than before | 0 keep it |
| V6. Public | After the owner approves publication | The benchmark and tool are public for 60 days | At least 3 independent benchmark reproductions, and either 25 outside issue or pull-request authors or 500 stars | None of these |

**Real-site validation (V4).** The public benchmark stays self-contained and uses only the fixtures in this repository. A second, private stage runs equivalent flows across all arms against the owner's own web projects. The owner has authorized it and nothing is run or changed in those projects before G2.

- **Candidates:** two Vite sites that already have Playwright tests, and four further sites and one internal application held as reserves. Project names are kept out of this repository.
- **Pinning:** each project is built from a recorded revision and served locally or from an isolated staging copy.
- **Scenarios:** reuse each project's existing Playwright test scenarios, covering navigation, responsive interactions, forms, dynamic re-rendering, and the paths their CI already exercises.
- **State-changing actions** use synthetic accounts and isolated fixtures only.
- **Nothing proprietary is published:** no site content, credentials, or identifiable traces leave the private results. Only aggregate pass and failure counts may be quoted, and only with the owner's approval.

---

## 8. Roadmap

| Stage | Duration (estimate) | Delivers | Gate |
|---|---|---|---|
| **Baseline** | 1 week | The tool-neutral benchmark, the committed trap list and thresholds, and baseline results for the three incumbent arms on Linux and macOS | G0 |
| **Core** | 2 weeks | The nine core commands on Linux and macOS, with deadlines, typed errors, an output cap, strict refs, and the reaper. The `snap-cli` arm's results. | G1, V1, V2 |
| **Capabilities** | 4 to 6 weeks | In order: failure classification, unattended operation, default redaction, policy modes, frame-scoped refs, WebSocket and SSE monitoring | G2, V3 |
| **Platforms** | 2 to 3 weeks | Windows, signing, installers | G3 |
| **Launch** | After owner approval | Real-site validation, private trials, public benchmark, public release | G4 |
| **Later** | Not scheduled | See §11 | |

Total to launch is 9 to 12 weeks if every gate passes first time, which is unlikely.

**Where the work stands:** the Baseline stage has a working instrument. The benchmark implements four arms and 15 scenarios. Earlier macOS smoke runs predate the current evidence checks. It has not run on Linux, and no gate run exists. Remaining G0 work is listed in §9 under #5 and #19.

---

## 9. Issue Disposition

This is a proposal. GitHub is changed only by the coordinator. Proposed milestones: **Baseline (G0)**, **Core (G1)**, **Launch capabilities (G2)**, **Platforms (G3)**, **Launch (G4)**, **Later**. Proposed labels: `stage:baseline`, `stage:core`, `stage:capabilities`, `stage:platforms`, `stage:launch`, `stage:later`, and `benchmark`, alongside the existing `tier:*` labels. The old `phase:*` labels stay on closed issues as history.

### 9.1 Completed work, kept as it is

| Issue | Title | Disposition |
|---|---|---|
| [#1](https://github.com/RegieSanJuan/snap-cli/issues/1) | P0-01 Workspace skeleton, dual licensing & repo hygiene | Closed. Keep. |
| [#2](https://github.com/RegieSanJuan/snap-cli/issues/2) | P0-02 CI: fmt, clippy, 3-OS test matrix, MSRV & cargo-deny | Closed. Keep. |
| [#3](https://github.com/RegieSanJuan/snap-cli/issues/3) | P0-03 Issue/PR templates, labels & docs skeleton | Closed. Keep. |
| [#4](https://github.com/RegieSanJuan/snap-cli/issues/4) | P0-04 Technical spike: launch, CDP, AXTree & process detach | Closed. Keep. ADRs 0001 to 0003 remain in force. |
| [#8](https://github.com/RegieSanJuan/snap-cli/issues/8) | P1-04 Platform layer | Closed. Keep. Reused unchanged. |
| [#10](https://github.com/RegieSanJuan/snap-cli/issues/10) | P1-06 Browser discovery, launch & shutdown | Closed. Keep. Reused unchanged. |
| PRs [#40](https://github.com/RegieSanJuan/snap-cli/pull/40) to [#45](https://github.com/RegieSanJuan/snap-cli/pull/45) | Merged | History retained. |
| PRs [#46](https://github.com/RegieSanJuan/snap-cli/pull/46), [#47](https://github.com/RegieSanJuan/snap-cli/pull/47) | Dependabot updates | Review and merge as routine maintenance. |

### 9.2 Open issues, in execution order

Every Core issue also depends on gate G0 having passed, every Capabilities issue on G1, every Platforms issue on G2, and every Launch issue on G3. The last column lists the issue-to-issue dependencies on top of that.

| Order | Issue | Action | Proposed title | Acceptance criteria | Milestone and labels | Depends on |
|---|---|---|---|---|---|---|
| — | [#48](https://github.com/RegieSanJuan/snap-cli/issues/48) | Keep as the tracking issue | Roadmap: benchmark-first Snap CLI redesign and launch gates | Checklist mirrors §8. Links every issue below. Gate thresholds match §7. | None | — |
| 1 | [#5](https://github.com/RegieSanJuan/snap-cli/issues/5) | **Revise.** Foundation implemented in this branch. | Baseline: tool-neutral fixtures, page witness, bounded process runner and verified process ownership | The fixture server and pages, deadline-bounded runner, identity-checked ownership and cleanup, adapters for the pinned incumbents, and their tests are merged. All 15 scenarios in §6.5 are implemented. Process observation is verified on Linux. | Baseline (G0) · `stage:baseline`, `benchmark`, `tier:T2` | — |
| 2 | [#19](https://github.com/RegieSanJuan/snap-cli/issues/19) | **Revise.** Runner implemented in this branch. | Baseline: benchmark runner, gate eligibility, and the G0 runs on Linux and macOS | The [disposable G0 command](benchmarks/README.md#run) completes twice on hosted Linux x64 and macOS arm64 with pinned Chrome for Testing. `cargo xtask bench-report <run> --gate` accepts each run. `cargo xtask bench-compare` accepts each pair at 10% or less. Raw results, metadata, and reports are archived. The G0 decision is recorded. | Baseline (G0) · `stage:baseline`, `benchmark`, `tier:T2` | #5 |
| 3 | [#11](https://github.com/RegieSanJuan/snap-cli/issues/11) | **Reuse as it is.** Work exists unmerged at `820b40e`. | P1-07: Lean custom CDP client (unchanged) | The existing branch is reviewed and merged with its history. `cargo test cdp::` passes on three operating systems. | Core (G1) · `stage:core`, `tier:T3` | #19 |
| 4 | [#6](https://github.com/RegieSanJuan/snap-cli/issues/6) | **Revise** | Core: IPC protocol with classified errors and exit codes | Framed JSON requests and replies. The error type carries class, code, retry hint, and observation as in §4.4. Round-trip and size-cap tests pass. | Core (G1) · `stage:core`, `tier:T2` | #19 |
| 5 | [#7](https://github.com/RegieSanJuan/snap-cli/issues/7) | **Revise** | Core: session paths, state, locks and the stale-session reaper | Unix paths and permissions as designed. After a daemon is killed, the next command reaps the old browser and its profile, verified by marker. The `daemon-kill` scenario shows 0 survivors after one further command. | Core (G1) · `stage:core`, `tier:T2` | #19 |
| 6 | [#9](https://github.com/RegieSanJuan/snap-cli/issues/9) | **Reuse as it is** | P1-05: Client connect-or-spawn and wall-clock deadlines (unchanged) | As written. Every client call returns within deadline plus 2 seconds. | Core (G1) · `stage:core`, `tier:T2` | #6, #7 |
| 7 | [#12](https://github.com/RegieSanJuan/snap-cli/issues/12) | **Revise** | Core: `BrowserDriver`, `ChromiumDriver` and `FakeDriver` with event-driven settling | The driver waits for the navigation and requests an action starts, with a fixed wait available. Node handles carry frame scope. Driver tests pass against the fixtures. | Core (G1) · `stage:core`, `tier:T3` | #11 |
| 8 | [#13](https://github.com/RegieSanJuan/snap-cli/issues/13) | **Reuse as it is** | P1-09: Session daemon (unchanged) | As written. The caller's pipes reach end-of-file while the daemon stays alive. | Core (G1) · `stage:core`, `tier:T3` | #6, #7, #12 |
| 9 | [#14](https://github.com/RegieSanJuan/snap-cli/issues/14) | **Revise** | Core: Playwright-CLI-shaped command front end with Snap CLI structured output | Commands, flags, and `-s=<name>` as in §4. `--json` on every command. Exit codes by class. `open` and `close` work end to end. | Core (G1) · `stage:core`, `tier:T2` | #9, #13 |
| 10 | [#15](https://github.com/RegieSanJuan/snap-cli/issues/15) | **Revise** | Core: snapshot engine with Playwright CLI ref grammar and a default output cap | Refs are `eN` and frame-prefixed, stable across unchanged snapshots, and stale after replacement. Output is capped at 12,000 characters by default with a notice. | Core (G1) · `stage:core`, `tier:T3` | #12, #14 |
| 11 | [#17](https://github.com/RegieSanJuan/snap-cli/issues/17) | **Revise** | Core: `click`, `fill`, `check`, `press` with actionability checks, strict refs and receipts | Occluded and disabled targets fail with the covering element named. A replaced element fails as `STALE_REF` and no input is sent, including when the replacement looks identical. Receipts report what changed. | Core (G1) · `stage:core`, `tier:T3` | #15 |
| 12 | [#16](https://github.com/RegieSanJuan/snap-cli/issues/16) | **Split** | Core: `goto` and `eval`. The `wait` predicates move to #18. | `goto` and `eval` work end to end with deadlines. `wait` is not part of the core. | Core (G1) · `stage:core`, `tier:T2` | #14 |
| 13 | New A | **New.** No existing issue covers it. | Core: Snap CLI benchmark adapter, compatibility list, and the G1 gate run | The `snap-cli/default` arm exists. The compatibility list is committed. `--profile g0` plus 1,000 flows run on Linux and macOS. Every G1 row is evaluated and the decision is recorded. | Core (G1) · `stage:core`, `benchmark`, `tier:T2` | #11, #6, #7, #9, #12, #13, #14, #15, #17, #16 |
| 14 | New B | **New** | Capabilities: failure classification acceptance suite | The fault-injection suite of capability 2 passes. The JSON schema is published in `docs/schema/`. | Launch capabilities (G2) · `stage:capabilities`, `tier:T2` | New A |
| 15 | New C | **New** | Capabilities: unattended operation acceptance | The 10,000-invocation JSON-mode test of capability 6 and its text-mode pass succeed with no terminal and stdin closed. | Launch capabilities (G2) · `stage:capabilities`, `tier:T2` | New B |
| 16 | New D | **New** | Capabilities: default redaction of secrets in output, logs and artifacts | The canary test of capability 4 passes. Uncovered surfaces are documented. | Launch capabilities (G2) · `stage:capabilities`, `tier:T2` | New B |
| 17 | New E | **New** | Capabilities: `inspect` and `interact` policy modes with enforceable network rules | The policy matrix of capability 1 passes. The boundaries table in §5 is in the user documentation. | Launch capabilities (G2) · `stage:capabilities`, `tier:T3` | New B, New D |
| 18 | [#25](https://github.com/RegieSanJuan/snap-cli/issues/25) | **Split.** Frames stay. Tabs move to #27. | Capabilities: frame-scoped refs across nested frames and open shadow roots | The acceptance test of capability 3 passes. | Launch capabilities (G2) · `stage:capabilities`, `tier:T3` | #15 |
| 19 | [#26](https://github.com/RegieSanJuan/snap-cli/issues/26) | **Revise.** Console and HTTP request buffers move to #30. | Capabilities: bounded WebSocket and SSE monitoring | The acceptance test of capability 5 passes. | Launch capabilities (G2) · `stage:capabilities`, `tier:T3` | New C, New D |
| 20 | [#18](https://github.com/RegieSanJuan/snap-cli/issues/18) | **Revise.** Moved to the end of Capabilities, and takes the `wait` predicates from #16. | Capabilities: `screenshot`, `wait`, and the remaining pre-launch commands | The commands listed as "before launch" in §4.2 and the `wait` predicates pass the compatibility list. | Launch capabilities (G2) · `stage:capabilities`, `tier:T2` | New A |
| 21 | [#29](https://github.com/RegieSanJuan/snap-cli/issues/29) | **Reuse**, retitled | Platforms: Windows verification of the G1 and G2 suites | Both suites pass on Windows x64, including pipe permissions and Job-object containment. | Platforms (G3) · `stage:platforms`, `tier:T2` | #26, #18 |
| 22 | [#21](https://github.com/RegieSanJuan/snap-cli/issues/21) | **Reuse as it is** | P1-17: Release engineering (unchanged) | As written, with unattended installers. | Platforms (G3) · `stage:platforms`, `release`, `tier:T2` | #29 |
| 23 | [#39](https://github.com/RegieSanJuan/snap-cli/issues/39) | **Revise.** Signing is required by gate G3, not optional. | Platforms: signed binaries for macOS and Windows | Release binaries are notarized on macOS and Authenticode-signed on Windows. | Platforms (G3) · `stage:platforms`, `release`, `tier:T2` | #21 |
| 24 | [#20](https://github.com/RegieSanJuan/snap-cli/issues/20) | **Revise** | Platforms: README quickstart, CLI reference, agent guide, and policy boundaries | Documents match the shipped commands. The agent guide is under 120 lines. | Platforms (G3) · `stage:platforms`, `tier:T1` | #21 |
| 25 | [#36](https://github.com/RegieSanJuan/snap-cli/issues/36) | **Revise.** The repository is already public. | Platforms: pre-release security review | IPC permissions, token handling, redaction, and policy enforcement are reviewed. Findings are fixed or documented. | Platforms (G3) · `stage:platforms`, `release`, `tier:T3` | #39 |
| 26 | New F | **New** | Launch: adoption and real-site validation (V1 to V6) | Each stage in §7 G4 is run and its result recorded. Private results stay private. | Launch (G4) · `stage:launch`, `tier:T2` | #36 |

Three points in this table go beyond the proposal the owner reviewed and need confirmation when it is applied: signing (#39) is scheduled because gate G3 requires it; documentation (#20) and the security review (#36) sit in Platforms, as issue #48 has them; and `crates.io` publishing (#37) is deferred, as the reviewed proposal parked the release items.

### 9.3 Deferred until after launch

Each stays open under the **Later** milestone with `stage:later`, and is reopened for scheduling only on evidence of demand.

| Issue | Title | Reason |
|---|---|---|
| [#22](https://github.com/RegieSanJuan/snap-cli/issues/22) | E2.1 Token economy: snapshot diff, scoping, batch | The default output cap is in the core. The rest is breadth. |
| [#23](https://github.com/RegieSanJuan/snap-cli/issues/23) | E2.2 Attach, persistent profiles, storage state | Attach weakens containment and policy. Not part of the launch claim. |
| [#24](https://github.com/RegieSanJuan/snap-cli/issues/24) | E2.3 Managed browsers: install and doctor | System browsers and pinned CI browsers cover launch. |
| [#27](https://github.com/RegieSanJuan/snap-cli/issues/27) | E2.6 Interaction breadth | Absorbs tabs from #25 and the locators from #35. |
| [#28](https://github.com/RegieSanJuan/snap-cli/issues/28) | E2.7 Emulation & PDF | Advanced mobile is after launch by decision R4. |
| [#30](https://github.com/RegieSanJuan/snap-cli/issues/30) | E3.1 Network interception, mocking & HAR | Policy modes use interception for enforcement only. Absorbs the console and HTTP request buffers from #26. |
| [#31](https://github.com/RegieSanJuan/snap-cli/issues/31) | E3.2 Tracing | Breadth. |
| [#32](https://github.com/RegieSanJuan/snap-cli/issues/32) | E3.3 Video | Breadth. |
| [#33](https://github.com/RegieSanJuan/snap-cli/issues/33) | E3.4 Recording and codegen | Retitle to "POM-oriented recording and codegen". After launch by decision R4. |
| [#34](https://github.com/RegieSanJuan/snap-cli/issues/34) | E4.1 WebDriver BiDi driver for Firefox | No second driver until one is funded. |
| [#37](https://github.com/RegieSanJuan/snap-cli/issues/37) | R2 crates.io publishing | The first release ships signed binaries. Publishing the crate follows it. |
| [#38](https://github.com/RegieSanJuan/snap-cli/issues/38) | R3 Homebrew, Scoop, WinGet | After the first signed release. |

### 9.4 Superseded

| Issue | Title | Superseded by | Note |
|---|---|---|---|
| [#35](https://github.com/RegieSanJuan/snap-cli/issues/35) | E4.2 Selective Playwright compatibility layer | #14 and New A | Compatibility is now the core command surface. Close with links after #14 is revised. The `role=` and `text=` locators move to #27. |

BDD wrappers have no issue and none is proposed. No request for them appears in either incumbent's tracker.

---

## 10. Packaging and Release

- **GitHub Releases** through `dist`: archives with SHA-256 checksums and shell and PowerShell installers for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `x86_64-pc-windows-msvc`, plus static `musl` builds for Linux.
- **Signing** is required before launch (gate G3): notarization on macOS and Authenticode on Windows. Unsigned binaries are a recurring install complaint against the native incumbent.
- **`crates.io`:** package `snap-browser-cli`, binary `snap-cli`. First publish with a scoped, short-lived token, then switch to OIDC Trusted Publishing and revoke the token.
- **Publishing steps:** check metadata, run `cargo publish -p snap-browser-cli --dry-run`, publish, verify with a clean `cargo install snap-browser-cli && snap-cli --version`, then link the repository for Trusted Publishing.

---

## 11. After Launch

| Item | Why it waits |
|---|---|
| POM-oriented recording and codegen | Real demand, in the test-authoring use case. A different audience from harness and CI builders. |
| Advanced mobile | Emulation exists in both incumbents. Real-device support is where the native incumbent has its most persistent open defects. |
| BDD wrappers | No request in either tracker. |
| Tabs, storage, attach, mocking, tracing, video, a second browser engine | Feature breadth. Each needs evidence of demand from the audience in §1. |

---

## 12. Open Technical Questions

| ID | Question | How it is settled |
|---|---|---|
| T1 | Does Chromium exit when its debugging pipe closes? ADR 0002's spike saw Edge exit on macOS. Playwright CLI, which also uses a pipe, left the Edge root alive after its daemon died. | A spike at the start of the Core stage, before pipe transport is relied on for containment. |
| T2 | Do the incumbents' critical failures reproduce on Linux with Chrome for Testing? | Gate G0. |
| T3 | How closely must the snapshot text match Playwright CLI's for skill transfer to pass? | Stage V2. |
| T4 | Will the incumbents close the gaps first? A strict-refs option for `agent-browser` is an open pull request, and Microsoft has said it will add WebSocket inspection. | Gate R2 is measured against whatever the incumbents ship at the time. |
