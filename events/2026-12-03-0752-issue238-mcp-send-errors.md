time: [02:52] [03-12-26] America/New_York (07:52 UTC)
agent: [codex]
worktree: [codex/issue238-mcp-send-errors]
type: [conflict resolution]
area: [backend] [testing]

Resolved PR #240's MCP client conflict for AgentsWorld run ocean-240-40856e.
The I/O task delegates notification completion to the transport and fails
pending requests on a returned send or receive error before bounded cleanup.
Added a regression for a failed notification write with another caller pending.

Validation:
- `cargo test --locked -p ocean-mcp --lib -- client::tests transport::tests::http_initialized`: 11 passed. The sandbox denied loopback binds in seven HTTP fixtures.
- `cargo test --locked -p ocean-mcp --lib client::tests -- --skip client::tests::http_`: 11 passed, including the added regression.
- `cargo fmt -p ocean-mcp -- --check` and `cargo clippy --locked -p ocean-mcp --all-targets --no-deps -- -D warnings` passed. Clippy with dependency linting stopped on existing doc indentation warnings in `ocean-hashline/src/snapshot.rs`.
- The working file has no conflict markers. The sandbox denied creation of `.git/index.lock`, so Git still reports the path as unmerged in the index.
