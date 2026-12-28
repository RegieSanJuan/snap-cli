# Snap CLI (`snap-cli`)

A browser automation CLI for agent harnesses and CI, built benchmark-first. It aims to speak Playwright CLI's commands, return inside its deadline every time, report precisely what went wrong, and leave no process behind.

## Status

**The CLI does not drive a browser yet.** The executable prints `--help` and `--version`. The project is at the first stage of [PLAN.md](PLAN.md): a neutral benchmark of the existing tools. Whether the CLI is built depends on that benchmark's gates.

| Piece | State |
|---|---|
| Benchmark of Playwright CLI and `agent-browser` | Earlier macOS smoke runs only. All 15 scenarios are implemented. Hosted G0 runs are pending. See [benchmarks/README.md](benchmarks/README.md). |
| Process containment and browser launch modules | Implemented and tested on Linux, macOS, and Windows |
| CDP client | Implemented on an unmerged branch |
| Browser commands | Planned. See [PLAN.md §4](PLAN.md#4-launch-cli-contract). |

## Why

A review of the existing tools found that speed is rarely what users complain about. Their issue trackers are dominated by hangs, orphaned browsers, and install problems, and a local test reproduced a wrong-element click, a hang, and leaked processes. Snap CLI's bet is reliability under supervision. These are the launch goals. None is shipped behavior yet:

- **Every command returns** within its timeout plus two seconds.
- **A ref never moves.** A ref whose element was replaced fails as stale, even when the replacement looks identical.
- **Failures are classified.** Each carries a class, a code, a retry hint, and what was observed, with a distinct exit code.
- **Nothing is left behind** after `close`, or after a daemon dies.
- **Secrets are redacted by default** in output, logs, and artifacts.

Nothing measured so far shows that Snap CLI meets these goals. The [research report](docs/research/2026-12-21-product-deliberation.md) has the evidence and its limits. Rust is an implementation choice and not the reason to expect a win.

## Build & Test

Install Rust through [rustup](https://rustup.rs/). The repository selects stable Rust with `rustfmt` and `clippy`, and declares Rust 1.85 as the minimum supported version.

From the repository root, build the workspace and try the starter CLI.

```bash
cargo build --workspace
cargo run -p snap-browser-cli -- --help
cargo run -p snap-browser-cli -- --version
```

Run the workspace checks before contributing. See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow.
Install `cargo-deny` with `cargo install --locked cargo-deny` if needed.

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

Tests and benchmark tooling share a workspace minimum of `serde_json` 1.0.157. CI checks formatting, runs the test matrix on Linux, macOS, and Windows, checks MSRV 1.85, and runs `cargo-deny`.

The platform layer uses `libc` on Unix and `windows-sys` on Windows. Run the scoped process lifecycle tests with `cargo test -p snap-browser-cli platform::`. These tests launch Rust helper processes and require no installed browser.

Run the real browser lifecycle probe with a supported browser installed.

```bash
cargo test -p snap-browser-cli browser::discover
cargo test -p snap-browser-cli --features e2e --test e2e browser_launch -- --nocapture
```

The probe uses a fresh headless profile and a loopback WebSocket to verify startup, graceful close, process fallback, and profile cleanup. Set `SNAP_BROWSER_PATH` to select an executable. Verification jobs can set `SNAP_REQUIRE_BROWSER_E2E=1` to fail if no supported browser is found. The Rust WebSocket and JSON dependencies are used only by tests and the benchmark.

## Benchmark

The benchmark compares browser CLIs on latency, post-action freshness, and critical failures, and judges every trial against evidence from the page and the process table. It needs Node.js 22 or newer and npm to install the pinned competitor tools. Snap CLI itself does not.

```bash
npm ci --prefix benchmarks/competitors
cargo xtask bench --browser "/path/to/chrome"
```

The smoke run observes leftovers and stops only its own overrunning command. Destructive cases require both `--disposable-runner` and `SNAP_BENCH_DISPOSABLE_RUNNER=1` on a disposable host. [benchmarks/README.md](benchmarks/README.md) covers browser pinning with `--browser-sha256`, the scenarios, output files, and limits.

The [manual hosted G0 workflow](benchmarks/README.md#hosted-g0) runs two full benchmarks per platform in a private mirror and archives the evidence.

## Documentation

- [PLAN.md](PLAN.md) — Roadmap, launch contract, benchmark definitions, gates, and issue plan
- [docs/architecture.md](docs/architecture.md) — Rust workspace layout, daemon/IPC protocol, CDP client, `BrowserDriver` seam, and the benchmark's design
- [benchmarks/README.md](benchmarks/README.md) — Running the benchmark and reading its results
- [docs/research/2026-12-21-product-deliberation.md](docs/research/2026-12-21-product-deliberation.md) — The evidence behind the current direction
- [AGENTS.md](AGENTS.md) / [CLAUDE.md](CLAUDE.md) — Shared repository conventions for coding agents

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
