date: 2026-12-19
time: 20:40 UTC
worktree: factory/1989-ocean-store-room-profile-rs-unit-d839db
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-store

Added unit tests for ToolRefKind::parse: as_str and serde round-trip for every variant, and rejection of "MCP", "", " mcp" and "tool" (#1989).

validation: `cargo test -p ocean-store room_profile::` run; rustfmt check on the file.
