# Security Policy

## Reporting a vulnerability

Report security issues privately to the maintainers. Use **Report a vulnerability** on the [repository's Security tab](https://github.com/RegieSanJuan/snap-cli/security) if available. Otherwise, contact the repository owner through a private channel to arrange disclosure. Keep vulnerability details out of public issues and pull requests while the maintainers investigate.

Include the affected commit or version, operating system, expected and observed behavior, and the likely impact. Redact credentials, cookies, tokens, and private URLs from any attachments.

## Browser and session security

The workspace bootstrap provides help and version output. The browser milestone defines these requirements for the daemon and browser commands.

- Keep IPC local and user-scoped. On Unix, use a `0700` session directory, a `0600` socket, and peer credential checks. On Windows, restrict the named pipe to the current user's SID and reject remote clients. Authenticate each session with a 128-bit token.
- Keep Chromium's sandbox enabled by default. Disabling it requires `SNAP_NO_SANDBOX=1` and emits a warning to stderr.
- Mask password field values as `••••` in snapshots and receipts. Use `fill <target> -` to read sensitive values from stdin and keep them out of process arguments.
