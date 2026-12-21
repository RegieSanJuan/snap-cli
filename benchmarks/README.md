# Browser CLI benchmark

A tool-neutral benchmark of browser CLIs for coding agents. It drives each tool through the same scripted scenarios against offline fixtures and writes raw results. [PLAN.md §6](../PLAN.md#6-benchmark-and-metric-definitions) defines the metrics and fairness rules, and [PLAN.md §7](../PLAN.md#7-gates) defines the gates that read them.

The benchmark is development tooling. Nothing here is linked into `snap-cli`, and Snap CLI's built-in commands need no Node.js or Python.

## What it measures

| Arm | Tool | Configuration |
|---|---|---|
| `playwright-cli/default` | `@playwright/cli` | Defaults |
| `playwright-cli/settle0` | `@playwright/cli` | `PLAYWRIGHT_MCP_TIMEOUT_SETTLE=0` |
| `agent-browser/default` | `agent-browser` | Defaults |

Versions are pinned in [`competitors/package.json`](competitors/package.json) and its lockfile. Every arm drives the same browser executable.

## Set up

You need Rust, Node.js 20 or newer with npm, and a Chromium-family browser.

```bash
npm ci --prefix benchmarks/competitors
```

This installs the pinned tools under `benchmarks/competitors/node_modules/`, which Git ignores. It downloads no browser.

## Run

```bash
# A quick check of every default scenario, about five minutes
cargo xtask bench --browser "/path/to/chrome"

# Every scenario, including the slow lifecycle cases
cargo xtask bench --browser "/path/to/chrome" --scenarios all

# The sample sizes gate G0 requires. This takes hours.
cargo xtask bench --browser "/path/to/chrome" --scenarios all --profile g0

# Rebuild the tables from a result directory
cargo xtask bench-report target/bench/<run>

# Check repeatability between two runs. Exits non-zero above 10% drift.
cargo xtask bench-compare target/bench/<first> target/bench/<second>

# Serve the fixtures for manual inspection
cargo xtask fixtures
```

`SNAP_BENCH_BROWSER` can replace `--browser`. Run `cargo xtask bench --help` for every option, including `--arms`, `--trials`, `--set <scenario>=<n>`, and `--deadline-ms`.

## Scenarios

| Name | Default | What it does |
|---|---|---|
| `start` | Yes | Times the tool's version flag, which does no browser work |
| `cold` | Yes | Opens a session with no daemon running, records memory, closes it, and counts surviving processes |
| `warm` | Yes | Times `eval`, small and large `snapshot`, `click`, and `fill` on a warm session |
| `flow` | Yes | Runs the seven-command sign-up flow from a cold start |
| `traps` | Yes | Occluded and disabled targets, a no-op, replaced elements, refs after navigation and `pushState`, a dialog |
| `freshness` | Yes | Clicks a button that updates the page later, then checks whether the next command sees the update |
| `frames` | Yes | Targets inside shadow roots, nested iframes, and a cross-origin iframe |
| `parallel` | With `all` | Runs four sign-up flows in parallel sessions |
| `frozen` | With `all` | Puts the page in an infinite loop, then runs `snapshot`, `eval`, `close`, and a reopen |
| `daemon-kill` | With `all` | Kills the tool's daemon, runs one more command and a `close`, and counts surviving browser processes |

The smoke profile uses 1 to 10 trials per scenario. It shows that a behavior exists. It is too small to quote as a rate.

## Output

Each run writes a directory, by default `target/bench/<UTC time>/`:

| File | Contents |
|---|---|
| `metadata.json` | Record schema, host, browser path and version, each arm's version, settings and environment, trial counts, arm order and its seed, harness commit |
| `results.jsonl` | One JSON object per line, appended as each command finishes |
| `artifacts/<arm>/<label>.txt` | The first raw output captured for each measured operation |
| `report.md` | Tables derived from `results.jsonl` |
| `work/<arm>/` | The directory the tool ran in. Tools may leave their own files here. |

Record types in `results.jsonl`, schema `snap-bench/v1`:

| `type` | Written | Key fields |
|---|---|---|
| `command` | For every command run | `arm`, `scenario`, `session`, `op`, `label` (set when the command is a latency sample), `wall_ms`, `exit`, `timed_out`, `stdio_held_open`, `stdout_bytes`, `stderr_bytes` |
| `trial` | Once per trial of a reliability or flow case | `arm`, `scenario`, `case`, `trial`, `critical` (the critical failure classes the observation matches), `observed` |
| `skipped` | When a case could not run | `arm`, `scenario`, `case`, `reason` |

## How it stays bounded and tidy

- **Deadlines.** Every command runs under a harness deadline, 60 seconds by default. A command that overruns is killed with its process group and recorded as a hang.
- **Scoped cleanup.** The benchmark force-kills only process IDs it recorded beneath a daemon it started. It never matches processes by name, so your own browser and tool sessions are left alone.
- **Isolation.** Session names carry a per-run prefix. `agent-browser` runs in its own namespace, which is deleted at the end of the run.
- **Loopback only.** Fixtures are embedded in the test kit and served on `127.0.0.1` at an ephemeral port.

## Limits

- Process observation and the leak cases use `ps` and run on Unix only. On Windows those cases are recorded as skipped.
- If a run is interrupted, tool sessions it had open stay alive until their own idle timeout. `playwright-cli close-all` and `agent-browser close --all` end them.
- Temporary browser profiles left behind by a killed daemon are not removed. The `daemon-kill` scenario creates them on purpose.
- `playwright-cli` keeps session files under its own cache directory. The benchmark does not remove them.
- Arms are interleaved one scenario block at a time, not one sample at a time.
- The trap list is chosen by this project. See the fairness rules in the plan.
- Results are private until the owner approves publication.

## Validation so far

The benchmark has run on one machine: macOS 27.3 on Apple silicon with Microsoft Edge 159, against `@playwright/cli` 0.1.27 and `agent-browser` 0.45.1, at smoke sample sizes.

- All ten scenarios complete for all three arms and leave no tool daemon or browser process running.
- Two runs of `start` and `warm` at 30 trials differed by at most 3.7% in p50, inside gate G0's 10% limit.
- It reproduces the findings of the research report on this machine: a wrong-target click in `agent-browser`, a hang on a frozen page in `playwright-cli`, and browser processes left after a daemon kill in both.

Gate G0 still needs the `g0` profile on hosted Linux and macOS runners with pinned Chrome for Testing. Nothing here has run on Linux or Windows.

## Adding a tool

Implement `snap_testkit::adapter::ToolAdapter` and register the adapter in `xtask/src/bench.rs`. An adapter builds the command line for each operation, names the environment, and finds the tool's daemon. Scenarios need no change.
