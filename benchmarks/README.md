# Browser CLI benchmark

A tool-neutral benchmark of browser CLIs for coding agents. It drives each tool through the same scripted scenarios against offline fixtures, judges every trial against independent evidence, and writes raw results. [PLAN.md §6](../PLAN.md#6-benchmark-and-metric-definitions) defines the metrics, verdicts, and fairness rules, and [PLAN.md §7](../PLAN.md#7-gates) defines the gates that read them.

The benchmark is development tooling. Nothing here is linked into `snap-cli`, and Snap CLI's built-in commands need no Node.js or Python.

## What it measures

| Arm | Role | Configuration |
|---|---|---|
| `playwright-cli/default` | Primary | `@playwright/cli` with its defaults |
| `playwright-cli/settle0` | Primary | `PLAYWRIGHT_MCP_TIMEOUT_SETTLE=0` |
| `agent-browser/default` | Primary | `agent-browser` with its defaults |
| `agent-browser/observe` | Reference | `--observe` on every action. Reported, never ranked. |

Versions are pinned in [`competitors/package.json`](competitors/package.json) and its lockfile. Every arm drives the same browser executable.

## Set up

You need Rust, Node.js 22 or newer with npm, and a Chromium-family browser.

```bash
npm ci --prefix benchmarks/competitors
```

This installs the pinned tools under `benchmarks/competitors/node_modules/`, which Git ignores. It downloads no browser.

## Run

`cargo xtask` is an alias defined in [`.cargo/config.toml`](../.cargo/config.toml).

```bash
# A quick check with small samples, about ten minutes
cargo xtask bench --browser "/path/to/chrome"

# Every scenario, including the slow lifecycle cases
cargo xtask bench --browser "/path/to/chrome" --scenarios all

# A gate run: every scenario at the sample sizes gate G0 needs. This takes many hours.
cargo xtask bench --browser "/path/to/chrome" --profile g0

# Rebuild the tables from a run, and check whether it may count for the gate
cargo xtask bench-report target/bench/<run>
cargo xtask bench-report target/bench/<run> --gate

# Gate check for repeatability. Fails above 10% drift, and fails if the two
# runs are not eligible gate runs of the same experiment.
cargo xtask bench-compare target/bench/<first> target/bench/<second>

# Compare any two runs loosely, for exploration only
cargo xtask bench-compare <first> <second> --exploratory

# Finish cleaning up after an interrupted run
cargo xtask bench-cleanup target/bench/<run>

# Serve the fixtures for manual inspection
cargo xtask fixtures
```

`SNAP_BENCH_BROWSER` can replace `--browser`. Run `cargo xtask bench --help` for every option, including `--arms`, `--trials`, `--set <scenario>=<n>`, `--seed`, and `--ceiling-ms`. Choosing arms, scenarios, or trial counts by hand makes a `g0` run ineligible for the gate, and the run says so.

Lifecycle scenarios kill a tool's daemon on purpose. Run gate profiles on a dedicated machine or runner.

## Scenarios

| Name | In the smoke default | What it does |
|---|---|---|
| `start` | Yes | Times the tool's version flag, which does no browser work |
| `cold` | Yes | Opens a session with no daemon running, records memory, closes it, and checks that no process or profile remains |
| `warm` | Yes | Times `eval`, small and large `snapshot`, `click`, `fill`, `check`, `press`, and `goto` on a warm session. Each batch ends by checking the page's own counters. |
| `flow` | Yes | Runs the seven-command sign-up flow from a cold start. It passes only when the page reports the accepted submission. |
| `traps` | Yes | Occluded and disabled targets, a no-op, replaced elements, refs after navigation and `pushState`, a dialog |
| `freshness` | Yes | Triggers an update by timer, `fetch`, or navigation, then checks whether the next command sees it |
| `frames` | Yes | Targets inside shadow roots, a cross-origin iframe, and frames nested five levels deep |
| `parallel` | With `all` or `g0` | Runs four sign-up flows in parallel sessions |
| `frozen` | With `all` or `g0` | Puts the page in an infinite loop, then runs `snapshot`, `eval`, `close`, and a reopen |
| `daemon-kill` | With `all` or `g0` | Kills the tool's daemon, runs one more command, and counts what is left of the old browser |

The smoke profile uses 1 to 10 trials per scenario. It shows that a behavior exists. It is too small to quote as a rate.

## How a trial is judged

Every trial ends as **pass**, **fail**, or **inconclusive**.

- **Evidence comes from outside the tool.** A fixture page opened for a trial records every click, input, and handler call, with its frame, and hands the log to the fixture server when the harness asks. Process evidence comes from the process table. A tool's exit status alone never proves that something happened.
- **A failed setup is inconclusive.** If a precondition fails, or the page cannot be read, the trial is recorded as inconclusive with the reason. It is never counted as a pass and never dropped.
- **A hang is a failure wherever it happens.** A command that outlives the tool's own stated timeout by more than two seconds, runs past 60 seconds where none is stated, or leaves the caller's pipes open after it exits fails its trial.
- **Critical classes** are attached to a failure where they apply: wrong target, false success, hang, leak, and unrecoverable session. A click that lands on a replacement of the element a ref was issued for is a wrong target even when the replacement looks identical. It is also tagged `retargeted`.

## Output

Each run creates a new directory, by default `target/bench/<UTC time>-<run id>/`. A run never writes into an existing directory.

| File | Contents |
|---|---|
| `metadata.json` | Record schema, gate eligibility and the reasons against it, host, CPU, Node version, browser path, version and hash, each arm's version, pin, settings and environment, lockfile hash, trial counts, arm order and its seed, harness commit |
| `results.jsonl` | One JSON object per line, appended as each command finishes. Every line carries the schema and a sequence number. |
| `artifacts/<arm>/<label>.txt` | The first raw output captured for each measured operation |
| `report.md` | Tables derived from `results.jsonl` |

Record types in `results.jsonl`, schema `snap-bench/v2`:

| `type` | Written | Key fields |
|---|---|---|
| `command` | For every command run, including setup steps and warm-ups | `arm`, `scenario`, `session`, `trial_id`, `op`, `label` (set when the command is a latency sample), `wall_ms`, `eof_ms`, `exit`, `timed_out`, `stdio_held_open`, `stated_timeout_ms`, `hang_threshold_ms`, `hang`, `effect_ok`, `stdout_bytes`, `stderr_bytes`, and the start of the output |
| `trial` | Once per trial of every case | `arm`, `scenario`, `case`, `trial`, `trial_id`, `session`, `verdict`, `critical`, `hang_kinds`, `reason`, `observed` |
| `owned` | When a session opens | The daemon process the tool named, whether it was verified, and whether the session runs the shared browser |
| `cleanup` | When an error path had to close a session | `closed`, `ownership_proven`, `survivors` |
| `sweep` | Once per arm at the end | Leftover processes found and killed |
| `complete` | When the run finishes | Present only if every scenario ran. Carries the browser's hash at the end. |

The probes that describe the host, browser, and tool versions run under their own deadline and are recorded in `metadata.json`, not in `results.jsonl`.

A report states whether the records are intact. A corrupt line, a gap in the sequence, an unknown record, verdict, or class, or a missing `complete` record makes the run unusable for a gate.

## Isolation, ownership, and cleanup

- **Private directories.** Each arm gets its own state, temporary, and working directory inside a scratch directory that is created new for the run, by default under `/tmp`, and readable only by its owner. Tools are pointed at them with their own settings: `PWTEST_DAEMON_SESSION_DIR` for Playwright CLI, and `AGENT_BROWSER_SOCKET_DIR` and `AGENT_BROWSER_CONFIG` for `agent-browser`.
- **Cleared environment.** A tool sees a short `PATH`, your user name and home, and the private temporary directory. Nothing else is inherited, so a stray setting cannot change what an arm measures. Your own tool configuration is not read.
- **Your home directory is kept.** On macOS a browser started with a different home cannot find the login keychain, and the system shows a "Keychain Not Found" dialog that blocks the browser. Both tools start the browser with a mock keychain, so no stored credential is read.
- **Ownership is proven.** A daemon is treated as the run's own only when the tool itself named its process ID for that session, the process did not exist before the session, and its command line is the one that tool's daemon would have. A process beneath that daemon is owned only when it runs from the shared browser's own files or its command line names one of the run's scratch directories. Each is tracked by process ID and start time, and what it is running is checked again on every look.
- **Other programs a browser starts are left alone.** A branded browser can start programs installed elsewhere for the user, such as its vendor's updater. Those are not the run's to stop and not the tool's to answer for. They are never signalled. If one is still running 5 seconds after a session closes, its command line is recorded as `unattributed_descendants`, the report counts it, and that leak check is inconclusive.
- **Scoped cleanup.** Before any signal, identities are checked against a fresh process listing. A process ID that now belongs to something else is left alone. Nothing is ever matched by tool name, so your own sessions of the same tools are not touched.
- **Every command has a deadline.** A command still running at the ceiling, 65 seconds by default, is killed with its process group.
- **Interrupted runs.** `cargo xtask bench-cleanup <run>` kills only processes that carry that run's scratch path or match a daemon identity the run recorded, then removes the scratch directory. Do not use a tool's own "close all" command for this. It would close your other sessions too.

## Privacy

Raw tool output is evidence and is stored unredacted. The run directory and every file in it are created for the owner only. The fixtures are synthetic and contain no real credentials. Do not point the benchmark at private sites. Results are private until the owner approves publication, and anything published is reviewed first.

## Limits

- Process observation and the leak cases use `ps` and run on Unix only. On other systems a run is not gate eligible.
- Nothing has run on Linux or Windows yet.
- Arms are interleaved one scenario block at a time, not one sample at a time, so a long run is exposed to drift in the host.
- Between listing processes and signalling them there is a short window that a process-ID and start-time check cannot close completely.
- A reader thread stays blocked for each command whose pipes a daemon keeps open. Its buffer is capped.
- Process start and browser launch settings differ between tools by their own design and are recorded, not equalized.
- Because the home directory is kept, a branded browser such as Edge or Chrome finds its vendor's updater and may start it, and the updater may replace the browser. The benchmark leaves the updater alone, hashes the browser again when the run completes, and refuses gate eligibility if the hash changed. Chrome for Testing has no updater, which is one reason gate runs use it.
- The trap list is chosen by this project. See the fairness rules in the plan.

## Validation so far

All runs to date are smoke-sized runs on one machine: macOS on Apple silicon with Microsoft Edge. They show that the instrument works and that behaviors exist. They are not gate evidence and support no rate.

Two 30-sample repeat runs of the `start` and `warm` scenarios agreed within 6% on the median for 34 of 36 operations. Two `agent-browser` actions did not. Their latencies fall on steps about 12.5 ms apart, and the median moved from one step to the next between the runs, by 21% and 33%. A median over stepped values can move by a whole step however sound the timing is. Whether the 10% drift limit needs a rule for such operations is open, and has to be settled before the G0 runs.

Gate G0 needs two `g0` runs on hosted Linux and macOS runners with pinned Chrome for Testing, each accepted by `bench-report --gate`, and a `bench-compare` pass between them.

## Adding a tool

Implement `snap_testkit::adapter::ToolAdapter` and register the adapter in `xtask/src/bench.rs`. An adapter builds the command line for each operation, names the tool's settings and stated timeouts, and says how the tool identifies its own daemon. Scenarios need no change.
