# Snap CLI agent guide

> **Phase 0 status.** Only `--help` and `--version` are available in P0-01.
> The browser commands in this guide land in Phase 1 (`v0.1.0`).

## Snapshot, act, and inspect

1. Pick a session name unique to your task. Use `--session <name>` on each
   command in the workflow. Each session owns its own browser and profile.
2. Navigate to the page with `goto`, then run `snapshot --interactive`.
   Choose a ref such as `@e1` from that session's snapshot.
3. Act with `click`, `fill`, or `press`. Use `--json` to parse the
   `snap-cli/v1` envelope and add `--expect-change` when the action must
   have an observable effect.
4. Inspect the receipt for `changed`, `effects`, and action-specific fields
   such as `value_matches`. Check the page state when you need to confirm a
   specific outcome.
5. On `STALE_REF` or `REF_NOT_FOUND` (exit 5), take a new interactive snapshot
   and choose a current ref. If the target is absent, inspect the new page
   state before acting. Close your named session when the task is complete.

## Enter secrets through stdin

Supply the secret through stdin to `snap-cli --session <name> fill <target> -`.
Keep the secret out of command arguments and shell history. Password values
appear as `••••` in snapshots and receipts.

## Exit codes

| Exit | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Internal error |
| 2 | Invalid usage |
| 3 | Browser missing, failed to launch, or crashed |
| 4 | Deadline exceeded |
| 5 | Stale or unknown ref |
| 6 | Target is not actionable or is occluded |
| 7 | No observable effect with `--expect-change` |
| 8 | Navigation failed |
| 9 | Session or daemon unavailable, or protocol mismatch |

See the [CLI reference](cli-reference.md) for command syntax and error names.
