# ADR 0004 — Benchmark-first direction and Playwright CLI command surface

| Status | Date | Tracking |
| --- | --- | --- |
| Accepted | 2026-12-21 | [#48](https://github.com/RegieSanJuan/snap-cli/issues/48) |

## Context

The plan of 2026-12-05 set out a ten-command MVP and three further feature phases. It rested on a list of pain points in existing browser CLIs and on a latency target of under 150 ms for a warm command.

A review on 2026-12-21 tested those premises against the current tools. [The research report](../research/2026-12-21-product-deliberation.md) holds the method, measurements, and limits. Its findings:

- Vercel's `agent-browser` already ships the planned architecture: a Rust client, a per-session daemon, direct CDP, and snapshot refs. It runs warm commands in 4 to 53 ms.
- Most of the planned differentiators exist in at least one incumbent.
- Playwright CLI's slow operations come from about 120 ms of Node client start-up and a configurable 500 ms settle wait. Its daemon answers in 1 to 2 ms.
- Performance is about 1% of the complaints in the incumbents' issue trackers. Hangs, orphaned browsers, attach failures, and install problems dominate.
- Both incumbents show critical failures on a local fixture: a wrong-element click, a hang on a frozen page, and browser processes left behind after a daemon dies.
- `agent-browser` replaced its Node daemon with Rust in March 2026. Memory and cold start improved. Its share of lifecycle complaints did not fall.

## Options

| Option | Trade-offs |
| --- | --- |
| Continue the 2026-12-05 plan | Rebuilds what `agent-browser` ships, on a speed premise the measurements do not support. |
| Adopt an existing tool and report defects upstream | Cheapest. Produces no product. Stays the fallback if a gate fails. |
| Benchmark first, then a gated build | Costs one week before any product code. Produces the evidence that decides whether to build, and a neutral benchmark that no vendor can publish about itself. |
| Stop | Always available. It is the result of any failed gate. |

## Decision

1. **Benchmark first.** A tool-neutral benchmark of Playwright CLI (defaults and with the settle wait at 0) and `agent-browser` is the first deliverable. It lives in `crates/snap-testkit` and `xtask` and is never linked into the binary.
2. **Gate every stage.** Gates G0 to G4 in [PLAN.md §7](../../PLAN.md#7-gates) carry numerical thresholds. A failed gate stops the work unless the owner decides otherwise in writing.
3. **Use Playwright CLI's command surface.** Command names, flags, session syntax, and ref grammar follow Playwright CLI so that an agent can switch without a new skill file. Output is Snap CLI's own structured format.
4. **Settle on events by default.** An action waits for the navigation and requests it starts. `--settle <ms>` adds a fixed wait for parity with Playwright CLI.
5. **Launch with six capabilities** and defer feature breadth: policy modes, failure classification, frame-scoped refs, default redaction, WebSocket and SSE monitoring, and unattended operation.
6. **Treat Rust as an implementation choice.** No claim of superiority rests on the language. The production CLI, daemon, and CDP client stay standalone Rust with no external runtime. Development tooling, fixtures, tests, and the benchmark use whatever is simplest to maintain while staying reproducible and safe.
7. **Hold refs to strict identity.** An action on any element other than the one a ref was issued for is a critical failure, including a click on a replacement that looks identical. The benchmark scores every tool this way.

## Consequences

- The earlier Phase 2 to 4 roadmap is replaced. [PLAN.md §9](../../PLAN.md#9-issue-disposition) proposes a disposition for every existing issue.
- ADRs 0001 to 0003 stand. The `platform` and `browser` modules and the unmerged CDP client are reused unchanged.
- Snapshot refs change from `@eN` to Playwright CLI's `eN` and frame-prefixed forms. No code depends on the old form yet.
- The benchmark installs competitor CLIs with npm. That is development tooling. Snap CLI's built-in commands still need no Node.js or Python runtime.
- Results so far come from one macOS machine with Edge. Gate G0 exists to test them on Linux with Chrome for Testing before anything is built on them.
- The project chooses the benchmark's traps, which biases it toward failures it looked for. The fairness rules in [PLAN.md §6.2](../../PLAN.md#62-fairness-rules) limit this and do not remove it.
- A benchmark result counts for a gate only when the benchmark itself accepts the run: intact records, pinned versions, a clean harness commit, and enough conclusive trials for every case. A trial without independent evidence is inconclusive and is never a pass.
