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

# Include parallel sessions and the additional reliability cases. Destructive cases are recorded as inconclusive.
cargo xtask bench --browser "/path/to/chrome" --scenarios all

# Disposable runner only. Set BROWSER to Chrome for Testing and PINNED_SHA256
# to its expected executable digest. G0 sample sizes take many hours.
SNAP_BENCH_DISPOSABLE_RUNNER=1 cargo xtask bench --browser "$BROWSER" --browser-sha256 "$PINNED_SHA256" --profile g0 --disposable-runner

# Rebuild the tables from a run, and check whether it may count for the gate
cargo xtask bench-report target/bench/<run>
cargo xtask bench-report target/bench/<run> --gate

# Gate check for repeatability. Fails above 10% drift, and fails if the two
# runs are not eligible gate runs of the same experiment.
cargo xtask bench-compare target/bench/<first> target/bench/<second>

# Compare any two runs loosely, for exploration only
cargo xtask bench-compare <first> <second> --exploratory

# Check for survivors and remove unused scratch files without stopping processes
cargo xtask bench-cleanup target/bench/<run>

# Serve the fixtures for manual inspection
cargo xtask fixtures
```

`SNAP_BENCH_BROWSER` can replace `--browser`. Run `cargo xtask bench --help` for every option, including `--arms`, `--trials`, `--set <scenario>=<n>`, `--seed`, and `--ceiling-ms`. A gate run must match the full G0 plan for arms, scenarios and trial counts.

**The default run only observes leftovers.** It asks tools to close sessions normally. Even with `--scenarios all` or `--profile g0`, it records each planned `frozen`, `daemon-kill` and `client-kill` trial as inconclusive unless both disposable settings above are present. Use both only on a runner you will discard. A mismatched `--browser-sha256` stops the run before measurement. All 15 scenarios are required for G0. Hosted runs and the decision remain pending under #19.

## Hosted G0

Use the manual [Hosted G0 workflow](../.github/workflows/g0.yml) in a private benchmark mirror at the approved commit. Restrict read access to the evidence reviewers. Public dispatches fail closed because Actions artifacts would expose unreviewed output. The workflow never runs on pushes or pull requests.

- For full pairs, select `long-running`. Supply dedicated cloud VMs registered as single-job Actions runners with labels `g0-disposable-linux-x64` and `g0-disposable-macos-arm64`. Destroy each VM after its job. Install stable Rust, Node 22 or newer, npm, curl, unzip, shasum and Chrome system dependencies. Run as an unprivileged user with browser sandbox support.
- The `github-hosted` option uses `ubuntu-24.04` and `macos-15`. The [six-hour job limit](https://docs.github.com/en/actions/reference/limits) may interrupt even one full run. The measurement step stops at 320 minutes on these images or 7080 minutes on long-running hosts to leave time for upload. A timeout blocks G0. Never combine partial runs.
- Both jobs verify the machine architecture and Chrome for Testing 159.0.8154.112 archive hash. The harness checks the executable pin. Each host runs the locked competitors twice in sequence with seed 19, checks both reports with `--gate` and compares the pair at 10%.
- Each platform uploads raw records, metadata, captured samples, logs, reports and a decision summary when available, even on failure. The upload excludes `run.json`. Copy the private archives to restricted storage before artifact expiry. A lost runner or hard cancellation can prevent upload.

For each eligible Linux pair, the workflow checks each run separately using exact per-class counts from §6.4. Either primary Playwright arm can demonstrate the gap. Only the default agent-browser arm counts. Each tool must reach 5% in a class in each run. If neither reaches 1%, stop. Any other shortfall leaves the gap unproven. The combined decision requires both jobs including uploads to succeed. Record the commit, run links, archive locations, eligibility, drift, Linux classes and counts, and pass, hold or stop decision under #19 before advancing. Keep private material out of public issues.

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
| `frozen` | Disposable only, with `all` or `g0` | Confirms the freeze trigger, probes `snapshot` and `eval`, then checks both closes and recovery on reopen before intervention |
| `daemon-kill` | Disposable only, with `all` or `g0` | Kills the daemon, counts survivors after one further command, then checks recovery and final close separately |
| `bfcache` | With `all` or `g0` | Tests back and forward separately. Only a persisted `pageshow` replaces the button and starts reporting. A stale click must fail without clicking anything and the session must still work. |
| `client-kill` | Disposable only, with `all` or `g0` | Interrupts the held client during a witnessed 3-second navigation. Requires confirmed termination during the request, the original daemon and a new witnessed page. |
| `late` | With `all` or `g0` | Arms a 1.2-second timer and clicks `#late`. A server mark before insertion must follow command start. Checks the click and handler. |
| `navigation` | With `all` or `g0` | Checks a 1.2-second response against the observed document and command exit. Separately redirects to a reserved, non-listening loopback port and requires a nonzero exit and a witnessed recovery. |
| `long-session` | With `all` or `g0` | Tries a 300-byte ASCII name. Accepts a witnessed isolated session with clean close or a normal refusal with no request, new matching daemon or unexplained browser process. Checks the short-name session afterward. |

These five scenarios use one fresh control session per round. Each main case needs 200 conclusive trials per arm for G0. Their critical outcomes are listed separately from the rate in [PLAN.md §6.4](../PLAN.md#64-metrics-and-aggregation). A browser that disables BFCache or reloads the document produces inconclusive restore trials and cannot supply the required coverage. The harness keeps the tool’s launch defaults.

The smoke profile uses 1 to 10 trials per scenario. It shows that a behavior exists. It is too small to quote as a rate.

## How a trial is judged

Every trial ends as **pass**, **fail**, or **inconclusive**.

- **Evidence comes from outside the tool.** A fixture page opened for a trial records every click, input, and handler call, with its frame, and hands the log to the fixture server. Latency pages send their log once on departure to keep reporting traffic out of timed actions. Warm batches verify clicks individually, distinct fill values and navigation requests. A failed or unverified batch contributes no latency samples. Process evidence comes from the process table. A tool's exit status alone never proves that something happened.
- **Trap and freshness checks use separate evidence.** Traps judge new events after setup. A refusal needs a nonzero exit and a working session. Freshness checks distinguish the initial state, the click and any required request, and the next command’s observation.
- **A failed setup is inconclusive.** If a precondition fails, or the page cannot be read, the trial is recorded as inconclusive with the reason. It is never counted as a pass and never dropped.
- **A hang is a failure wherever it happens.** The deadline covers the later of exit and end of output. A hang between trials counts against the next trial. A command that outlives the tool's own stated timeout by more than two seconds, runs past 60 seconds where none is stated, or leaves the caller's pipes open after it exits fails its trial.
- **Critical classes** are attached to a failure where they apply: wrong target, false success, hang, leak, and unrecoverable session. A click that lands on a replacement of the element a ref was issued for is a wrong target even when the replacement looks identical. It is also tagged `retargeted`.

## Output

Each run creates a new directory, by default `target/bench/<UTC time>-<run id>/`. A run never writes into an existing directory.

| File | Contents |
|---|---|
| `run.json` | Private run identity, runner identity, scratch path and secret used to verify cleanup. Keep this file private. |
| `metadata.json` | Record schema, lifecycle mode, manifest, preliminary eligibility and reasons, host, CPU, Node version, browser path, version and hash, each arm's version, pin, settings and environment, lockfile hash, trial counts, arm order and its seed, harness commit |
| `results.jsonl` | One JSON object per line, appended as each command finishes. Every line carries the schema and a sequence number. |
| `artifacts/<arm>/<label>.txt` | The first raw output captured for each measured operation |
| `report.md` | Tables derived from `results.jsonl` |

Record types in `results.jsonl`, schema `snap-bench/v3`:

| `type` | Written | Key fields |
|---|---|---|
| `command` | For every command run, including setup steps and warm-ups | `arm`, `scenario`, `session`, `trial_id`, `op`, `label`, `probe`, `wall_ms`, `eof_ms`, `caller_complete_ms`, `read_failed`, `unreaped`, `exit`, `timed_out`, `stdio_held_open`, `stated_timeout_ms`, `hang_threshold_ms`, `hang`, `effect_ok`, `stdout_bytes`, `stderr_bytes`, and output excerpts for unlabeled or unsuccessful commands |
| `trial` | Once per trial of every case | `arm`, `scenario`, `case`, `trial`, `trial_id`, `session`, `verdict`, `critical`, `hang_kinds`, `reason`, `effects_confirmed`, `observed` |
| `owned` | When a session opens | The daemon process the tool named, whether it was verified, and whether the session runs the shared browser |
| `cleanup` | When an error path had to close a session | `closed`, `ownership_proven`, `survivors`, `force_killed` |
| `arm_end` | Once per arm at the end | `verified`, `leftover_processes`, `killed`, `still_alive`, `credential_prompt_helper_running` |
| `complete` | When the run finishes | Final record with `scenarios`, `arms`, `browser_sha256` and `cleanup_confirmed`. Skipped cases can still be present. |

The probes that describe the host, browser, and tool versions run under their own deadline and are recorded in `metadata.json`, not in `results.jsonl`.

The report checks record shapes and sequence, requires one final `complete`, and compares coverage with the expected arms, cases, operations and counts. It derives eligibility from recorded evidence. Only operations confirmed by their trial contribute successful latency samples. Expected refusals are separate probes, compared only when both runs have enough timings.

## Isolation, ownership, and cleanup

- **Private directories.** Each arm gets its own state, temporary, and working directory inside a scratch directory that is created new for the run, by default under `/tmp`, and readable only by its owner. Tools are pointed at them with their own settings: `PWTEST_DAEMON_SESSION_DIR` for Playwright CLI, and `AGENT_BROWSER_SOCKET_DIR` and `AGENT_BROWSER_CONFIG` for `agent-browser`.
- **Cleared environment.** A tool sees a short `PATH`, your user name and home, and the private temporary directory. Nothing else is inherited, so a stray setting cannot change what an arm measures. Your own tool configuration is not read. Playwright CLI runs with `NO_UPDATE_NOTIFIER=1` to suppress its daily npm check.
- **Your home directory is kept.** On macOS a browser started with a different home cannot find the login keychain, and the system shows a "Keychain Not Found" dialog that blocks the browser. Both tools start the browser with a mock keychain, so no stored credential is read.
- **Ownership is proven.** A daemon is treated as the run's own only when the tool itself named its process ID for that session, the process did not exist before the session, and its command line is the one that tool's daemon would have. A process beneath that daemon is owned only when it was observed below an owned process with an exact browser profile argument pointing inside the arm’s private directories. Each is tracked by process ID and start time, and what it is running is checked again on every look.
- **Other programs a browser starts are left alone.** A branded browser can start programs installed elsewhere for the user, such as its vendor's updater. Those are not the run's to stop and not the tool's to answer for. The harness never selects them for a session signal. If one is still running 5 seconds after a session closes, only its executable file name is recorded under `unattributed_descendants`, the report counts it, and that leak check is inconclusive.
- **Scoped cleanup.** Before signalling a session process, the harness rechecks its identity and ownership against a fresh, complete process listing. A process ID that now belongs to something else is left alone. Nothing is ever matched by tool name, so your own sessions of the same tools are not touched.
- **Every command has a deadline.** At the ceiling (65 seconds by default), the runner stops only its direct child through the child handle. Disposable mode also permits signalling verified session processes and stopping the entire overrunning command’s process group, which may include other programs it started.
- **Interrupted runs.** `cargo xtask bench-cleanup <run>` never signals a process. It rejects links and checks the scratch directory, private marker and recorded runner identity before reading the process table. It leaves the directory intact if the listing is unavailable or incomplete, the runner or a recorded daemon is active, or any process still uses a profile there.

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

Earlier versions had smoke-sized runs on one machine: macOS on Apple silicon with Microsoft Edge. They show that the instrument works and that behaviors exist. They are not gate evidence and support no rate.

Two 30-sample repeat runs of the `start` and `warm` scenarios agreed within 6% on the median for 34 of 36 operations. Two `agent-browser` actions did not. Their measured latencies fell on steps about 12.5 ms apart, and the median moved from one step to the next between the runs, by 21% and 33%. A median over stepped values can move by a whole step however sound the timing is. Gate comparisons retain the approved 10% limit. Only `--exploratory` accepts `--max-drift`.

Gate G0 needs two `g0` runs on each of hosted Linux x64 and macOS arm64 with pinned Chrome for Testing, each accepted by `bench-report --gate`, and a `bench-compare` pass between them.

## Adding a tool

Implement `snap_testkit::adapter::ToolAdapter` and register the adapter in `xtask/src/bench.rs`. An adapter builds the command line for each operation, names the tool's settings and stated timeouts, and says how the tool identifies its own daemon. Scenarios need no change.
