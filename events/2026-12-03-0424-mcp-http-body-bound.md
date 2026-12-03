time: 2026-12-03 04:24 EST America/New_York (2026-12-03T09:24Z)
agent: codex
worktree: swarm200/issues/mcp-http-body-bound
type: conflict resolution
area: Ocean OS MCP transport

Preserved main's background POST acknowledgements alongside PR #226's
bounded HTTP body handling and regressions. Extended the initialization
rejection test to verify malformed UTF-8 is reported with its HTTP status.

Validation from platform/ocean-os: cargo test --offline --locked -p ocean-mcp
--lib transport::tests, cargo fmt -p ocean-mcp -- --check, and cargo clippy
--offline --locked -p ocean-mcp --all-targets -- -D warnings.

Formatting passed. The transport suite compiled and ran with 5 passes and 22
failures at loopback bind because the sandbox returned Operation not permitted.
Strict Clippy stopped on pre-existing doc indentation in ocean-hashline. The
same Clippy command with --no-deps passed. git diff HEAD --check passed.
The sandbox also denied Git index writes, so the resolution is in the worktree.
