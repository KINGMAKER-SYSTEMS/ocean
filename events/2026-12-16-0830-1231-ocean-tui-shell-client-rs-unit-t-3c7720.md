# TUI SSE and route helper tests (#1231)

- worktree: factory/1231-ocean-tui-shell-client-rs-unit-t-3c7720
- date: 2026-12-16
- time: 08:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: ocean-tui/src/shell/client.rs

Added direct tests for parse_sse_id, parse_sse_data, bare_id_names_local_route
and catalog_thinking_level. Production code is unchanged.

Validation: `cargo test --locked -p ocean-tui client` passed.
