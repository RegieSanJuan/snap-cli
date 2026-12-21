# Architecture Decision Records

Record significant technical decisions here and link them from the relevant
section of the [architecture guide](../architecture.md).

## Index

| File | Topic | Status |
| --- | --- | --- |
| [0001-cdp-client.md](0001-cdp-client.md) | CDP client selection | Accepted |
| [0002-cdp-transport.md](0002-cdp-transport.md) | CDP transport for launched browsers | Accepted |
| [0003-process-containment.md](0003-process-containment.md) | Browser process containment and teardown | Accepted |
| [0004-benchmark-first-direction.md](0004-benchmark-first-direction.md) | Benchmark-first direction and Playwright CLI command surface | Accepted |

## Writing an ADR

Use the next four-digit number and a short title for the filename. Include
the date and status (Proposed, Accepted, or Superseded), then cover:

- **Context** — The problem, constraints, and issue or spike evidence.
- **Options** — The alternatives considered and their trade-offs.
- **Decision** — The choice and the reasons for it.
- **Consequences** — The benefits, costs, and follow-up work.

When a later ADR replaces a decision, mark the earlier record Superseded and
link the two records.
