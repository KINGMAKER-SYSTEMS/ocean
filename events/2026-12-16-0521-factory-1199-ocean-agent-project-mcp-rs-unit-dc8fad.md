time: 2026-12-16 05:21 UTC
agent: codex-rt (codex)
worktree: factory/1199-ocean-agent-project-mcp-rs-unit-dc8fad
type: test
area: ocean-agent project MCP validation

Added direct tests for reserved and malformed credential names, allowed keys,
literal text, paths, URLs, NUL bytes and expansion markers. Runtime behavior
is unchanged.

Validation: `cargo test -p ocean-agent project_mcp` passed all five tests.
`rustfmt --edition 2021 --check crates/ocean-agent/src/project_mcp.rs` passed.
