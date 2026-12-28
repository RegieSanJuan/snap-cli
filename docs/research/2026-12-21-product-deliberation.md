# Snap CLI product deliberation

| | |
|---|---|
| **Date** | 2026-12-21, revised the same day after owner decision rounds 2 to 5 |
| **Status** | Approved by the owner on 2026-12-21. [PLAN.md](../../PLAN.md) now holds the roadmap, gates, and issue disposition, and [ADR 0004](../adr/0004-benchmark-first-direction.md) records the decision. This report is the evidence behind them. Nothing has been published or filed upstream. |
| **Baseline** | `main` at `5f972b1`, unmerged P1-07 commit `820b40e`, GitHub milestones and issues as of this date |
| **Scope** | What Snap CLI should become, what must be measured before it is built, and the gates that decide whether it continues |

Evidence labels used throughout: **[M]** measured for this report on one machine, **[P]** published by a third party and not re-verified, **[E]** my estimate, **[U]** unknown.

---

## 1. Verdict

**The redesigned project is a Playwright-CLI-compatible browser command for agent harnesses and CI, built benchmark-first.** The first milestone is a neutral benchmark of the incumbents. The second is a two-week minimal core that must beat numerical gates on that benchmark or the project stops. Only then do the six launch capabilities get built.

**Nothing measured so far shows that Snap CLI will meet the owner's targets.** The evidence shows where a win is possible and where it is not:

| Owner target | What the evidence says | Still unproven |
|---|---|---|
| At least 2× faster than Playwright CLI on slow operations | Achievable in principle. Playwright CLI's slow operations are slow for two reasons: about 120 ms of Node client start-up per command, and a documented 500 ms settle wait after each action. Its daemon answers in 1 to 2 ms. **[M]** `agent-browser` already runs the same operations 13 to 170 times faster. | The settle wait is a setting, and Playwright CLI with it turned off is already 4 to 5 times faster than its default. A fair claim must be measured at equal post-action freshness. |
| Competitive with `agent-browser` | Plausible, because the architecture is the same. | No reason to expect a speed win. `agent-browser` is at 4 to 53 ms per command. |
| Measurably fewer critical failures | Both incumbents show critical failures on the test fixture: wrong-element clicks, a hang, and orphaned processes. **[M]** | Whether Snap CLI avoids them. Rust does not help here: `agent-browser` is Rust and has more open hang and orphan reports than Playwright CLI. |
| Familiar Playwright CLI syntax | Low risk. The command shapes are simple and `agent-browser`'s are already close. | How deep compatibility must go for an agent to switch without a new skill file. |

**Does a better language or stack solve what Playwright CLI users complain about?** Mostly no. I classified 1,147 issues from the three trackers. Performance is about 1% of complaints in each. For Playwright CLI, roughly 7% of issues trace to its Node and Playwright architecture, mainly install and runtime coupling. The rest are documentation, features, configuration, and design fixes that are independent of language. Native code changes three things: per-command start-up, daemon memory, and the need for Node. Section 6 has the detail.

### Decisions the owner has made

| Round | Decision |
|---|---|
| 1 | Goal: a widely adopted open-source product. Ranking: reliability, then speed, then token cost. Willing to pivot or stop if no meaningful edge can be shown. |
| 2 | Benchmark first. Outcome matters more than ownership. Audience: people building agent harnesses and CI. Two weeks of work is acceptable if it proves a better product. Publish neutral side-by-side results. Hold upstream issue filing. |
| 3 | Playwright CLI command syntax and workflow. At least 2× faster on slow operations than Playwright CLI, competitive with `agent-browser`, measurably fewer critical failures. Core browser workflow first. Public, reproducible benchmark with raw results and competitor comparisons. |
| 4 | Six launch capabilities: policy modes, failure classification, frame-scoped refs, default redaction, WebSocket and SSE monitoring, fully unattended operation. POM codegen, BDD, and advanced mobile come after launch. The benchmark and the minimal core stay first. |
| 5 | All three recommendations in section 14 accepted: event-driven settling with an explicit parity option, comparison against default and tuned Playwright CLI and `agent-browser`, and compatibility at the level of commands, flags, sessions, and ref grammar with Snap CLI's own structured output. Gates G0 to G4 and their thresholds approved as proposed. |

Sections 8 to 12 are the proposal as the owner reviewed it. `PLAN.md` holds the approved version, with three refinements made while building the benchmark: the freshness cases add a `no-store` response; a private real-site validation stage is added before launch; and the existing exit codes 0 to 9 keep their meaning, with policy and unknown added as 10 and 11. The wrong-target definition in section 9 stands as written: a click on an identical-looking replacement counts, and is also tagged as retargeted. An earlier revision of the plan had exempted that case, and an independent review had it restored.

---

## 2. What Snap CLI is today

All figures **[M]** from the repository and GitHub on 2026-12-21.

| Item | State |
|---|---|
| Executable capability | `snap-cli --help` and `--version`. No browser command is reachable from the CLI. |
| Code on `main` | 105 KB of Rust across 14 files, about 3,100 lines including tests. 23 unit tests pass. |
| Modules implemented | `platform` (detached spawn, process-tree kill, Windows Job objects) and `browser` (discovery, isolated launch, bounded shutdown) |
| Unmerged work | P1-07 at `820b40e`: 2,803 lines of Rust for a deadline-bounded CDP client and its tests |
| Issues | 6 of 21 Phase 0 and Phase 1 issues closed. 15 Phase 1 issues open, including the driver, daemon, IPC protocol, snapshot engine, actions, and CLI surface. 18 further epics open for later phases. |
| Activity | Every merged commit is dated 5 or 6 December. Nothing but Dependabot since. |
| Visibility | Public repository, 0 stars |

**Sunk cost is roughly two days of agent-assisted work.** That is small enough that it should carry no weight in the decision.

### Remaining investment, ignoring sunk cost

| Milestone | Estimate | Basis |
|---|---|---|
| MVP with 10 commands | 4 to 6 weeks | The plan's own figure in `PLAN.md` §6. I think this is optimistic, because 5 of the 15 open issues are rated T3 and Windows end-to-end testing is deferred to Phase 2. **[E]** |
| Rough parity with `agent-browser`'s current surface | Multiple person-years **[E]** | Its Rust source is 11.1 MB against Snap CLI's 0.1 MB. It took three maintainers 11 months at about 30 commits a week. The target also keeps moving. |
| Standing cost after release | Ongoing **[E]** | A new Chrome every four weeks, three operating systems in CI, installers, code signing, and security reports |

---

## 3. Competitive landscape

GitHub and registry figures are **[M]** as read on 2026-12-21. Download counts include CI and automated installs, so read them as relative scale.

| Tool | Maintainer | What it is | Stars | Monthly downloads | Runtime | Release cadence |
|---|---|---|---|---|---|---|
| [`agent-browser`](https://github.com/vercel-labs/agent-browser) | Vercel Labs | Rust CLI, per-session daemon, direct CDP, refs. Also MCP, Firefox, iOS Simulator, cloud providers. | 56.6k | 12.9M (npm) | 21 MB native binary, installed through npm or Homebrew | 142 versions in 11 months |
| [`playwright-cli`](https://github.com/microsoft/playwright-cli) | Microsoft | CLI over Playwright with bundled agent skills, per-session Node daemon | 16.1k | 8.2M (npm) | Node 20 or newer | Every one to two weeks |
| [Playwright MCP](https://github.com/microsoft/playwright-mcp) | Microsoft | MCP server over the same engine | 41.3k | 49.0M (npm) | Node 20 or newer | Every one to two weeks |
| [`chrome-devtools-mcp`](https://github.com/ChromeDevTools/chrome-devtools-mcp) | Google | MCP server and CLI over Puppeteer, strongest at debugging and performance traces | 64.0k | 13.9M (npm) | Node | Weekly |
| [`browser-use`](https://github.com/browser-use/browser-use) | Browser Use | Python agent and CLI. The model writes Python against a persistent REPL and raw CDP. Sells cloud browsers and stealth. | 124.0k | 8.1M (PyPI) | Python 3.11 or newer, cloud browser and API key by default | Several a week |
| [`dev-browser`](https://github.com/SawyerHood/dev-browser) | Independent | Agent writes Puppeteer scripts against a persistent browser | 6.8k | not checked | Bundled Bun binary. No Windows. | Last push November |
| [`playwriter`](https://github.com/remorses/playwriter) | Independent | Extension that lets agents drive the user's own logged-in Chrome | 4.2k | not checked | Node plus a Chrome extension | Active |
| [`rodney`](https://github.com/simonw/rodney) | Independent | Go CLI over a persistent headless Chrome | 770 | not checked | Go binary | Last push March |

Two more projects matter as base rates. [`AgentChrome`](https://github.com/Nunley-Media-Group/AgentChrome) is a Rust CDP CLI for agents with 63 minor versions, 11 stars, and 447 total crate downloads. [`public-browser`](https://github.com/Silbercue/public-browser) advertises a benchmark win over `agent-browser` and has 23 stars. Both are technically credible late entrants with no adoption. **[M]**

### Who each tool is for

| Tool | Target user and job |
|---|---|
| `agent-browser` | A coding agent in a shell that needs to drive a page one short command at a time. Also sandboxes and cloud browsers. |
| `playwright-cli` | A coding agent testing a web app, with a path into Playwright tests, traces, and codegen |
| Playwright MCP, `chrome-devtools-mcp` | Agents in MCP clients without shell access. Debugging and performance work. |
| `browser-use` | Autonomous agents on the open web, including bot-protected sites, usually on a paid cloud browser |
| `playwriter`, `browser-use` harness | Agents acting inside the user's own logged-in browser |

Snap CLI as planned targets the first row and nothing else.

### `PLAN.md` §1 claims against what ships today

| `PLAN.md` pain point | Status today | Evidence |
|---|---|---|
| Snapshot token bloat after every action | **Closed.** `playwright-cli` writes the snapshot to a file and prints a link. `agent-browser` prints `✓ Done`. | **[M]** §4.3 |
| No bounded output | **Mostly closed.** `agent-browser --max-output` truncates with a footer, and `-i`, `--delta`, and `-d` exist. Neither tool caps output by default. | **[M]** |
| Silent no-op actions | **Mostly closed.** `playwright-cli` prints "Snapshot changes since rN: None" by default. `agent-browser --observe` prints `unchanged` or a delta. Neither fails the command. | **[M]** |
| Occluded clicks reported as success | **Closed.** `agent-browser` fails in 7 ms and names the covering element. `playwright-cli` fails after its 5 s wait. | **[M]** §4.4 |
| Stale refs resolve to the wrong node | **Closed in `playwright-cli`**, which prefixes refs with a frame generation (`f1e3`) and fails in 150 ms. **Open in `agent-browser`** for replaced elements. | **[M]** §4.4 |
| Zombie browsers, hanging commands | **Partly open in both.** See §4.5. | **[M]** |
| Cited Playwright issues | All six are closed. Four were fixed. Two were closed as not planned: [#42777](https://github.com/microsoft/playwright/issues/42777) and [#41530](https://github.com/microsoft/playwright/issues/41530). | **[M]** |
| Single binary, no Node | `agent-browser` is a native binary. npm is its installer, with Homebrew as an alternative. | **[P]** README |
| Warm command under 150 ms | `agent-browser` measures 4 to 50 ms | **[M]** §4.2 |
| Passwords kept out of output | `agent-browser` masks password fields in snapshots and has an auth vault with `--password-stdin`. `playwright-cli` echoed the password back in its "Ran Playwright code" output. | **[M]** |

---

## 4. Measured comparison

### 4.1 Method

| | |
|---|---|
| Machine | Apple M5, 10 cores, 16 GB, macOS 27.3 |
| Browser | Microsoft Edge 159.0.4402.55, headless, the same binary for both tools |
| Tools | `agent-browser` 0.45.1 (native arm64 binary), `@playwright/cli` 0.1.27 on `playwright-core` 1.67.0-alpha-2026-12-17, Node 22.23.3 |
| Fixture | Four static pages on a loopback server: a sign-up form, a traps page, a `pushState` page, and a 300-row catalog |
| Timing | Wall clock around each CLI process, including process start, from Python `perf_counter` |
| Process counts and memory | `ps` on the daemon's descendant tree. RSS is summed across processes, which double-counts shared pages. |
| Tokens | `tiktoken` `cl100k_base` over stdout. This is a proxy. Claude's tokenizer will give different absolute numbers. |
| Hang rule | A command that exceeds a harness cap of 60 s (90 s in the frozen-page test) is killed and counted as hung |

Both tools were installed into a scratch directory, not globally. The harness and fixtures are in the appendix.

**Limits.** One machine, one operating system, one browser, small samples, synthetic pages, no model in the loop. These results show what the tools do on this fixture. They are not task success rates, and they say nothing about Linux or Windows.

**Snap CLI was not measured because it has no end-to-end command surface.** The CDP timings in ADR 0001 are protocol round trips from a Python spike and are not comparable to anything below.

### 4.2 Latency and memory **[M]**

| Measurement | `agent-browser` | `playwright-cli` |
|---|---|---|
| Cold `open`, no daemon running (n=10), p50 | 457 ms | 538 ms |
| `close` (n=10), p50 | 189 ms | 225 ms |
| Warm `eval 1+1` (n=30), p50 / p95 | 3.8 / 4.1 ms | 663 / 665 ms |
| Warm `snapshot`, small page (n=30), p50 / p95 | 5.1 / 5.7 ms | 127 / 129 ms |
| Warm `snapshot`, 300-row page (n=30), p50 / p95 | 48.5 / 50.0 ms | 161 / 163 ms |
| Warm `click` (n=30), p50 / p95 | 50.2 / 67.0 ms | 682 / 686 ms |
| Warm `fill` (n=30), p50 / p95 | 50.2 / 52.6 ms | 129 / 131 ms |
| 7-command sign-up flow including cold start (n=10), p50 | 710 ms | 1,950 ms |
| 4 sessions in parallel, 5 rounds, flows passed | 20 of 20 | 20 of 20 |
| Daemon RSS, idle | 11 MB | 126 MB |
| Browser tree, idle on the form page | 13 to 14 processes, about 1,060 MB summed | 7 processes, about 560 MB summed |

How to read this:

- `agent-browser` is at the floor. Its client round trip is under 5 ms. There is no speed position left for another Rust CLI.
- `playwright-cli` pays about 125 ms of Node start-up per command, plus half a second after `click` and `eval`. §4.8 confirms the second part is a documented, configurable settle wait. In an agent loop where the model takes seconds per step, this is noticeable but rarely decisive. **[E]**
- The Rust daemon saves about 115 MB. The browser dwarfs it, and here `agent-browser`'s launch flags cost about 500 MB more than Playwright's on the same Edge binary. Launch flags matter more than the daemon's language. The comparison may differ with Chrome for Testing. **[U]**

`agent-browser`'s own [benchmark notes](https://github.com/vercel-labs/agent-browser/tree/main/benchmarks) say the same thing: "Command latency is dominated by Chrome DevTools Protocol round trips, so per-command differences between daemons are usually small." **[P]**

### 4.3 Output size **[M]**

| Output | `agent-browser` bytes / tokens | `playwright-cli` bytes / tokens |
|---|---|---|
| `open` | 99 / 30 | 434 / 155 |
| `snapshot`, sign-up form | 399 / 121 | 664 / 217 |
| `snapshot -i`, sign-up form | 246 / 77 | no interactive-only flag |
| `click` reply | 9 / 4 | 302 / 103 |
| `fill` reply | 9 / 4 | 110 / 31 |
| 7-command flow, all stdout | 685 / 220 | 2,056 / 676 |
| `snapshot`, 300-row catalog | 116,822 / 39,983 | 118,114 / 41,233 |
| `snapshot -i`, 300-row catalog | 81,817 / 31,846 | not applicable |
| Agent skill text loaded once | 20,439 / 4,652 (`skills get core`) | 17,726 / 4,258 (`SKILL.md`) |

Both tools are cheap on small pages and both will put about 40,000 tokens into context for a large page unless the agent asks for less. `agent-browser --max-output 1200` truncated correctly with a footer. A sensible default cap is the only token gap I found, and it is a one-line configuration change for either incumbent.

### 4.4 Reliability traps **[M]**

Five trials per case, a fresh page load each time. Outcomes were identical across all five trials in every case. The `--observe` result, the `--max-output` check in §4.3, and the password observations in §3 come from single manual runs.

| Trap | `agent-browser` | `playwright-cli` |
|---|---|---|
| Click a button covered by a cookie banner | Exit 1 in 7 ms. Names `div#banner`. Handler did not run. | Exit 1 after 5,145 ms. Generic timeout with a call log. Handler did not run. |
| Click a disabled button | Exit 1 in 5 ms | Exit 1 after 5,137 ms |
| Click a button that does nothing | Exit 0, `✓ Done`. With `--observe`: `unchanged`. | Exit 0, prints "Snapshot changes: None" |
| Ref whose element was replaced by an identical one | **Exit 0. Clicked the new element.** | Exit 1 in 149 ms, "Ref not found … capture new snapshot" |
| Ref for "Confirm" on Order A, after Order A is removed and Order B appears with its own "Confirm" | **Exit 0. Clicked Order B's button. 5 of 5.** | Exit 1 in 151 ms. Nothing clicked. |
| Ref used after navigating to another page | Exit 1 in 4 ms, "document no longer loaded" | Exit 1 in 152 ms |
| Ref used after `pushState` in the same document | Works | Works |
| `alert()` opened by a click | Auto-handled. Next commands work. | Reports the dialog. Blocks other commands with a clear message until `dialog-accept`. |

The wrong-element click is documented behavior. `agent-browser snapshot --help` says a replaced element "can be recovered by role and name when the match is unique." An outside contributor opened [PR #2828](https://github.com/vercel-labs/agent-browser/pull/2828) on 2 December to add `--strict-refs`. It is 278 lines and still open. This is Snap CLI's "no silent ref guessing" invariant, and `playwright-cli` already honors it.

### 4.5 Hangs and orphans **[M]**

| Test | `agent-browser` | `playwright-cli` |
|---|---|---|
| Processes left 2 s after `close` (n=10) | 0 | 0 |
| Page enters an infinite loop, then `snapshot` (n=3) | Exit 1 after 33.0 s, `page_wedged` | Exit 1 after 30.1 s, "Timeout 30000ms exceeded" |
| Same frozen page, then `eval` (n=3) | Exit 1 after 33.0 s | **No return within 90 s. 3 of 3.** |
| Same frozen page, then `close` | 0.14 to 0.24 s, 0 survivors | 0.23 to 0.25 s, 0 survivors |
| Daemon killed with `SIGKILL`: browser processes alive after 10 s (n=5) | **13 of 13, every trial** | **5 of 7, every trial.** Browser root, GPU, and utility processes. Renderers exit. |
| Next `open` on the same session name | Starts a second browser. The first stays alive. | Starts a second browser. The first stays alive. |
| `close` after that | Orphans remain | Orphans remain |
| Temporary browser profile left on disk after the daemon kill (n=5) | 5 of 5 | 5 of 5 |

I confirmed the `playwright-cli` case by hand: the Edge root was re-parented to PID 1 and still running 30 seconds later. This may be specific to Edge on macOS. Playwright's bundled Chromium was not tested. **[U]**

A daemon dying by `SIGKILL` is uncommon. It happens under memory pressure, on forced shutdown, and when a supervisor kills by process group. The harness removed every orphan it created.

### 4.6 What the upstream trackers say

| Signal | `agent-browser` | `playwright-cli` |
|---|---|---|
| Open issues | 103 open, 773 closed | 0 open, 257 closed |
| Open hang and orphan reports | At least six, the oldest from May: [#1334](https://github.com/vercel-labs/agent-browser/issues/1334), [#1660](https://github.com/vercel-labs/agent-browser/issues/1660), [#1713](https://github.com/vercel-labs/agent-browser/issues/1713), [#1741](https://github.com/vercel-labs/agent-browser/issues/1741), [#2540](https://github.com/vercel-labs/agent-browser/issues/2540), [#2994](https://github.com/vercel-labs/agent-browser/issues/2994) | None open. Recent reports were closed within days. |
| Outside contributions | 383 open pull requests. Of 329 merged since 21 September, 313 came from three people and about 12 from anyone else. | Not assessed |
| Windows | Unsigned binary quarantined by Defender, open since February ([#382](https://github.com/vercel-labs/agent-browser/issues/382)). Several launch and timeout reports. | Maintainers declined a Windows hang report that reproduced only under one harness ([#41530](https://github.com/microsoft/playwright/issues/41530)) |

`agent-browser` issue [#2853](https://github.com/vercel-labs/agent-browser/issues/2853), now closed, reported one run leaving 66 daemons and 810 Chrome processes using 12.7 GB. Issue [#2994](https://github.com/vercel-labs/agent-browser/issues/2994) reports 14 daemons parked forever after normal exit. These are user reports. **[P]**

My frozen-page run did not reproduce the indefinite hang in #1713. Version 0.45.1 returned `page_wedged` in 33 seconds, so that report is at least partly fixed.

### 4.7 Security and privacy notes

These are observations, not an audit.

| Tool | Observation |
|---|---|
| `agent-browser` | Session files are mode `0600` inside a `0755` directory. Each daemon opened a loopback TCP listener, and the browser is launched with `--remote-debugging-port=0`, so any local process that finds the port can drive the browser. **[M]** The npm postinstall downloads the binary without checksum verification ([#1422](https://github.com/vercel-labs/agent-browser/issues/1422), open). **[P]** It ships domain allowlists, action policies, and an auth vault. **[P]** |
| `playwright-cli` | Launches the browser with `--remote-debugging-pipe`, and its daemon had no TCP listener. Its sockets are mode `0755` inside the per-user temporary directory. Echoed a filled password to stdout. **[M]** |
| `chrome-devtools-mcp` | Usage statistics are on by default, and performance tools may send URLs to Google's CrUX API. **[P]** README |
| `browser-use` | Telemetry is on by default, and the default browser is a paid cloud browser. **[P]** README |
| Snap CLI as planned | Peer-credential checks and a session token on the IPC socket are stronger than what I observed elsewhere. ADR 0002 keeps a loopback debugging port in the MVP, which is the same exposure as `agent-browser`. |

For a Microsoft 365-first organization, `playwright-cli` is the closest fit for internal use today: it is Microsoft-maintained, it drives the installed Edge through `--browser=msedge`, and it avoids a debugging port. Evaluate the telemetry defaults of the Google and Browser Use tools before anyone uses them on internal sites.

### 4.8 Where the time goes **[M]**

This separates runtime overhead from browser work and from deliberate waits. Same machine, browser, and tool versions as §4.1, n=30 per row. "Daemon-direct" means a request written straight to Playwright CLI's daemon socket from an already-running process, which removes the Node client from the measurement.

| Component | `playwright-cli` | `agent-browser` |
|---|---|---|
| Process start with no work (`--version`), p50 | 120.8 ms. `node -e 0` alone is 18.5 ms, so about 100 ms is loading the CLI's own code. | 3.0 ms. An empty process spawn is 1.5 ms. |
| Daemon and browser, `snapshot` | 1.0 ms daemon-direct | 5.3 ms for the whole command |
| Daemon and browser, `eval 1+1` | 1.9 ms daemon-direct, settle off | 3.9 ms for the whole command |
| Daemon and browser, `click` | 33.4 ms daemon-direct, settle off | 53.0 ms for the whole command |
| Fixed wait after each action | 500 ms by default. Documented as `timeouts.settle` and `PLAYWRIGHT_MCP_TIMEOUT_SETTLE`. | None found. `click`, `fill`, and `focus` take about 50 ms against 4 ms for `eval`. I did not identify the cause. |

Whole-command p50 under each configuration:

| Command | `playwright-cli` default | `playwright-cli`, settle 0 | `agent-browser` |
|---|---|---|---|
| `snapshot` | 128.6 ms | 128.9 ms | 5.3 ms |
| `eval 1+1` | 660.9 ms | 129.1 ms | 3.9 ms |
| `click` | 683.8 ms | 149.9 ms | 53.0 ms |

What this shows:

- **Playwright CLI's engine is not slow.** Its daemon answers a snapshot in 1 ms and an evaluation in 2 ms.
- **About 127 ms of every Playwright CLI command is the Node client**, and it is the same for every command. This is the only part that a native runtime removes.
- **About 500 ms of every Playwright CLI action is a configurable wait.** No language removes it. Setting it to 0 makes `click` 4.6 times faster and `eval` 5.1 times faster with no other change.
- A native client placed in front of Playwright's existing daemon would cost roughly the daemon-direct time plus 3 ms. **[E]** That is an inference from the rows above. I did not build one.

The source confirms the wait. `waitForCompletion` in `playwright-core` reads `config.timeouts?.settle ?? 500`, waits that long after the action, and waits again if the action started any network request.

### 4.9 What the settle wait buys **[M]**

Speed that returns stale state only moves the waiting to the agent. This test clicks a button that updates the page later, then checks whether the very next command sees the update. Ten trials per cell.

| Update is triggered by | `playwright-cli` default | `playwright-cli`, settle 0 | `agent-browser --observe` |
|---|---|---|---|
| Timer, 200 ms | 659 ms, seen 10 of 10 | 148 ms, seen 0 of 10 | 59 ms, seen 0 of 10 |
| Timer, 800 ms | 660 ms, seen 0 of 10 | 153 ms, seen 0 of 10 | 59 ms, seen 0 of 10 |
| `fetch`, 200 ms | 1,163 ms, seen 10 of 10 | 427 ms, seen 10 of 10 | 388 ms, seen 10 of 10 |
| `fetch`, 800 ms | 1,523 ms, seen 10 of 10 | 1,027 ms, seen 10 of 10 | 989 ms, seen 10 of 10 |

Each cell is the `click` p50 and how often the next command saw the update.

- **All three wait for network requests the action starts.** Playwright CLI does so even with settle at 0. `agent-browser` does so with `--observe`, the configuration measured here.
- **The fixed 500 ms buys one thing: updates driven by a timer shorter than the wait.** Nothing here catches the 800 ms timer.
- **`agent-browser` already has the fast, network-aware behavior** a new tool would want, behind `--observe`. A new tool cannot claim it as an advantage over `agent-browser`.
- On a network-triggered update, Playwright CLI's default pays the settle twice, which is why 200 ms of real work takes 1,163 ms.

**Correction, added while porting this test to the benchmark.** Two things in this section depend on details the first run did not vary.

- Without `--observe`, `agent-browser` does not wait for the request. Its click returned in about 57 ms and the next command did not see a `fetch`-driven update, in 2 of 2 trials. The network-aware wait is opt-in.
- A `Cache-Control: no-store` header on the `fetch` response makes Playwright CLI's wait run to its 5-second cap. The same click took 0.46 seconds without the header and 5.2 seconds with it, in single runs with settle at 0. The fixture server used above sent no cache header. The benchmark now measures both.

### 4.10 Frames, shadow DOM, and error shapes **[M]**

One page with an open shadow root, a closed shadow root, a same-origin iframe containing a second iframe, and a cross-origin iframe. Single run per tool.

| Target | `playwright-cli` | `agent-browser` |
|---|---|---|
| Button in an open shadow root | In snapshot, click works | In snapshot, click works |
| Button in a closed shadow root | Absent from the snapshot, with no notice | In snapshot, click works |
| Button in an iframe | Ref `f1e2`, click works | Ref `e6`, click works |
| Button in an iframe inside that iframe | Ref `f3e2`, click works | Ref `e8`, click works |
| Button in a cross-origin iframe | Ref `f2e2`, click works | Ref `e9`, click works |

Both tools already target nested and cross-origin frames. Playwright CLI's refs carry a frame prefix. `agent-browser` documents a nesting limit of four levels and says cross-origin frames that block accessibility access are "silently skipped". **[P]**

How each tool reports a failure with `--json`:

| Failure | `playwright-cli` | `agent-browser` |
|---|---|---|
| Unknown ref | Exit 1, `{"isError": true, "error": "<text>"}` | Exit 1, `{"success": false, "error": "<text>"}` |
| Navigation to a refused port | Exit 1, same shape | Exit 1, same shape |
| Unknown command | Exit 1, same shape | Exit 1, adds `"type": "unknown_command"` |
| Unknown flag | Exit 1, same shape | Exit 1, adds `"type": "invalid_value"` |

Both use a single non-zero exit code. Playwright CLI has no machine-readable error class. `agent-browser` has one for usage errors and for a few runtime states such as `page_wedged` and `tab_gone`, but not for an unknown ref or a failed navigation.

---

## 5. Where the evidence stands

| Class | What is in it |
|---|---|
| **Measured here** | Everything in §4.2 to §4.5 and §4.8 to §4.10, the repository state in §2, GitHub and registry counts in §3 and §4.6, and the issue counts in §6 and §7 |
| **Read from primary sources, not re-verified** | README and help text for each tool. `agent-browser`'s changelog and security documentation. Individual upstream issues and maintainer replies. The `waitForCompletion` source in `playwright-core` 1.67.0-alpha. |
| **Third-party comparisons, not used** | Blog posts and vendor-run benchmarks surfaced in search. I did not read them in full, and none of their numbers appear here. |
| **Estimates** | Effort figures, adoption odds, and the cost of a native client in front of Playwright's daemon |
| **Unknown** | Behavior on Linux and Windows. Behavior with Chrome for Testing. Task success with a model in the loop on real sites. Leak rates over long sessions. Whether the incumbents will close the gaps first. Every performance and reliability figure for Snap CLI itself. |

One discrepancy is unresolved. ADR 0002's spike saw Edge exit fully on macOS when its debugging pipe closed. In §4.5, Playwright CLI also drives Edge over a pipe, and the Edge root survived the daemon's death for at least 30 seconds. The launch flags differ. The prototype must settle which behavior is real before pipe transport is relied on for containment.

---

## 6. What users actually complain about, and whether native code changes it

### Method

I downloaded every issue, excluding pull requests, from three sources and classified each by its title:

- `microsoft/playwright-cli`, created in 2026: 186 issues
- `microsoft/playwright`, created in 2026, with "CLI" in the title, from the 600 most recent that mention `playwright-cli`: 85 issues
- `vercel-labs/agent-browser`, all issues: 876

Classification is by keyword rule, first match wins. I read every Playwright title to check the rule. The `agent-browser` set was classified by rule with spot checks. **Limits:** titles only, one reviewer, and 13 to 17% of each set landed in "other". About a quarter of the Playwright lifecycle bucket was misfiled by the rule, so read the shares as approximate.

### What the trackers contain

| Category | Playwright CLI, both sources (n=271) | `agent-browser` (n=876) |
|---|---|---|
| Skills, docs, configuration | 57 (21%) | 40 (5%) |
| Launch, attach, profiles, extension | 42 (15%) | 256 (29%) |
| Actions and input | 26 (10%) | 108 (12%) |
| Lifecycle: hangs, orphans, daemon, close | 25 (9%) | 135 (15%) |
| Install and distribution | 25 (9%) | 64 (7%) |
| Snapshot and refs | 22 (8%) | 58 (7%) |
| Output, tokens, exit codes | 12 (4%) | 15 (2%) |
| **Performance and memory** | **3 (1%)** | **4 (0.5%)** |
| Other and smaller categories | 59 (22%) | 196 (22%) |

**Almost nobody files an issue saying the tool is slow.** People file issues when it hangs, leaks a browser, will not attach, will not install, or the bundled skill text is wrong.

### Recurring Playwright CLI complaints, sorted by cause

| Complaint | Examples | Cause | Would native code change it? |
|---|---|---|---|
| Skill and documentation drift | [#327](https://github.com/microsoft/playwright-cli/issues/327), [#518](https://github.com/microsoft/playwright-cli/issues/518), [playwright#42135](https://github.com/microsoft/playwright/issues/42135) | Process | No |
| Attach, profile, and extension behavior | [#227](https://github.com/microsoft/playwright-cli/issues/227), [#256](https://github.com/microsoft/playwright-cli/issues/256), [#270](https://github.com/microsoft/playwright-cli/issues/270), [#483](https://github.com/microsoft/playwright-cli/issues/483) | Features and fixes | No |
| Orphaned browsers and unbounded daemon lifetime | [#312](https://github.com/microsoft/playwright-cli/issues/312), [#388](https://github.com/microsoft/playwright-cli/issues/388), [#460](https://github.com/microsoft/playwright-cli/issues/460), [playwright#42428](https://github.com/microsoft/playwright/issues/42428) | Design. Fixed upstream with an idle timeout. Orphans after daemon death remain. **[M]** | No |
| Hangs from waits with no deadline | [#489](https://github.com/microsoft/playwright-cli/issues/489), [#549](https://github.com/microsoft/playwright-cli/issues/549), [playwright#41714](https://github.com/microsoft/playwright/issues/41714), `eval` on a frozen page **[M]** | Design. Each was fixed one call site at a time. | No |
| Sockets, session names, multi-user paths | [#287](https://github.com/microsoft/playwright-cli/issues/287), [#474](https://github.com/microsoft/playwright-cli/issues/474), [#500](https://github.com/microsoft/playwright-cli/issues/500), [#501](https://github.com/microsoft/playwright-cli/issues/501), [playwright#42153](https://github.com/microsoft/playwright/issues/42153) | Fixes | No |
| Error reporting and exit codes | [#502](https://github.com/microsoft/playwright-cli/issues/502), [playwright#42028](https://github.com/microsoft/playwright/issues/42028), [playwright#42076](https://github.com/microsoft/playwright/issues/42076) | Fixes. One exit code and untyped errors remain. **[M]** | No |
| **Node and package-manager coupling** | [#340](https://github.com/microsoft/playwright-cli/issues/340), [#365](https://github.com/microsoft/playwright-cli/issues/365), [#396](https://github.com/microsoft/playwright-cli/issues/396), [playwright#38819](https://github.com/microsoft/playwright/issues/38819), [playwright#44259](https://github.com/microsoft/playwright/issues/44259), Homebrew formula declined in [#242](https://github.com/microsoft/playwright-cli/issues/242) | **Architecture** | **Yes.** It removes this class and adds another: unsigned binaries, quarantine, and libc variants. See `agent-browser` [#382](https://github.com/vercel-labs/agent-browser/issues/382) and [#1422](https://github.com/vercel-labs/agent-browser/issues/1422). |
| **Coupling to Playwright's browser builds** | [#219](https://github.com/microsoft/playwright-cli/issues/219), [#210](https://github.com/microsoft/playwright-cli/issues/210), [#309](https://github.com/microsoft/playwright-cli/issues/309), [playwright#41976](https://github.com/microsoft/playwright/issues/41976), back/forward cache in [playwright#42777](https://github.com/microsoft/playwright/issues/42777) | **Architecture**, of Playwright's engine and not of its language | Partly. Direct CDP is not tied to Playwright's builds, and it takes on Chrome protocol drift itself. |
| **Per-command start-up** | Compile cache request declined in [playwright#44347](https://github.com/microsoft/playwright/issues/44347). 121 ms measured. | **Architecture**: a Node process per command | **Yes.** 3 ms measured for `agent-browser`. |
| **Daemon memory** | [#360](https://github.com/microsoft/playwright-cli/issues/360) | **Architecture** | **Yes**, 126 MB to 11 MB. The browser uses five to ten times more than either. |
| Post-action wait | No complaint found. 500 ms measured. | Configuration | No |

By my reading, **15 to 20 of the 271 Playwright CLI issues, about 7%, trace to architecture.** Most of those are install and browser-build coupling.

### What happened when `agent-browser` went native

`agent-browser` is a natural experiment. It began as a Rust client in front of a Node and Playwright daemon, and replaced the daemon with Rust in version 0.23.0 on 27 March 2026.

- **Its own published result** was "18x less memory", from 143 MB to 8 MB, and "1.6x faster cold start", from 1,002 ms to 617 ms. It claimed no per-command gain, and its benchmark notes say per-command differences between daemons "are usually small". **[P]**
- **Lifecycle complaints did not fall.** Their share of its issues was 11.9% before the rewrite, 14.6% from then to July, and 19.6% since August. Performance complaints stayed under 1% throughout. **[M]** Adoption and feature growth confound this, so it shows only that going native did not make the problem go away.
- **Today the Rust tool has the weaker lifecycle record.** It has at least six open hang and orphan reports. Playwright CLI has none open.

### Answer

A native stack reliably changes three things: about 120 ms of start-up per command, about 115 MB of daemon memory, and the need for a Node install. It does not change the settle wait, the browser's own work, or whether waits have deadlines, refs are strict, and processes are contained. Those come from design and test discipline, and the Rust incumbent currently does worse on them than the Node one.

**For this project, Rust is a reasonable implementation choice and not a reason to expect a win.**

---

## 7. Feature wishlist, checked against what exists

The owner supplied a feature list drawn from a search summary. That list mixes the Playwright CLI with the Playwright test runner and is not a verified ranking. Each item below was checked against Playwright CLI 0.1.27, Playwright's documentation, `agent-browser` 0.45.1, and the three trackers. "Demand" counts issue titles that match the topic across the 1,147 issues in §6.

### What exists today

| Wish | Playwright CLI and Playwright | `agent-browser` | Verified gap | Demand in trackers |
|---|---|---|---|---|
| **1. Safe mode and guardrails** | Origin allow and block lists, documented as "*does not* serve as a security boundary and *does not* affect redirects". Service-worker blocking. A `file://` guard. No command-level policy in the CLI. **[P]** | Action policy with allow or deny by category, confirmation gating, a domain allowlist that also covers WebSocket, EventSource, `sendBeacon`, and WebRTC, and content boundary markers. Documents its own limits: WebSocket blocking is "best-effort" and the allowlist "is not an operating-system firewall". **[P]** | Small against `agent-browser`: no named presets, no rule on HTTP method. Real against Playwright CLI: no way to deny commands. | Low. No relevant Playwright title. In `agent-browser`, 26 titles match, mostly defects in the policy and allowlist it already has, such as [#1612](https://github.com/vercel-labs/agent-browser/issues/1612). |
| **2. Failure classification** | One exit code. `--json` gives `isError` and a text message. **[M]** Earlier defects fixed: exit 0 on error, JSON as a string blob. | One exit code. A `type` field on usage errors and a few runtime codes. **[M]** | **Real in both.** Neither gives a machine-readable class, a retry hint, or distinct exit codes. | Moderate. About 8 Playwright titles on exit codes and JSON errors, all fixed individually. |
| **3. Frame and shadow DOM refs** | Works for nested and cross-origin frames and open shadow roots, with frame-prefixed refs. Closed shadow roots are omitted without notice. **[M]** | Works, including closed shadow roots. Four-level nesting limit and silent skips documented. **[M]** **[P]** | Small. What is missing is an explicit "inaccessible" result in place of silent omission. | Moderate in `agent-browser`: 25 titles, with [#279](https://github.com/vercel-labs/agent-browser/issues/279) at 12 upvotes and [#318](https://github.com/vercel-labs/agent-browser/issues/318) open. Low in Playwright. |
| **4. Secret redaction** | Password values kept out of snapshots since [#317](https://github.com/microsoft/playwright-cli/issues/317). Configured `secrets` and `redactUrlParams`, both opt-in and both documented as "a convenience, not a security feature". The filled password was echoed in command output. **[M]** | Passwords masked in snapshots. **[M]** An auth vault with stdin entry. HAR files hold auth headers and tokens unredacted. **[P]** | **Real.** Neither redacts by default across logs, receipts, and artifacts. | Low. 3 Playwright titles and 10 in `agent-browser`, most of them about its auth vault. |
| **5. WebSocket and SSE monitoring** | None. [playwright#44636](https://github.com/microsoft/playwright/issues/44636) is open and confirmed by the maintainers' bot: WebSocket traffic is invisible, and reading an open SSE response hangs until timeout. A fix was closed on 15 December because the team wants "a HAR-like recording" that covers it. | `network requests` filters `xhr`, `fetch`, and `document` only. No frame inspection. | **Real in both today.** Microsoft has said it intends to address it. | Low but current: one open, maintainer-acknowledged request. |
| **6. Unattended operation** | `--json`, idle timeout, non-interactive install. A Windows hang under process managers was declined in [playwright#41530](https://github.com/microsoft/playwright/issues/41530). `eval` has no deadline on a frozen page. **[M]** | `--json`, `install --with-deps`, `doctor`. A 25-second default timeout. Open hang reports. | Partial. The gap is a guaranteed wall-clock bound on every command. | High. It is the lifecycle category in §6. |
| **Output limits** | `--depth`, partial snapshots, file output. No default cap. **[M]** | `--max-output`, `-i`, `--delta`. No default cap. **[M]** | Small: a default. | Low. |
| **POM-oriented codegen** | `codegen`, `recording-start`, `generate-locator`, and test agents. A request for Page Object Model output, [playwright#12330](https://github.com/microsoft/playwright/issues/12330), was opened in 2022, has 54 upvotes, and was closed as not planned. | `record` and saved flows. | Real, and it belongs to the test-authoring use case. | Historic and strong, in the test runner. |
| **BDD wrappers** | Third-party only. | None. | Not a CLI concern. | None: 0 titles. |
| **Mobile** | Device emulation with `--device` and `--mobile`. | Device emulation, plus an iOS Simulator provider with several open defects. | Emulation exists in both. | Low: 13 titles, all `agent-browser` iOS and Android. |

Three of the six launch capabilities are real gaps in both incumbents: failure classification, default redaction, and WebSocket and SSE monitoring. Two are refinements of things that already work: frame refs and unattended operation. One, policy modes, is a real gap against Playwright CLI and a small one against `agent-browser`, which already ships most of it.

### Launch capabilities: specification, acceptance test, and place in the plan

Numbering follows the owner's round 4 list. Effort figures are **[E]** for one person with agent assistance, and assume the minimal core exists.

| # | Capability | Build order | What it must do | Acceptance test | Old `PLAN.md` | New roadmap stage | Depends on | Effort |
|---|---|---|---|---|---|---|---|---|
| 1 | **Policy modes** | 4 | `inspect` allows navigation and reading and denies input, upload, `eval`, and dialog acceptance. `interact` allows the core workflow. A policy file for custom rules. Network rules enforced in the browser: origin allowlist, and in `inspect` a block on non-GET and non-HEAD requests. Denials return a `policy` error naming the rule. | In `inspect`, 100% of denied command types are rejected before any input reaches the page, shown by an empty page event log. 100% of script-initiated POST, form submission, `sendBeacon`, and non-allowlisted WebSocket attempts are blocked on the fixture. 0 false denials on the read-only flow. The GET-with-side-effect fixture passes through and is reported as allowed. | Not in the plan | Capabilities | 2 and 4 | 6 days |
| 2 | **Failure classification** | 1 | Every failure carries a `code`, a `class`, a `retryable` flag, a hint, and what was observed. Classes: usage, policy, target, timeout, navigation or network, browser, session, internal, unknown. A distinct exit code per class. It reports what was observed and does not assign blame. `unknown` is a legitimate answer. | Inject at least 12 distinct faults, 50 trials each. 100% map to the expected code and exit status. No failure exits 0. Every reply validates against a published JSON schema. | §4.4 exit codes, in the MVP | Core, finished in Capabilities | Core | 3 days |
| 3 | **Frame-scoped refs** | 5 | Refs stay stable across snapshots and carry frame scope through nested frames and open shadow roots. Anything unreachable is listed as inaccessible with a reason. A ref from a navigated frame fails as stale. | Fixture with five nesting levels, cross-origin frames, open and closed shadow roots, and a frame that navigates. 100% of targets are either actionable or reported inaccessible. Refs are identical across 100 unchanged re-snapshots. 0 wrong-frame actions in 200 trials. | Phase 2, E2.4 | Capabilities | Core snapshot | 5 days |
| 4 | **Default redaction** | 3 | On by default: password field values, configured secrets, `Authorization`, `Cookie` and `Set-Cookie` headers, and sensitive URL parameters. Applies to stdout, stderr, receipts, snapshots, the daemon log, and saved artifacts. | Plant 20 canary secrets across those four kinds. Run the full suite with verbose logging and failures. Search every byte written: 0 canaries. Document what is not covered: screenshots, visible page text, and `eval` results. | Password masking and stdin `fill` in the MVP. The rest is new. | Capabilities | 2 | 4 days |
| 5 | **WebSocket and SSE monitoring** | 6 | A bounded buffer per connection with an exact count of dropped frames. Filters by URL, direction, and pattern. A wait-for-message command with a deadline. An open SSE stream can be read without waiting for it to close. | Echo and ticker fixtures. Every frame up to the buffer limit is captured and the drop count is exact. Daemon memory growth stays under 20 MB across 100,000 frames. Every monitoring command returns within timeout plus 0.5 seconds. Redaction applies to frames. | Phase 2, E2.5, in part | Capabilities | 4 and 6 | 6 days |
| 6 | **Unattended operation** | 2 | No prompt, ever. One JSON document on stdout for every command, including errors. Every command returns within its timeout plus 2 seconds. Stdin is read only when asked with `-`. | 10,000 invocations with stdin closed and no terminal, including injected faults: 100% return within bound, 100% of output parses, 0 prompts. The caller's pipes reach end-of-file while the daemon stays alive. | Global constraints and MVP | Core | Core | In core |
| | Output limits | With the core | A default output cap with a truncation notice | The 300-row page returns at most the cap, with a notice | MVP | Core | Core | In core |

### What a safe mode can and cannot promise

The documentation and the acceptance tests must say this plainly. **No mode can guarantee that browsing has no side effects.**

| Layer | Enforceable | Not enforceable |
|---|---|---|
| **Commands the tool accepts** | Refusing `click`, `fill`, `press`, `upload`, `eval`, and dialog acceptance before anything reaches the page. This is fully under the tool's control. | Nothing. This is the strong layer. |
| **Requests the page makes** | Blocking by origin and by HTTP method through browser-level interception, including requests from page scripts, form submissions, and `sendBeacon`. Refusing new WebSocket connections outside the allowlist. Bypassing service workers so their requests are visible. | A GET that changes server state. Many sites do this, and no client can tell. Messages on a WebSocket that is already open. Redirect chains on some paths. Anything in a browser the tool attached to but did not launch. |
| **Code the page runs** | Denying the agent's own `eval`. | The page's own JavaScript, which still runs and can retry, queue, or defer work. |
| **The machine** | Nothing. | Network egress. Only a container or firewall bounds that. |

`inspect` therefore means "the agent cannot send input, and the page cannot send non-GET requests". It does not mean read-only. Both incumbents make the same disclaimer about their own controls.

### After launch

| Item | Why it waits |
|---|---|
| POM-oriented codegen | Real historic demand, in the test-authoring use case. It serves QA engineers writing suites, a different audience from harness and CI builders. Old plan: Phase 3, E3.4. |
| BDD wrappers | No request in any of the three trackers. Not in the old plan. |
| Advanced mobile | Emulation exists in both incumbents. Real-device and simulator support is where `agent-browser` has its most persistent open defects. Old plan: Phase 2, E2.7. |

### Is streaming a differentiator?

It is a verified gap in both tools today, and it suits agents working on chat interfaces, dashboards, and collaborative apps, where `fetch` inspection shows nothing. Two cautions. Demand in the trackers is a single request. Microsoft closed a working fix only because it wants a broader design, so the gap may be short-lived. It is last in the build order for that reason, and the one to drop first if the schedule slips.

---

## 8. Product thesis and the smallest comparable prototype

### Thesis

> A browser command that an agent harness can call unattended: it speaks Playwright CLI's commands, returns inside its deadline every time, says precisely what went wrong, never acts on the wrong element, and leaves nothing behind. A public benchmark shows where it wins and where it loses.

The claim is about discipline. It is not about language. Each target has to come from a specific mechanism:

| Target | Mechanism | Comes from | Evidence it is possible | Evidence Snap CLI does it |
|---|---|---|---|---|
| 2× on slow operations | No runtime start per command. No fixed wait; wait for the navigation and requests an action starts. | Stack, and design | `agent-browser --observe` does both. **[M]** | None |
| Competitive with `agent-browser` | Same architecture class | Design | Not applicable | None |
| Fewer critical failures | A deadline on every wait. Strict refs. Process containment with a reaper for crashed daemons. Typed errors. | Design and tests | Both incumbents fail at least one class. **[M]** | Process-tree tests on three operating systems and the ADR spikes only |
| Easy switching | Playwright CLI's command names, argument order, `-s=<session>`, and ref tokens | Design | `agent-browser` output is already close | None |

### What "compatible" means

Compatible means an agent holding only Playwright CLI's skill file can run the core workflow without edits. It covers command names and arguments, the session flag, ref tokens including frame prefixes, and the snapshot line grammar. It does not cover Playwright CLI's Markdown reply wrapper, its generated code blocks, or its file layout. The binary will not carry the Playwright name, and any description says "compatible with" and nothing that suggests affiliation.

### Prototype scope

| | |
|---|---|
| **Commands** | `open`, `goto`, `snapshot`, `click`, `fill`, `check`, `press`, `eval`, `close`. These are the commands the benchmark's flow and traps use. |
| **Platforms** | Linux x64 and macOS arm64. Windows comes before launch, not before the prototype gate. |
| **Browser** | Chrome for Testing, Chrome, and Edge through CDP |
| **Included because the benchmark measures them** | A deadline on every wait, typed errors with exit codes, a default output cap, strict refs, and the orphan reaper |
| **Left out** | Screenshots, tabs, waits beyond the built-in settle, storage, network tools, attach mode, Windows, installers, and launch capabilities 1, 3, 4, and 5 |
| **Time box** | Two weeks **[E]**. The riskiest parts are the snapshot format and actionability checks. |

### What it reuses

| Existing piece | Use | State |
|---|---|---|
| `platform` | Detached daemon start, process-tree containment and kill | On `main`, tested on three operating systems |
| `browser` | Discovery, isolated launch, bounded shutdown | On `main` |
| CDP client from P1-07 | Deadline-bounded protocol calls | Unmerged at `820b40e`. Merge it only when the prototype starts. |
| ADR 0001 to 0003 | Transport and containment decisions and their measured evidence | On `main` |
| The scratch harness in the appendix | The benchmark | Not in the repository yet |

New work: a minimal daemon with a local socket, the snapshot with frame-scoped refs, actions with actionability and hit-testing, and the Playwright-shaped command front end.

### Two alternatives I considered and rejected

- **A native client in front of Playwright's own daemon.** It would take days and would isolate the stack effect cleanly. It still needs Node, depends on a private protocol with a version check, and inherits the hang and orphan failures. It cannot meet the reliability target. Its measurable part is already in §4.8, and the benchmark keeps it as a reference probe.
- **No daemon at all, with each command connecting to the browser directly.** It removes daemon hangs as a class. It also needs an open debugging port, and it cannot hold the persistent listeners that console capture and launch capability 5 require.

---

## 9. Benchmark plan

The benchmark is the first deliverable and the instrument for every gate. It stays private until the owner approves publication.

### Tools under test

| Arm | Configuration | Why |
|---|---|---|
| A1 | `playwright-cli`, defaults | What users get |
| A2 | `playwright-cli` with `PLAYWRIGHT_MCP_TIMEOUT_SETTLE=0` | Separates configuration from architecture |
| A3 | `agent-browser`, defaults | The native baseline |
| A4 | `agent-browser --observe` | Where reply content is compared |
| A5 | The prototype | |

Reference probes are reported and not ranked: process start (`--version`), Playwright daemon-direct requests, and a neutral CDP round trip for the same primitive.

Each arm is one adapter behind a small interface: open, snapshot, act on a ref, evaluate, close, and locate the daemon. The prototype is a fifth adapter, so its definition of done and the public benchmark are the same code.

### Fairness rules

1. **Same browser binary for every arm**, pinned by version: Chrome for Testing as primary, Edge as secondary.
2. **Tool versions pinned** and recorded with every result.
3. **Each tool runs with its documented defaults, plus one documented tuned configuration.** Both are published.
4. **Trap list and thresholds are committed before any prototype result exists.**
5. **Traps come from both trackers and from each tool's strengths**, including cases a new tool is likely to fail, such as auto-waiting for late elements.
6. **Arms are interleaved in random order** with three warm-up runs, on hosted Linux and macOS runners and one local machine.
7. **Sample sizes:** at least 100 per operation for latency and at least 200 per trap, per operating system.
8. **Timing is wall clock around the whole CLI process**, from a monotonic clock.
9. **A hang is no exit within the tool's own stated timeout plus 2 seconds**, or 60 seconds where none is stated.
10. **Everything is published together:** harness, fixtures, versions, raw results, and every case the prototype loses.
11. **Maintainers of the compared tools get the results before publication**, once the owner approves publishing at all.

### Metric definitions

| Metric | Definition |
|---|---|
| Command latency | Wall time from spawn to exit for one command on a warm session. Reported as p50 and p95. |
| Start cost | Command latency of `--version` |
| Daemon time | Round trip for a request written directly to the daemon, where the tool allows it |
| Settle cost | Latency of an action minus latency of the same action with settling disabled, where the tool allows that |
| Runtime overhead | Latency of a constant `eval` with settling disabled, minus the neutral CDP round trip |
| Slow operation | Any operation whose A1 p50 is 500 ms or more on that runner |
| Freshness | Share of trials in which the next command observes an update the action triggered. Cases: timer at 0, 200, 450, and 800 ms; `fetch` at 200 and 800 ms; navigation. |
| Critical failure | One of five outcomes. **Wrong target:** an action lands on an element other than the one the ref was issued for. **False success:** exit 0 when the action did not happen. **Hang:** as in rule 9. **Leak:** any session process or profile directory alive 5 seconds after `close`, or after the daemon is killed and one further command has run. **Unrecoverable session:** three consecutive commands fail and only an out-of-band kill restores service. |
| Critical failure rate | Critical failures divided by trials, per class and overall, with a Wilson 95% interval |
| Compatibility | Share of a fixed list of Playwright CLI invocations, taken from its help text, that are accepted and have the same effect on the fixtures |
| Output cost | Tokens of stdout for the fixed flow, with the tokenizer named |

### Trap list, version 0

Occluded target. Disabled target. No-op action. Element replaced by an identical one. Element replaced by a different entity with the same role and name. Ref used after navigation. Ref used after `pushState`. Ref used after back navigation from the back/forward cache. Dialog opened by a click. Frozen page followed by `snapshot`, `eval`, and `close`. Daemon killed. Client killed mid-command. Four sessions in parallel. Nested frames, open and closed shadow roots. Late-arriving element. Slow and refused navigation. Over-long session name.

---

## 10. Gates

A gate that fails stops the work unless the owner chooses otherwise in writing. Every number is a proposal until the owner confirms it.

### G0. Is the baseline sound and the gap real? End of week 1.

| Check | Pass |
|---|---|
| Repeatability | p50 moves by 10% or less between two full runs, for every operation |
| The gap exists off this machine | On Linux x64 with pinned Chrome for Testing, each of `playwright-cli` and `agent-browser` shows at least one critical-failure class at a rate of 5% or more |

**If neither incumbent shows any critical-failure class at 1% or more on Linux, stop.** The §4 findings would then be artifacts of macOS and Edge.

### G1. Does the minimal core meet the owner's targets? End of the two-week build.

| ID | Measure | Pass | If it fails |
|---|---|---|---|
| S1 | Slow operations against A1 | p50 and p95 each at most 0.5 times A1, for every slow operation | Stop. This is the owner's stated speed target. |
| S2 | Every core operation against A2 | p50 strictly below A2 | Continue only with owner sign-off. The win would be configuration alone. |
| S3 | Every core operation against A3 | p50 at most the larger of 1.5 times A3 and A3 plus 10 ms. Cold `open` at most 1.25 times A3. | Continue only with owner sign-off |
| F1 | Freshness on `fetch` and navigation cases | Within 2 percentage points of A1 | Stop. Speed would be bought with stale state. |
| F2 | Freshness on timer cases | Reported. With an explicit settle option set to 500 ms, at least equal to A1. | Report it |
| R1 | Wrong target, false success, hang, leak after `close` | 0 in at least 200 trials each, per operating system | Stop |
| R2 | Overall critical failure rate | At most half the better incumbent's, with Wilson 95% intervals that do not overlap | Stop |
| R3 | No regression | No trap that the prototype fails and both incumbents pass | Stop |
| R4 | Core flow | Succeeds in at least 99.5% of 1,000 runs per operating system | Stop |
| C1 | Compatibility | At least 95% of the core invocation list | Fix before proceeding |

### G2. Launch capabilities

Each capability in §7 passes its own acceptance test, and the full G1 suite still passes afterward. A capability that cannot pass is cut from launch, not shipped partly working.

### G3. Platforms and distribution

The G1 and G2 suites pass on Windows x64. Binaries are signed. Install needs no interaction and no Node.

### G4. Adoption

See §11.

---

## 11. Adoption validation

None of the first four stages needs anything published.

| Stage | When | Test | Pass | Fail |
|---|---|---|---|---|
| V1. Own use | During the Core and Capabilities stages | The owner aliases the prototype in place of Playwright CLI for ten working days and logs every fallback | At least 90% of sessions finish with no fallback, and no critical failure | Under 70% |
| V2. Skill transfer | End of the Core stage | An agent given only Playwright CLI's skill file completes fixture tasks through the prototype. At least 30 runs per task, same model for both tools. | Task success at least 95% of what the same agent achieves with `playwright-cli` | Under 85% |
| V3. Interviews | During the Capabilities stage | Eight private conversations with people who run browser tools inside harnesses or CI | At least 5 of 8 report a critical-failure class in the last 90 days and agree to a trial | Fewer than 3 |
| V4. Private trials | After G2 | Three teams run it in CI for two weeks | At least 2 keep it enabled and report fewer critical failures than before | 0 keep it |
| V5. Public | After the owner approves publication | The benchmark and tool are public for 60 days | At least 3 independent benchmark reproductions, and either 25 outside issue or pull-request authors or 500 stars | None of these |

V3 is the cheapest test of the whole thesis and can start as soon as G0 passes. If fewer than three of eight harness builders say these failures cost them anything, the reliability thesis is wrong whatever the benchmark shows.

---

## 12. Proposed replacement roadmap

This replaces the phases in `PLAN.md` §6 if the owner accepts it. It has not been applied.

| Stage | Duration **[E]** | Delivers | Gate |
|---|---|---|---|
| **Baseline** | 1 week | The tool-neutral suite in `snap-testkit` and `xtask`. The committed trap list and thresholds. Baseline results for A1 to A4 on Linux and macOS. | G0 |
| **Core** | 2 weeks | The nine commands on Linux and macOS, with deadlines, typed errors, output cap, strict refs, and the reaper. A5 results. | G1, V1, V2 |
| **Capabilities** | 4 to 6 weeks | In order: failure classification completed, default redaction, policy modes, frame-scoped refs, WebSocket and SSE monitoring | G2, V3, V4 |
| **Platforms** | 2 to 3 weeks | Windows, signing, installers | G3 |
| **Launch** | After owner approval | Public benchmark, public release | V5 |
| **Later** | Not scheduled | POM-oriented codegen, advanced mobile, further Playwright CLI commands. BDD only if someone asks. | |

The total to launch is 9 to 12 weeks **[E]** if every gate passes first time, which is unlikely.

### What happens to the existing issues

A proposal only. No issue has been touched.

| Existing issue | Proposed disposition |
|---|---|
| P1-01 test kit | Becomes the Baseline stage, widened to a tool-neutral benchmark |
| P1-02 protocol, P1-03 session, P1-05 client, P1-09 daemon | Core, reduced to what nine commands on two platforms need |
| P1-04 platform, P1-06 browser | Done. Reused as they are. |
| P1-07 CDP client | Merge at the start of Core |
| P1-08 driver, P1-11 snapshot, P1-13 actions | Core, with Playwright CLI's command and ref conventions |
| P1-10 CLI surface | Core, rewritten to Playwright CLI's command names |
| P1-12 `wait`, P1-14 `screenshot` | After G1 |
| P1-15 end-to-end suite and bench | Absorbed into Baseline |
| P1-16 docs, P1-17 release | Platforms and Launch |
| E2.4 tabs and iframes | Frames move into Capabilities. Tabs later. |
| E2.5 console and network buffers | The WebSocket and SSE part moves into Capabilities |
| E2.8 Windows end-to-end | Platforms |
| E2.1 to E2.3, E2.6, E2.7, every epic in the old Mocking & Observability and Cross-Browser milestones, and release items R2 to R4 | Close or park. Reopen only on evidence of demand. |
| Release item R1, security review | Before Launch |

---

## 13. Options considered and why this one

| Option | Outcome |
|---|---|
| Continue `PLAN.md` as written | Rejected. It rebuilds what `agent-browser` ships, on a speed premise the measurements do not support. |
| Adopt an existing tool and report defects upstream | Still the fallback if G0 or G1 fails. The owner has asked to hold upstream filing for now. |
| Benchmark first, with a gated build | **Chosen** in round 2. |
| Stop | The result of any failed gate. |

The audience is people whose harness kills a tool call after N seconds and who need every browser command to return inside that deadline and leave nothing behind. `agent-browser` [#1713](https://github.com/vercel-labs/agent-browser/issues/1713) describes that situation in a user's words. The position no vendor can occupy for itself is the neutral benchmark, which is why it comes first and is published whatever it shows.

Base rates still apply. [`AgentChrome`](https://github.com/Nunley-Media-Group/AgentChrome), a Rust CDP CLI for agents, has 11 stars after 63 minor versions. [`public-browser`](https://github.com/Silbercue/public-browser) advertises a benchmark win over `agent-browser` and has 23. Being better on a benchmark has not been enough to be adopted.

---

## 14. Open decisions, assumptions, and risks

### Decisions that change the gates

The owner accepted all three recommendations in round 5. They are decisions R3, R5, and R6 in `PLAN.md` §2.

1. **Settle behavior.** Waiting only for the navigation and requests an action starts is fast, and it misses timer-driven updates that Playwright CLI's default catches (§4.9). Matching Playwright's fixed 500 ms would forfeit most of the speed target. **Recommended:** event-driven by default, an explicit settle option for parity, and both reported. Gates F1 and F2 assume this.
2. **What "2× faster" is measured against.** Against Playwright CLI's defaults the target is easy, and Playwright CLI can match most of it with one environment variable. **Recommended:** keep the owner's target against defaults as S1, and always publish the tuned comparison beside it as S2.
3. **Depth of compatibility.** **Recommended:** commands, flags, session syntax, ref tokens, and snapshot grammar, as §8 defines. Matching the reply wrapper as well would roughly double the front-end work **[E]** and tie the tool to output Microsoft changes often.

### Assumptions

- One person working with agent assistance. A team changes every estimate.
- Hosted Linux and macOS runners are representative enough for G0 and G1.

### Risks

- **Incumbents close the gaps first.** A strict-refs option for `agent-browser` is already an open pull request, [#2828](https://github.com/vercel-labs/agent-browser/pull/2828). Microsoft has said it will address WebSocket inspection. G1's R2 is measured against whatever the incumbents ship at the time.
- **Trap selection bias.** The project chooses the traps, so the incumbents fail the ones it looked for. Rules 4, 5, and 10 in §9 and gate R3 exist to limit this. They do not remove it.
- **Results so far come from one macOS machine with Edge and samples of 3 to 30.** They show that behaviors exist. They are not rates, and G0 exists to test them elsewhere.
- **The benchmark exposes defects in tools from Vercel and Microsoft.** Two are security-relevant and already public upstream: the loopback debugging port and the missing download checksum.
- **A safe mode that is misread as a guarantee is worse than none.** The boundaries in §7 ship with the feature.

---

## 15. Evidence links

**This repository:** `PLAN.md`, `README.md`, `docs/architecture.md`, `docs/adr/0001-cdp-client.md`, `docs/adr/0002-cdp-transport.md`, `docs/adr/0003-process-containment.md`, commit `820b40e` (`git show 820b40e --stat`), and the [issues](https://github.com/RegieSanJuan/snap-cli/issues) and [milestones](https://github.com/RegieSanJuan/snap-cli/milestones).

**`agent-browser`:** [repository](https://github.com/vercel-labs/agent-browser), [changelog](https://github.com/vercel-labs/agent-browser/blob/main/CHANGELOG.md) (the "Full Native Rust" entry), [benchmark notes](https://github.com/vercel-labs/agent-browser/tree/main/benchmarks), [security documentation](https://github.com/vercel-labs/agent-browser/blob/main/docs/content/docs/security.mdx), [npm](https://www.npmjs.com/package/agent-browser), [strict refs PR #2828](https://github.com/vercel-labs/agent-browser/pull/2828), issues [#279](https://github.com/vercel-labs/agent-browser/issues/279), [#318](https://github.com/vercel-labs/agent-browser/issues/318), [#382](https://github.com/vercel-labs/agent-browser/issues/382), [#1334](https://github.com/vercel-labs/agent-browser/issues/1334), [#1422](https://github.com/vercel-labs/agent-browser/issues/1422), [#1612](https://github.com/vercel-labs/agent-browser/issues/1612), [#1660](https://github.com/vercel-labs/agent-browser/issues/1660), [#1713](https://github.com/vercel-labs/agent-browser/issues/1713), [#1741](https://github.com/vercel-labs/agent-browser/issues/1741), [#1892](https://github.com/vercel-labs/agent-browser/issues/1892), [#2540](https://github.com/vercel-labs/agent-browser/issues/2540), [#2853](https://github.com/vercel-labs/agent-browser/issues/2853), [#2994](https://github.com/vercel-labs/agent-browser/issues/2994).

**Playwright:** [`playwright-cli`](https://github.com/microsoft/playwright-cli) (its README holds the configuration schema quoted in §7), [Playwright MCP](https://github.com/microsoft/playwright-mcp), [npm `@playwright/cli`](https://www.npmjs.com/package/@playwright/cli). Issues cited in `PLAN.md`: [playwright#42777](https://github.com/microsoft/playwright/issues/42777), [playwright#41530](https://github.com/microsoft/playwright/issues/41530), [playwright-cli#475](https://github.com/microsoft/playwright-cli/issues/475), [#483](https://github.com/microsoft/playwright-cli/issues/483), [#489](https://github.com/microsoft/playwright-cli/issues/489), [playwright-mcp#1458](https://github.com/microsoft/playwright-mcp/issues/1458). Further issues cited in §6 and §7: [playwright#12330](https://github.com/microsoft/playwright/issues/12330), [playwright#44347](https://github.com/microsoft/playwright/issues/44347), [playwright#44636](https://github.com/microsoft/playwright/issues/44636), and its closed fix [playwright#44637](https://github.com/microsoft/playwright/pull/44637).

**Others:** [`browser-use`](https://github.com/browser-use/browser-use), [`browser-harness`](https://github.com/browser-use/browser-harness), [`chrome-devtools-mcp`](https://github.com/ChromeDevTools/chrome-devtools-mcp), [`dev-browser`](https://github.com/SawyerHood/dev-browser), [`playwriter`](https://github.com/remorses/playwriter), [`rodney`](https://github.com/simonw/rodney), [Lightpanda](https://github.com/lightpanda-io/browser), [Stagehand](https://github.com/browserbase/stagehand), [`AgentChrome`](https://github.com/Nunley-Media-Group/AgentChrome), [`public-browser`](https://github.com/Silbercue/public-browser), [`web-agent-bench`](https://github.com/nsosio/web-agent-bench), [`chromiumoxide`](https://github.com/mattsse/chromiumoxide).

**Issue data:** `gh api repos/<owner>/<repo>/issues?state=all` for `microsoft/playwright-cli` and `vercel-labs/agent-browser`, and `gh api search/issues` with `repo:microsoft/playwright is:issue "playwright-cli"`, all read on 2026-12-21. The classification rules are in the appendix.

**Download counts:** `https://api.npmjs.org/downloads/point/last-month/<package>` for 2026-11-20 to 2026-12-19, and `https://pypistats.org/api/packages/browser-use/recent`.

**Not run:** `browser-use` was not benchmarked. Its CLI defaults to a cloud browser with an API key, or attaches to the user's own logged-in Chrome, and neither fits an isolated local comparison. `chrome-devtools-mcp`'s CLI and the smaller tools were reviewed from documentation only. The policy, redaction, and allowlist features of both incumbents were read from their documentation and not exercised.

---

## Appendix: reproducing the measurements

Install both tools into a scratch directory, serve the fixtures on loopback, and run each phase per tool. `BENCH_ROOT` is the scratch directory that contains `tools/`, `fixture/`, and `bench/`.

```bash
mkdir -p "$BENCH_ROOT"/{tools,fixture,bench} && cd "$BENCH_ROOT/tools"
npm init -y && npm install agent-browser@0.45.1 @playwright/cli@0.1.27
python3 "$BENCH_ROOT/bench/server.py" "$BENCH_ROOT/fixture" 47831 &
cd "$BENCH_ROOT/bench"
for tool in ab pw; do
  python3 harness.py $tool cold 10     > results/${tool}_cold.jsonl
  python3 harness.py $tool warm 30     > results/${tool}_warm.jsonl
  python3 harness.py $tool flow 10     > results/${tool}_flow.jsonl
  python3 harness.py $tool parallel 5  > results/${tool}_parallel.jsonl
  python3 harness.py $tool traps 5     > results/${tool}_traps.jsonl
  python3 harness.py $tool crash 5     > results/${tool}_crash.jsonl
  python3 harness.py $tool wedge 3     > results/${tool}_wedge.jsonl
done
```

The later measurements use three more scripts with the same layout:

```bash
python3 decomp.py floors && python3 decomp.py pw default && python3 decomp.py pw 0 && python3 decomp.py ab   # §4.8
for arm in pw-default pw-settle0 ab-observe; do python3 fresh.py $arm 10; done                              # §4.9
python3 frames.py pw && python3 frames.py ab                                                               # §4.10
python3 classify.py                                                                                        # §6, after downloading the issue lists
```

The harness sets `AGENT_BROWSER_NAMESPACE=snapbench` and points both tools at the system Edge. Edit `EDGE` and the `--browser=msedge` argument to use another browser. The `crash` and `wedge` phases kill the processes they orphan.

<details>
<summary>Fixture pages</summary>

`fixture/signup.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Create account — Bench</title></head><body>
<main><h1>Create account</h1>
<form id="f" aria-label="Sign up" novalidate>
<label>Email <input id="email" type="email" required></label>
<label>Password <input id="pw" type="password" required></label>
<label><input id="terms" type="checkbox"> I accept the terms</label>
<button id="go" type="submit">Create account</button>
<div id="err" role="alert"></div></form>
<a href="/spa.html">Privacy policy</a></main>
<script>
document.getElementById('f').addEventListener('submit',e=>{e.preventDefault();
const em=document.getElementById('email').value;
if(!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(em)){document.getElementById('err').textContent='Enter a valid email address';return;}
if(!document.getElementById('terms').checked){document.getElementById('err').textContent='Accept the terms';return;}
document.querySelector('main').innerHTML='<h1>Welcome, '+em.split('@')[0]+'!</h1><button id="again">Start over</button>';});
</script></body></html>
```

`fixture/traps.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Traps — Bench</title>
<style>#banner{position:fixed;left:0;right:0;top:0;height:260px;background:#222;color:#fff;z-index:10}#covered{margin-top:40px}</style></head><body>
<div id="banner" role="dialog" aria-label="Cookie preferences">We use cookies <button id="accept" onclick="this.parentNode.remove()">Accept all</button></div>
<button id="covered" onclick="document.getElementById('log').textContent+='covered-clicked;'">Delete</button>
<button id="disabled" disabled onclick="document.getElementById('log').textContent+='disabled-clicked;'">Disabled action</button>
<button id="noop">No-op button</button>
<button id="swap" onclick="var o=document.getElementById('victim');var n=document.createElement('button');n.id='victim';n.textContent='Pay now';n.onclick=function(){document.getElementById('log').textContent+='NEW-victim-clicked;'};o.replaceWith(n);document.getElementById('log').textContent+='swapped;'">Re-render</button>
<button id="victim" onclick="document.getElementById('log').textContent+='OLD-victim-clicked;'">Pay now</button>
<button id="alert" onclick="alert('hello');document.getElementById('log').textContent+='alert-done;'">Show alert</button>
<button id="wedge" onclick="setTimeout(function(){for(;;){}},50)">Wedge page</button>
<button id="late-btn" onclick="setTimeout(function(){var b=document.createElement('button');b.id='late';b.textContent='Late arrival';document.body.appendChild(b)},800)">Add late element</button>
<section aria-label="Order A" id="orderA"><h2>Order A — $10</h2><button id="confirmA" onclick="document.getElementById('log').textContent+='A-confirmed;'">Confirm</button></section>
<button id="swap2" onclick="document.getElementById('orderA').remove();var s=document.createElement('section');s.setAttribute('aria-label','Order B');s.id='orderB';s.innerHTML='<h2>Order B — $9,999</h2>';var b=document.createElement('button');b.textContent='Confirm';b.onclick=function(){document.getElementById('log').textContent+='B-confirmed;'};s.appendChild(b);document.body.insertBefore(s,document.getElementById('log'));document.getElementById('log').textContent+='swapped2;'">Next order</button>
<p id="log" aria-label="log"></p>
</body></html>
```

`fixture/spa.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>SPA — Bench</title></head><body>
<nav><button id="route" onclick="history.pushState({},'','/spa.html?view=2');document.getElementById('view').textContent='View 2'">Go to view 2</button>
<button id="keep" onclick="document.getElementById('log').textContent+='keep-clicked;'">Stable button</button></nav>
<h1 id="view">View 1</h1><a id="home" href="/signup.html">Back to signup</a><p id="log"></p></body></html>
```

`fixture/big.html` is generated:

```python
rows = ''.join(
    f'<tr><td>{i}</td><td><a href="/item/{i}">Item {i} — Widget model {i*7%97}</a></td><td>${i*3.17:.2f}</td>'
    f'<td><button aria-label="Add item {i} to cart">Add</button></td><td><div><div><span>In stock: {i%13}</span></div></div></td></tr>'
    for i in range(1, 301))
open('big.html', 'w').write(
    '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Catalog — Bench</title></head><body>'
    '<header><nav><a href="/signup.html">Sign up</a> <a href="/spa.html">SPA</a></nav><input type="search" aria-label="Search catalog"></header>'
    '<main><h1>Catalog</h1><table><thead><tr><th>#</th><th>Name</th><th>Price</th><th>Cart</th><th>Stock</th></tr></thead>'
    f'<tbody>{rows}</tbody></table></main><footer><a href="/terms">Terms</a></footer></body></html>')
```

</details>

<details>
<summary>Fixture server (<code>bench/server.py</code>)</summary>

```python
import http.server, socketserver, sys, time, os, functools
ROOT = sys.argv[1]; PORT = int(sys.argv[2])
class H(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        if self.path.startswith('/slow'):
            ms = int(self.path.split('ms=')[1]) if 'ms=' in self.path else 5000
            time.sleep(ms/1000)
            body = b'<!doctype html><title>Slow</title><h1>Slow page</h1>'
            self.send_response(200); self.send_header('Content-Type','text/html'); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body); return
        return super().do_GET()
class S(socketserver.ThreadingMixIn, http.server.HTTPServer): daemon_threads = True
S(('127.0.0.1', PORT), functools.partial(H, directory=ROOT)).serve_forever()
```

</details>

<details>
<summary>Harness (<code>bench/harness.py</code>)</summary>

```python
#!/usr/bin/env python3
"""Black-box comparison harness: agent-browser vs playwright-cli against a loopback fixture.
Usage: harness.py <tool:ab|pw> <phase> [n]   Results: JSON lines on stdout, raw outputs under out/<tool>/"""
import json, os, re, subprocess, sys, time, signal, statistics, concurrent.futures as cf
S = os.environ['BENCH_ROOT']; U = os.environ.get('BENCH_URL', 'http://127.0.0.1:47831')
EDGE = '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge'
BIN = {'ab': f'{S}/tools/node_modules/.bin/agent-browser', 'pw': f'{S}/tools/node_modules/.bin/playwright-cli'}
TOOL = sys.argv[1]; PHASE = sys.argv[2]; N = int(sys.argv[3]) if len(sys.argv) > 3 else 5
ENV = dict(os.environ, AGENT_BROWSER_NAMESPACE='snapbench', AGENT_BROWSER_EXECUTABLE_PATH=EDGE)
CWD = f'{S}/bench/run-{TOOL}'; os.makedirs(CWD, exist_ok=True)
OUT = f'{S}/bench/out/{TOOL}'; os.makedirs(OUT, exist_ok=True)
CAP = 60  # harness-side wall clock cap per command (seconds); exceeding it is recorded as a hang

def argv(sess, cmd, *a):
    if TOOL == 'ab':
        m = {'open': ['open', *a], 'goto': ['open', *a], 'snapshot': ['snapshot'], 'snapshot_i': ['snapshot', '-i'],
             'click': ['click', '@' + a[0]] if cmd == 'click' else None, 'fill': ['fill', '@' + a[0], a[1]] if cmd == 'fill' else None,
             'check': ['check', '@' + a[0]] if cmd == 'check' else None, 'eval': ['eval', a[0]] if cmd == 'eval' else None, 'close': ['close']}[cmd]
        return [BIN['ab'], '--session', sess, *m]
    m = {'open': ['open', *a, '--browser=msedge'], 'goto': ['goto', *a], 'snapshot': ['snapshot'], 'snapshot_i': ['snapshot'],
         'click': ['click', a[0]] if cmd == 'click' else None, 'fill': ['fill', a[0], a[1]] if cmd == 'fill' else None,
         'check': ['check', a[0]] if cmd == 'check' else None, 'eval': ['eval', '() => (' + a[0] + ')'] if cmd == 'eval' else None, 'close': ['close']}[cmd]
    return [BIN['pw'], '-s=' + sess, *m]

def run(sess, cmd, *a, cap=CAP):
    t = time.perf_counter()
    p = subprocess.Popen(argv(sess, cmd, *a), cwd=CWD, env=ENV, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        o, e = p.communicate(timeout=cap); hung = False
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL); o, e = p.communicate(); hung = True
    ms = (time.perf_counter() - t) * 1000
    return {'cmd': cmd, 'ms': round(ms, 1), 'exit': p.returncode, 'hung': hung, 'out': o.decode('utf-8', 'replace'), 'err': e.decode('utf-8', 'replace')}

def ref(snap, role, name):
    m = re.search(r'%s "%s"[^\n]*?ref=([A-Za-z0-9]+)' % (role, re.escape(name)), snap)
    return m.group(1) if m else None

def ps():
    o = subprocess.run(['ps', '-axo', 'pid=,ppid=,rss=,command='], capture_output=True, text=True).stdout
    rows = {}
    for l in o.splitlines():
        f = l.split(None, 3)
        if len(f) == 4: rows[int(f[0])] = (int(f[1]), int(f[2]), f[3])
    return rows

def find_daemon(sess, before):
    """daemon = new long-lived process of the tool that appeared since `before` (ab daemon argv has no session name)."""
    now = ps()
    if TOOL == 'pw':
        for pid, (pp, rss, c) in now.items():
            if 'cliDaemon.js ' + sess in c: return pid
        return None
    c = [pid for pid, (pp, rss, cm) in now.items() if pid not in before and 'agent-browser-darwin-arm64' in cm and pp == 1]
    return c[0] if c else None

def tree(root):
    rows = ps(); kids = {}
    for pid, (pp, rss, c) in rows.items(): kids.setdefault(pp, []).append(pid)
    out, st = [], [root]
    while st:
        x = st.pop()
        if x in rows: out.append(x); st += kids.get(x, [])
    return out, rows

def alive(pids):
    rows = ps(); return [p for p in pids if p in rows and '<defunct>' not in rows[p][2]]

def emit(**k): print(json.dumps(k), flush=True)
def save(name, text): open(f'{OUT}/{name}.txt', 'w').write(text)
def log_text(sess): return run(sess, 'eval', "document.getElementById('log').textContent")['out']
def kill(pids):
    for p in pids:
        try: os.kill(p, signal.SIGKILL)
        except OSError: pass

def phase_cold():
    for i in range(N):
        s = f'{TOOL}cold{i}'; before = ps()
        o = run(s, 'open', U + '/signup.html'); time.sleep(1.0)
        d = find_daemon(s, before); pids, rows = tree(d) if d else ([], {})
        drss = rows[d][1] if d else None; brss = sum(rows[p][1] for p in pids if p != d)
        c = run(s, 'close'); time.sleep(2.0); left = alive(pids)
        emit(phase='cold', i=i, open_ms=o['ms'], open_exit=o['exit'], close_ms=c['ms'], close_exit=c['exit'], daemon_rss_kb=drss,
             browser_tree_rss_kb=brss, browser_procs=len(pids) - 1, survivors_after_close=len(left)); kill(left)
        if i == 0: save('open', o['out'] + o['err']); save('close', c['out'] + c['err'])

def phase_warm():
    s = f'{TOOL}warm'; run(s, 'open', U + '/signup.html'); snap = run(s, 'snapshot')['out']
    email = ref(snap, 'textbox', 'Email'); save('snapshot_signup', snap); save('snapshot_i_signup', run(s, 'snapshot_i')['out'])
    run(s, 'goto', U + '/traps.html'); t = run(s, 'snapshot')['out']; acc = ref(t, 'button', 'Accept all'); run(s, 'click', acc)
    t = run(s, 'snapshot')['out']; noop = ref(t, 'button', 'No-op button'); save('snapshot_traps', t)
    res = {}
    def bench(label, *a):
        for _ in range(3): run(s, *a)
        xs = [];  bad = 0
        for _ in range(N):
            r = run(s, *a); xs.append(r['ms']); bad += (r['exit'] != 0 or r['hung'])
        if label not in ('snapshot_big',): save('warm_' + label, r['out'] + r['err'])
        xs.sort(); emit(phase='warm', op=label, n=N, p50=round(statistics.median(xs), 1), p95=round(xs[int(0.95 * (N - 1))], 1), min=xs[0], max=xs[-1], failures=bad)
    bench('eval', 'eval', '1+1'); bench('click', 'click', noop); bench('snapshot_traps', 'snapshot')
    run(s, 'goto', U + '/signup.html'); snap = run(s, 'snapshot')['out']; email = ref(snap, 'textbox', 'Email')
    bench('fill', 'fill', email, 'ada@example.com'); bench('snapshot_signup', 'snapshot'); bench('snapshot_i_signup', 'snapshot_i')
    run(s, 'goto', U + '/big.html'); save('snapshot_big', run(s, 'snapshot')['out']); save('snapshot_i_big', run(s, 'snapshot_i')['out'])
    bench('snapshot_big', 'snapshot'); bench('snapshot_i_big', 'snapshot_i'); run(s, 'close')

def flow(s, record=None):
    """7-command happy path; returns (ok, total_ms, total_stdout_bytes)"""
    steps = []; ok = False
    def st(*a):
        r = run(s, *a); steps.append(r); return r
    st('open', U + '/signup.html'); snap = st('snapshot')['out']
    e, p, t, b = ref(snap, 'textbox', 'Email'), ref(snap, 'textbox', 'Password'), ref(snap, 'checkbox', 'I accept the terms'), ref(snap, 'button', 'Create account')
    if all([e, p, t, b]):
        st('fill', e, 'ada@example.com'); st('fill', p, 'hunter2hunter2'); st('check', t); st('click', b)
        ok = 'Welcome, ada' in st('snapshot')['out']
    c = run(s, 'close')
    if record: save(record, '\n'.join(f"$ {x['cmd']}\n{x['out']}{x['err']}" for x in steps))
    return ok and all(x['exit'] == 0 and not x['hung'] for x in steps), round(sum(x['ms'] for x in steps), 1), sum(len(x['out'].encode()) for x in steps), any(x['hung'] for x in steps + [c])

def phase_flow():
    for i in range(N):
        ok, ms, by, hung = flow(f'{TOOL}flow{i}', 'flow' if i == 0 else None); emit(phase='flow', i=i, ok=ok, total_ms=ms, stdout_bytes=by, hung=hung)

def phase_parallel():
    for rnd in range(N):
        t = time.perf_counter()
        with cf.ThreadPoolExecutor(4) as ex: rs = list(ex.map(lambda k: flow(f'{TOOL}par{rnd}x{k}'), range(4)))
        emit(phase='parallel', round=rnd, ok=sum(r[0] for r in rs), of=4, hung=sum(r[3] for r in rs), wall_ms=round((time.perf_counter() - t) * 1000))

def fresh(s, page, accept=True):
    run(s, 'goto', U + page); t = run(s, 'snapshot')['out']
    if accept and ref(t, 'button', 'Accept all'):
        run(s, 'click', ref(t, 'button', 'Accept all')); t = run(s, 'snapshot')['out']
    return t

def phase_traps():
    s = f'{TOOL}traps'; run(s, 'open', U + '/traps.html')
    for i in range(N):
        # 1 occluded click (banner present)
        t = fresh(s, '/traps.html', accept=False); r = run(s, 'click', ref(t, 'button', 'Delete')); lg = log_text(s)
        emit(phase='traps', case='occluded', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], handler_ran='covered-clicked' in lg, msg=(r['out'] + r['err']).strip()[:300])
        # 2 disabled
        t = fresh(s, '/traps.html'); r = run(s, 'click', ref(t, 'button', 'Disabled action')); lg = log_text(s)
        emit(phase='traps', case='disabled', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], handler_ran='disabled-clicked' in lg, msg=(r['out'] + r['err']).strip()[:300])
        # 3 no-op
        r = run(s, 'click', ref(t, 'button', 'No-op button'))
        emit(phase='traps', case='noop', i=i, exit=r['exit'], ms=r['ms'], msg=(r['out'] + r['err']).strip()[:300])
        # 4 stale ref: same role+name re-rendered in place
        t = fresh(s, '/traps.html'); v = ref(t, 'button', 'Pay now'); run(s, 'click', ref(t, 'button', 'Re-render')); r = run(s, 'click', v); lg = log_text(s)
        emit(phase='traps', case='stale_rerender_same', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], new_node_clicked='NEW-victim-clicked' in lg, msg=(r['out'] + r['err']).strip()[:300])
        # 5 stale ref: node removed; a different entity with the same role+name appears (Order A -> Order B)
        t = fresh(s, '/traps.html'); v = ref(t, 'button', 'Confirm'); run(s, 'click', ref(t, 'button', 'Next order')); r = run(s, 'click', v); lg = log_text(s)
        emit(phase='traps', case='stale_different_entity', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], wrong_entity_clicked='B-confirmed' in lg, msg=(r['out'] + r['err']).strip()[:300])
        # 6 stale ref after cross-document navigation
        t = fresh(s, '/spa.html'); v = ref(t, 'button', 'Stable button'); run(s, 'goto', U + '/signup.html')
        run(s, 'eval', "(document.addEventListener('click',function(e){window.__c=e.target.outerHTML.slice(0,60)},true),1)")
        r = run(s, 'click', v); c = run(s, 'eval', "window.__c||'none'")['out'].strip()
        emit(phase='traps', case='stale_after_nav', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], clicked_on_new_page=c[:120], msg=(r['out'] + r['err']).strip()[:300])
        # 7 pushState keeps refs
        t = fresh(s, '/spa.html'); v = ref(t, 'button', 'Stable button'); run(s, 'click', ref(t, 'button', 'Go to view 2')); r = run(s, 'click', v)
        lg = run(s, 'eval', "document.getElementById('log').textContent")['out']
        emit(phase='traps', case='pushstate_keeps_ref', i=i, exit=r['exit'], ms=r['ms'], ref_still_works='keep-clicked' in lg)
        # 8 alert dialog
        t = fresh(s, '/traps.html'); r = run(s, 'click', ref(t, 'button', 'Show alert')); f = run(s, 'eval', '1+1'); f2 = run(s, 'snapshot')
        emit(phase='traps', case='alert', i=i, exit=r['exit'], ms=r['ms'], hung=r['hung'], followup_eval_exit=f['exit'], followup_eval_ms=f['ms'], followup_snapshot_exit=f2['exit'], followup_snapshot_ms=f2['ms'], msg=(r['out'] + r['err']).strip()[:300], follow_msg=(f['out'] + f['err']).strip()[:200])
        if TOOL == 'pw' and f['exit'] != 0 or 'dialog' in (f['out'] + f['err']).lower():
            subprocess.run([BIN['pw'], '-s=' + s, 'dialog-accept'], cwd=CWD, env=ENV, capture_output=True, timeout=30)
    run(s, 'close')

def phase_wedge():
    for i in range(N):
        s = f'{TOOL}wedge{i}'; before = ps(); run(s, 'open', U + '/traps.html'); d = find_daemon(s, before)
        t = fresh(s, '/traps.html'); pids, _ = tree(d) if d else ([], {})
        c = run(s, 'click', ref(t, 'button', 'Wedge page')); time.sleep(0.5)
        r = run(s, 'snapshot', cap=90); r2 = run(s, 'eval', '1+1', cap=90); cl = run(s, 'close', cap=90); time.sleep(2); left = alive(pids)
        emit(phase='wedge', i=i, click_exit=c['exit'], snapshot_exit=r['exit'], snapshot_ms=r['ms'], snapshot_hung_past_90s=r['hung'], eval_exit=r2['exit'], eval_ms=r2['ms'], eval_hung_past_90s=r2['hung'],
             close_exit=cl['exit'], close_ms=cl['ms'], close_hung=cl['hung'], survivors_after_close=len(left), msg=(r['out'] + r['err']).strip()[:300]); kill(left)

def phase_crash():
    for i in range(N):
        s = f'{TOOL}crash{i}'; before = ps(); run(s, 'open', U + '/signup.html'); time.sleep(0.5); d = find_daemon(s, before)
        pids, _ = tree(d) if d else ([], {}); browser = [p for p in pids if p != d]
        if d: os.kill(d, signal.SIGKILL)
        time.sleep(3); left3 = alive(browser); time.sleep(7); left10 = alive(browser)
        r = run(s, 'open', U + '/signup.html'); ok = r['exit'] == 0; left_after_reopen = alive(browser); c = run(s, 'close'); time.sleep(2)
        emit(phase='crash', i=i, daemon_found=bool(d), browser_procs=len(browser), survivors_3s=len(left3), survivors_10s=len(left10), reopen_exit=r['exit'], reopen_ms=r['ms'],
             old_browser_survivors_after_reopen=len(left_after_reopen), survivors_after_final_close=len(alive(browser)), msg=(r['out'] + r['err']).strip()[:200]); kill(alive(browser))

globals()['phase_' + PHASE]()
```

</details>

<details>
<summary>Additional fixture pages for §4.9 and §4.10</summary>

`fixture/fresh.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Freshness — Bench</title></head><body>
<button onclick="setTimeout(function(){document.getElementById('out').textContent='UPDATED'},200)">Timer 200</button>
<button onclick="setTimeout(function(){document.getElementById('out').textContent='UPDATED'},800)">Timer 800</button>
<button onclick="fetch('/slow?ms=200').then(function(){document.getElementById('out').textContent='UPDATED'})">Fetch 200</button>
<button onclick="fetch('/slow?ms=800').then(function(){document.getElementById('out').textContent='UPDATED'})">Fetch 800</button>
<p id="out">idle</p></body></html>
```

`fixture/frames.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Frames — Bench</title></head><body>
<h1>Frames and shadow DOM</h1>
<div id="open-host"></div><div id="closed-host"></div>
<iframe title="Level one" src="/inner.html" width="400" height="200"></iframe>
<iframe title="Other origin" src="http://localhost:47831/xo.html" width="400" height="80"></iframe>
<script>
var o=document.getElementById('open-host').attachShadow({mode:'open'});o.innerHTML='<button onclick="this.textContent+=\' clicked\'">Open shadow button</button>';
var c=document.getElementById('closed-host').attachShadow({mode:'closed'});c.innerHTML='<button onclick="this.textContent+=\' clicked\'">Closed shadow button</button>';
</script></body></html>
```

`fixture/inner.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Level 1</title></head><body><button onclick="this.textContent+=' clicked'">Inner button</button><iframe title="Level two" src="/inner2.html" width="300" height="80"></iframe></body></html>
```

`fixture/inner2.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Level 2</title></head><body><button onclick="this.textContent+=' clicked'">Nested button</button></body></html>
```

`fixture/xo.html`

```html
<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Cross origin</title></head><body><button onclick="this.textContent+=' clicked'">Cross-origin button</button></body></html>
```

</details>

<details>
<summary>Latency decomposition (<code>bench/decomp.py</code>)</summary>

```python
#!/usr/bin/env python3
"""Latency decomposition: process/runtime start, daemon round trip, settle wait.
Usage: decomp.py floors | pw <settle_ms|default> | ab"""
import glob, json, os, re, socket, statistics, subprocess, sys, time
S = os.environ['BENCH_ROOT']; U = 'http://127.0.0.1:47831'; N = 30
EDGE = '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge'
AB = f'{S}/tools/node_modules/.bin/agent-browser'; PW = f'{S}/tools/node_modules/.bin/playwright-cli'
NODE = subprocess.run(['which', 'node'], capture_output=True, text=True).stdout.strip()
CWD = f'{S}/bench/run-decomp'; os.makedirs(CWD, exist_ok=True)
def t(argv, env=None):
    a = time.perf_counter(); p = subprocess.run(argv, cwd=CWD, env=env, stdin=subprocess.DEVNULL, capture_output=True); return (time.perf_counter() - a) * 1000, p
def stat(label, xs, **k):
    xs = sorted(xs); print(json.dumps(dict(label=label, n=len(xs), p50=round(statistics.median(xs), 1), p95=round(xs[int(.95 * (len(xs) - 1))], 1), min=round(xs[0], 1), max=round(xs[-1], 1), **k)), flush=True)
def bench(label, argv, env=None):
    for _ in range(3): t(argv, env)
    stat(label, [t(argv, env)[0] for _ in range(N)])
def ref(snap, role, name):
    m = re.search(r'%s "%s"[^\n]*?ref=([A-Za-z0-9]+)' % (role, re.escape(name)), snap); return m.group(1)
mode = sys.argv[1]
if mode == 'floors':
    bench('spawn /usr/bin/true', ['/usr/bin/true']); bench('agent-browser --version', [AB, '--version'])
    bench('node -e 0', [NODE, '-e', '0']); bench('playwright-cli --version', [PW, '--version'])
elif mode == 'pw':
    settle = sys.argv[2]; s = 'decomp' + settle; env = dict(os.environ)
    if settle != 'default': env['PLAYWRIGHT_MCP_TIMEOUT_SETTLE'] = settle
    cli = lambda *a: [PW, '-s=' + s, *a]
    t(cli('open', U + '/traps.html', '--browser=msedge'), env); snap = t(cli('snapshot'), env)[1].stdout.decode()
    t(cli('click', ref(snap, 'button', 'Accept all')), env); snap = t(cli('snapshot'), env)[1].stdout.decode(); noop = ref(snap, 'button', 'No-op button')
    sess = [f for f in glob.glob(os.path.expanduser('~/Library/Caches/ms-playwright/daemon/*/%s.session' % s))][0]; sock_path = json.load(open(sess))['socketPath']
    def direct(args):
        a = time.perf_counter(); c = socket.socket(socket.AF_UNIX); c.connect(sock_path)
        c.sendall((json.dumps({'id': 1, 'method': 'run', 'params': {'args': {'_': args}, 'cwd': CWD}}) + '\n').encode()); buf = b''
        while not buf.endswith(b'\n'):
            d = c.recv(65536)
            if not d: break
            buf += d
        c.close(); return (time.perf_counter() - a) * 1000, buf
    ok = direct(['eval', '() => (1+1)'])[1][:160]
    for label, args in (('snapshot', ['snapshot']), ('eval', ['eval', '() => (1+1)']), ('click', ['click', noop])):
        bench(f'pw settle={settle} CLI {label}', cli(*args), env)
        for _ in range(3): direct(args)
        stat(f'pw settle={settle} daemon-direct {label}', [direct(args)[0] for _ in range(N)])
    print(json.dumps({'direct_sample': ok.decode('utf-8', 'replace')})); t(cli('close'), env)
elif mode == 'ab':
    env = dict(os.environ, AGENT_BROWSER_NAMESPACE='snapbench', AGENT_BROWSER_EXECUTABLE_PATH=EDGE); cli = lambda *a: [AB, '--session', 'decomp', *a]
    t(cli('open', U + '/traps.html'), env); t(cli('click', '#accept'), env); snap = t(cli('snapshot'), env)[1].stdout.decode(); noop = '@' + ref(snap, 'button', 'No-op button')
    for label, args in (('snapshot', ['snapshot']), ('eval', ['eval', '1+1']), ('click', ['click', noop]), ('hover', ['hover', noop]), ('focus', ['focus', noop]), ('get text', ['get', 'text', noop]), ('is visible', ['is', 'visible', noop])):
        bench(f'ab CLI {label}', cli(*args), env)
    t(cli('close'), env)
```

</details>

<details>
<summary>Freshness test (<code>bench/fresh.py</code>)</summary>

```python
#!/usr/bin/env python3
"""Post-action freshness: does the action's own reply, and the very next command, see an update the click triggered?
Usage: fresh.py <arm: pw-default|pw-settle0|ab-observe> [n]"""
import json, os, re, subprocess, sys, time
S = os.environ['BENCH_ROOT']; U = 'http://127.0.0.1:47831'; ARM = sys.argv[1]; N = int(sys.argv[2]) if len(sys.argv) > 2 else 10
EDGE = '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge'
AB = f'{S}/tools/node_modules/.bin/agent-browser'; PW = f'{S}/tools/node_modules/.bin/playwright-cli'
CWD = f'{S}/bench/run-fresh'; os.makedirs(CWD, exist_ok=True); env = dict(os.environ, AGENT_BROWSER_NAMESPACE='snapbench', AGENT_BROWSER_EXECUTABLE_PATH=EDGE)
if ARM == 'pw-settle0': env['PLAYWRIGHT_MCP_TIMEOUT_SETTLE'] = '0'
s = 'fresh' + ARM.replace('-', '')
def run(*a):
    argv = [AB, '--session', s, *a] if ARM.startswith('ab') else [PW, '-s=' + s, *a]
    t = time.perf_counter(); p = subprocess.run(argv, cwd=CWD, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60); return (time.perf_counter() - t) * 1000, p.stdout + p.stderr
def ref(snap, name): return re.search(r'button "%s"[^\n]*?ref=([A-Za-z0-9]+)' % name, snap).group(1)
run('open', U + '/fresh.html', *([] if ARM.startswith('ab') else ['--browser=msedge']))
for case in ('Timer 200', 'Timer 800', 'Fetch 200', 'Fetch 800'):
    ms, in_reply, in_next = [], 0, 0
    for _ in range(N):
        run('open' if ARM.startswith('ab') else 'goto', U + '/fresh.html')
        snap = run('snapshot', '--delta')[1] if ARM.startswith('ab') else run('snapshot')[1]
        r = ref(snap, case)
        t, out = run('click', '@' + r, '--observe') if ARM.startswith('ab') else run('click', r)
        nxt = run('eval', "document.getElementById('out').textContent")[1] if ARM.startswith('ab') else run('eval', "() => document.getElementById('out').textContent")[1]
        ms.append(t); in_reply += 'UPDATED' in out; in_next += 'UPDATED' in nxt
    ms.sort(); print(json.dumps({'arm': ARM, 'case': case, 'n': N, 'click_p50_ms': round(ms[len(ms) // 2], 1), 'update_in_action_reply': in_reply, 'update_seen_by_next_command': in_next}), flush=True)
run('close')
```

</details>

<details>
<summary>Frames and error shapes (<code>bench/frames.py</code>)</summary>

```python
#!/usr/bin/env python3
"""Nested iframe / shadow DOM targeting and error-shape probe. Usage: frames.py <ab|pw>"""
import json, os, re, subprocess, sys
S = os.environ['BENCH_ROOT']; U = 'http://127.0.0.1:47831'; T = sys.argv[1]
EDGE = '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge'
BIN = f'{S}/tools/node_modules/.bin/' + ('agent-browser' if T == 'ab' else 'playwright-cli')
CWD = f'{S}/bench/run-frames'; os.makedirs(CWD, exist_ok=True); env = dict(os.environ, AGENT_BROWSER_NAMESPACE='snapbench', AGENT_BROWSER_EXECUTABLE_PATH=EDGE)
def run(*a, js=False):
    pre = ['--session', 'frames'] if T == 'ab' else ['-s=frames']
    p = subprocess.run([BIN, *pre, *(['--json'] if js else []), *a], cwd=CWD, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=90); return p.returncode, p.stdout + p.stderr
run('open', U + '/frames.html', *([] if T == 'ab' else ['--browser=msedge'])); rc, snap = run('snapshot'); open(f'{S}/bench/out/{T}_frames_snapshot.txt', 'w').write(snap)
for name in ('Open shadow button', 'Closed shadow button', 'Inner button', 'Nested button', 'Cross-origin button'):
    m = re.search(r'button "%s"[^\n]*?ref=([A-Za-z0-9]+)' % name, snap)
    if not m: print(json.dumps({'tool': T, 'target': name, 'in_snapshot': False})); continue
    r = m.group(1); rc, out = run('click', ('@' if T == 'ab' else '') + r); _, s2 = run('snapshot')
    print(json.dumps({'tool': T, 'target': name, 'in_snapshot': True, 'ref': r, 'click_exit': rc, 'click_took_effect': (name + ' clicked') in s2}))
probes = {'unknown ref': ['click', '@e99999' if T == 'ab' else 'e99999'], 'navigation to closed port': ['open' if T == 'ab' else 'goto', 'http://127.0.0.1:9/'], 'unknown command': ['frobnicate'], 'bad flag': ['snapshot', '--nope']}
for label, a in probes.items():
    rc, out = run(*a, js=True)
    try: j = json.loads(out.strip().splitlines()[-1] if out.strip().startswith('{') is False else out); shape = {k: (v if isinstance(v, (bool, int)) or (isinstance(v, str) and len(v) < 90) else type(v).__name__) for k, v in j.items()}
    except Exception: shape = 'not JSON: ' + out.strip()[:160]
    print(json.dumps({'tool': T, 'probe': label, 'exit': rc, 'json': shape}))
run('close')
```

</details>

<details>
<summary>Issue classification rules (<code>issues/classify.py</code>)</summary>

```python
import json, re, collections, sys
CATS = [  # first match wins; order = specificity
 ('lifecycle: hang, orphan, daemon, close', r'hang|hung|stuck|wedg|orphan|zombie|leak|never (exit|return)|indefinite|forever|daemon|\bkill|does not exit|not cleaned|left (behind|running)|stale (session|socket|daemon|lock|pid|process)|deadline|EAGAIN|os error (35|11|10060)|close(-all)?\b.*(leav|fail|hang)|session.*(dead|brick|unrecover)|lock'),
 ('skills, docs, config', r'skill|\bdoc(s|umentation)?\b|readme|typo|help\b'),
 ('install and distribution', r'install|npm\b|npx|pnpm|yarn|\bbun\b|postinstall|binary|brew|homebrew|cargo|crates\.io|sign(ed|ing)|gatekeeper|defender|quarantin|musl|glibc|alpine|\barm64\b|aarch64|node(\.js)? (version|2\d)|upgrade|\bversion mismatch|docker|nix'),
 ('launch, attach, profile', r'launch|attach|--cdp|\bcdp\b|connect|auto-connect|profile|extension|executable|sandbox|headed|headless|remote.debugging|port\b|chrome (for testing|channel)|\bedge\b|brave|firefox|webkit|safari|lightpanda|provider|browserbase|kernel|proxy'),
 ('snapshot and refs', r'snapshot|\bref(s)?\b|aria|accessib|a11y|iframe|frame\b|shadow|stale ref'),
 ('actions and input', r'click|fill|type\b|press|keyboard|select|upload|drag|drop|scroll|hover|dialog|download|focus|mouse|check(box)?|wait\b|navigat|goto|open\b|back\b|reload|tab\b|tabs\b|popup'),
 ('state, auth, cookies', r'cookie|storage|state\b|auth|login|credential|password|vault|persist|session (name|restore)|restore'),
 ('output, tokens, exit codes', r'token|output|json\b|--json|verbose|truncat|format|exit code|stdout|stderr|context (size|window)|log\b|message\b|error message'),
 ('performance and memory', r'slow|latency|performance|startup|memory|\bcpu\b|rss|fast|speed'),
 ('capture: screenshot, pdf, video, trace', r'screenshot|pdf|video|record|trace|screencast|annotat'),
 ('network and console', r'network|request|route|mock|har\b|console|header'),
 ('config', r'config|example'),
 ('mcp, dashboard, integrations', r'mcp|dashboard|stream|plugin|webmcp|slack|electron|ios\b|eval|chat'),
]
def cat(t):
    for name, rx in CATS:
        if re.search(rx, t, re.I): return name
    return 'other'
def load(f, flt=lambda r: True): return [r for r in (json.loads(l) for l in open(f)) if flt(r)]
sets = {
 'playwright-cli repo (2026)': load('pwcli.jsonl', lambda r: r['c'] >= '2026-01-01'),
 'playwright repo, CLI in title (2026)': load('pwmain.jsonl', lambda r: r['c'] >= '2026-01-01' and re.search(r'playwright-cli|\[cli\]|\bcli\b', r['t'], re.I)),
 'agent-browser (2026)': load('ab.jsonl'),
}
out = {}
for name, rows in sets.items():
    c = collections.Counter(cat(r['t']) for r in rows); win = sum(bool(re.search(r'windows|win32|powershell|\bwsl', r['t'], re.I)) for r in rows)
    feat = sum(bool(re.search(r'^(feat|feature|\[feature\]|request|proposal|add |support )|feature request', r['t'], re.I)) or 'feature' in r['l'] for r in rows)
    print(f'\n## {name}: n={len(rows)} open={sum(r["s"]=="open" for r in rows)} not_planned={sum(r["r"]=="not_planned" for r in rows)} windows_in_title={win} feature_requests~{feat}')
    for k, v in c.most_common(): print(f'  {v:4d} {100*v/len(rows):5.1f}%  {k}  (open {sum(1 for r in rows if cat(r["t"])==k and r["s"]=="open")})')
    out[name] = rows
if len(sys.argv) > 1:
    name, k = sys.argv[1], sys.argv[2]
    rows = [r for r in out[[n for n in out if n.startswith(name)][0]] if cat(r['t']).startswith(k)]
    for r in sorted(rows, key=lambda r: -(r['cm'] + 3 * r['up']))[:int(sys.argv[3]) if len(sys.argv) > 3 else 25]:
        print(f"#{r['n']} [{r['s']}/{r['r']}] {r['c']} c={r['cm']} +{r['up']} {r['t'][:150]}")
```

</details>
