# Contributing to Snap CLI

## Development setup

Install [Rust through rustup](https://rustup.rs/) and make sure Cargo is on your `PATH`. Run the development commands from the repository root. Rustup selects the stable toolchain with `rustfmt` and `clippy` from `rust-toolchain.toml`. The workspace declares Rust 1.85 as its minimum supported version.

## Workflow

1. Read the relevant issue and [PLAN.md](PLAN.md) for scope.
2. Fetch `origin` and create a feature branch from `origin/main`.

   ```bash
   git fetch origin
   git switch -c feat/your-change origin/main
   ```

3. Update the owning documentation with your code changes. See [AGENTS.md](AGENTS.md) for the documentation map.
4. Run the workspace checks before opening a pull request.

   ```bash
   cargo fmt --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

5. Open a pull request against `main` and link the issue.

## Labels

| Label | Meaning |
| --- | --- |
| `phase:*` | Roadmap phase |
| `tier:T1`, `tier:T2`, `tier:T3` | Small, standard, and complex work |
| `epic` | Tracks a group of related issues |
| `spike` | Time-boxed technical investigation |
| `e2e-macos` | Requests the macOS browser E2E workflow on a pull request |
| `ready-for-agent` | Issue is scoped and ready for an agent to implement |
| `release` | Release preparation or distribution work |

## Contribution licensing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual licensed under the [MIT license](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE), without any additional terms or conditions.
