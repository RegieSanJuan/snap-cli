# Snap CLI (`snap-cli`)

A standalone, Playwright-inspired Rust browser automation CLI built for AI coding agents and humans — with zero Node.js or Python runtime dependencies.

## Status

The workspace and starter executable are available. Browser automation follows the phased roadmap in [PLAN.md](PLAN.md) and GitHub Milestones (`M0 Bootstrap` → `M4 Cross-Browser & Compat`).

## Why Snap CLI

Planned browser automation features include the following.

- **Compact, token-efficient snapshots:** Accessibility tree enriched with interactive DOM metadata, monotonic `@eN` refs, `--interactive` / `--depth` / `--max-chars` bounds, and strict `--json` (`snap-cli/v1`) output.
- **Verified action receipts:** Every `click`, `fill`, and `press` reports post-action effects (`url_before`/`url_after`, `value_after`, `changed`, `effects[]`), catches occluded targets (`OCCLUDED`), and supports `--expect-change`.
- **Fail-fast refs:** Refs are monotonic and generation-scoped — never silently reused or guessed after navigation or SPA re-renders (`STALE_REF`, exit `5`).
- **Isolated sessions, zero zombies:** Auto-spawned detached per-session daemon (`--session <name>`), hard deadlines on every IPC/CDP call, and escalating process-tree cleanup on `close` or daemon exit.
- **Single binary:** Prebuilt binaries via GitHub Releases (`aarch64`/`x86_64` macOS, `x86_64`/`aarch64` Linux, `x86_64` Windows) and optional `cargo install snap-browser-cli` (installing `snap-cli`).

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

CI checks formatting, runs the test matrix on Linux, macOS, and Windows, checks MSRV 1.85, and runs `cargo-deny`.

The platform layer uses `libc` on Unix and `windows-sys` on Windows. Run the scoped process lifecycle tests with `cargo test -p snap-browser-cli platform::`. These tests launch Rust helper processes and require no installed browser.

Run the real browser lifecycle probe with a supported browser installed.

```bash
cargo test -p snap-browser-cli browser::discover
cargo test -p snap-browser-cli --features e2e --test e2e browser_launch -- --nocapture
```

The probe uses a fresh headless profile and a loopback WebSocket to verify startup, graceful close, process fallback, and profile cleanup. Set `SNAP_BROWSER_PATH` to select an executable. Verification jobs can set `SNAP_REQUIRE_BROWSER_E2E=1` to fail if no supported browser is found. The Rust WebSocket and JSON dependencies are only used by tests.

## Documentation

- [PLAN.md](PLAN.md) — Phased roadmap, MVP `v0.1.0` contract, verification strategy, and release/crates.io checklist
- [docs/architecture.md](docs/architecture.md) — Rust workspace layout, daemon/IPC protocol, CDP client, and `BrowserDriver` seam
- [AGENTS.md](AGENTS.md) / [CLAUDE.md](CLAUDE.md) — Shared repository conventions for coding agents

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
