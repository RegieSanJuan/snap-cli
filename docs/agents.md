# Snap CLI agent guide

> **Status.** Only `--help` and `--version` are available. The browser
> commands in this guide are the planned launch contract in
> [PLAN.md §4](../PLAN.md#4-launch-cli-contract).

Snap CLI uses Playwright CLI's command names, session flag, and ref grammar.

## Snapshot, act, and inspect

1. Pick a session name unique to your task. Use `-s=<name>` on each command.
   Each session owns its own browser and profile.
2. Run `open <url>`, then `snapshot`. Choose a ref such as `e12` from that
   session's snapshot. A ref inside a frame looks like `f1e3`.
3. Act with `click`, `fill`, `check`, or `press`. Use `--json` to parse the
   reply.
4. Read the receipt to see what changed. Add `--expect-change` when the action
   must have an observable effect.
5. On `STALE_REF` or `REF_NOT_FOUND` (exit 5), take a new snapshot and choose a
   current ref. Snap CLI never substitutes a look-alike element, even an
   identical-looking replacement.
6. Run `close` when the task is complete.

## Waiting

An action returns after the navigation and requests it started have finished.
For a page that updates on a timer, add `--settle <ms>`.

## Enter secrets through stdin

Supply the secret through stdin to `snap-cli -s=<name> fill <ref> -`. Keep it
out of command arguments and shell history. Password values are redacted in
snapshots, receipts, and logs.

## Read without acting

`--mode inspect` refuses input commands and blocks page requests other than GET
and HEAD. It does not make browsing free of side effects.

## Exit codes

| Exit | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Internal error |
| 2 | Invalid usage |
| 3 | Browser missing, failed to launch, or crashed |
| 4 | Deadline exceeded |
| 5 | Stale, unknown, or inaccessible ref |
| 6 | Target is not actionable or is occluded |
| 7 | No observable effect with `--expect-change` |
| 8 | Navigation or network failure |
| 9 | Session missing or daemon unreachable |
| 10 | Refused by the policy mode |
| 11 | Unclassified failure |
