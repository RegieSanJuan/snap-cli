# Changelog

This file records notable changes to Snap CLI. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and version numbers follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Replaced the phased roadmap with a benchmark-first plan: gates G0 to G4, a Playwright CLI command surface with Snap CLI structured output, event-driven settling, six launch capabilities, and a proposed disposition for every issue ([ADR 0004](docs/adr/0004-benchmark-first-direction.md)). The planned ref notation changes from `@eN` to `eN`. No shipped behavior changes.

### Added

- Bootstrapped the three-member Rust workspace with the `snap-cli` executable, a private test kit, and a private `xtask` package.
- Added `--help` and `--version` to the starter executable.
- Added MIT and Apache-2.0 licenses, contributor and security guides, and toolchain and editor configuration.
- Added baseline CI on Linux, macOS, and Windows, `cargo-deny` checks, and Dependabot updates (P0-02).
- Added issue and pull request templates and the documentation skeleton (P0-03).
- Recorded the CDP client and transport decisions and three-platform spike results in [ADR 0001](docs/adr/0001-cdp-client.md) and [ADR 0002](docs/adr/0002-cdp-transport.md) (P0-04).
- Added the platform layer for detached daemon startup, private readiness pipes, and deadline-bounded browser teardown. Added process lifecycle tests to the existing three-OS test matrix (P1-04).
- Added Chrome, Chromium, Edge, and Brave discovery, isolated profile launch, and bounded shutdown with a graceful-close callback and profile cleanup (P1-06).
- Kept failed browser launch cleanup within the caller’s wait budget and distinguished Windows Chrome and Chromium executables by product metadata.
- Added a tool-neutral browser CLI benchmark: offline fixtures that report what really happened in the page, a deadline-bounded process runner, ownership and cleanup checked by process ID and start time, adapters for pinned `@playwright/cli` 0.1.27 and `agent-browser` 0.45.1 run in an isolated environment, 15 scenarios judged as pass, fail, or inconclusive, `snap-bench/v3` records with trial-confirmed timings and separate refusal probes, gate-eligibility checks that fail closed, and `cargo xtask bench`, `bench-report`, `bench-compare`, `bench-cleanup`, and `fixtures`. Runs observe leftovers by default. Destructive cases require a disposable runner and explicit opt-in. `bench-cleanup` reports missing runner identity before process lookup and never signals processes. The suite covers BFCache restores in both directions, client interruption, delayed elements, slow and refused navigation and over-long session names. Hosted G0 runs remain pending.
