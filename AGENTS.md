# AGENTS.md

Shared working instructions for AI coding agents working in **Snap CLI (`snap-cli`)**. Claude Code also reads `CLAUDE.md`; private per-checkout preferences live in git-ignored `AGENTS.local.md` / `CLAUDE.local.md`.

## Authoritative Docs

Read the doc that owns your area before making changes:

| Doc | Owns |
| :--- | :--- |
| [PLAN.md](PLAN.md) | Phased roadmap, settled design decisions, MVP contract, issue breakdown, release & `crates.io` plan |
| [docs/architecture.md](docs/architecture.md) | Rust workspace layout, module seams, IPC/daemon protocol, CDP layer, `BrowserDriver` trait, exit codes |
| [README.md](README.md) | Quickstart, commands, installation, licensing |
| [CLAUDE.md](CLAUDE.md) | Claude Code entry point, commands, and `graphify` query rules |
| `docs/cli-reference.md` *(Phase 1)* | Exact flags, subcommands, and JSON output examples |
| `docs/agents.md` *(Phase 1)* | Short agent usage guide (<120 lines) |
| `docs/adr/` *(Phase 0+)* | Architecture decision records (CDP client, transport, trace interop) |

## Living Documentation — Update the Owning Doc in the Same Change

Doc/code sync is part of every change, not a follow-up:

| You changed | Update in the same change |
| :--- | :--- |
| CLI subcommands, flags, env vars, JSON envelope, or exit codes (`src/cli/`, `src/protocol/`) | `docs/architecture.md`, `docs/cli-reference.md`, and `docs/schema/snap-cli-v1.json` (once created) |
| Workspace layout, module seams, daemon/IPC protocol, or `BrowserDriver` trait | `docs/architecture.md` |
| Major technical choice (CDP transport, BiDi driver, trace format) | New ADR in `docs/adr/` |
| Build/test/demo/release commands, dependencies, or MSRV (`Cargo.toml`, `xtask/`, `.github/workflows/`) | `README.md` and `CLAUDE.md` Commands |
| User-facing behavior or milestone completion | `CHANGELOG.md` (once created in `P0-01`) |

When code and a doc disagree, verify the code first and update stale text. If a doc could not be updated, report it explicitly.

## Scope & Architecture Guardrails

- **Binary vs crate name:** Package name is `snap-browser-cli` (for `crates.io` compatibility since `snap_cli` is taken), while the executable binary is always `[[bin]] name = "snap-cli"`.
- **Zero runtime dependencies:** Built-in commands never invoke Node.js or Python.
- **Strict module seams:** Keep CDP types inside `src/cdp/` and `src/driver/chromium/`. Keep `src/engine/` driver-neutral and testable via `FakeDriver`.
- **Unsafe isolation:** Workspace sets `unsafe_code = "deny"`; `#[allow(unsafe_code)]` is permitted only inside `src/platform/` with safety comments.
- **No unbounded waits:** Every IPC call, CDP call, wait predicate, and teardown step takes an explicit `Deadline`.
- **No silent ref guessing:** Never auto-heal a stale `@eN` ref by searching by role/name — fail fast with `STALE_REF` (exit `5`).
- **Base-branch protection:** Never commit directly to `main` during feature/issue work; work on a feature branch off `origin/main` (e.g., `feat/p0-01-workspace-skeleton`).

## Security & Privacy

- Never commit or print secrets, tokens, cookies, or credentials.
- Protect IPC endpoints (`0700` dir / `0600` socket + `peer_cred` on Unix; current-user-SID DACL + `PIPE_REJECT_REMOTE_CLIENTS` on Windows; 128-bit session token).
- Mask password values (`••••`) in snapshots and receipts; support `fill <target> -` via stdin.
- Never default to Chromium `--no-sandbox` (opt-in only via `SNAP_NO_SANDBOX=1` with a stderr warning).

## Git Attribution

All commits, pull requests, issues, and comments represent the repository owner's work. Use only the configured `git config user.name` and `git config user.email`. Never add AI/bot authors, `Co-Authored-By`, `Generated with` footers, or session trailers to commits, PRs, issues, or comments.

## Verification

Report **Verified** (exact commands and observed outputs) separately from **Not Verified / Limitations**.

Once the Rust workspace is initialized (`P0-01`+):

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For browser integration and release verification (`P1-06`+):

```bash
cargo test -p snap-browser-cli --features e2e --test e2e
cargo xtask demo
cargo xtask bench
```

Until `P0-01` lands, this repo is documentation-only; never claim Cargo or E2E checks passed when no Cargo workspace exists yet.

## Graphify

When `graphify-out/graph.json` exists, query the knowledge graph (`graphify query "<question>"`, `graphify explain "<symbol>"`, `graphify path "<A>" "<B>"`) or check `graphify-out/GRAPH_REPORT.md` before manual repo exploration. Refresh with `graphify update .` after structural changes.
