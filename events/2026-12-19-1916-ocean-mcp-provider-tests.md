# Cover project MCP connection launch failures (#1916)

- worktree: factory/1916-ocean-mcp-provider-rs-unit-test-0df4cd
- date: 2026-12-19
- time: 12:41 EST
- agent: codex
- type: test
- area: Ocean MCP provider
- validation: `cargo fmt -p ocean-mcp -- --check`; `cargo test -p ocean-mcp provider::` (28 passed); `cargo clippy --locked -p ocean-mcp --all-targets -- -D warnings`

Added direct provider tests proving pre-cancelled project connections fail before
spawning a command and nonexistent commands return an error within two seconds.
