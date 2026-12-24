# Tool servers connect side by side and come back by themselves

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 18:35 UTC
- agent: claude (Claude Code)
- type: feature-request
- area: ocean-os ocean-mcp, ocean-agent, ocean-daemon route
- validation: `cargo test --locked -p ocean-mcp -p ocean-agent -p ocean-daemon`; `cargo clippy --locked -p ocean-mcp --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent --lib -- -D warnings`; `cargo check --locked --workspace --tests`; `cargo xtask docs-check`.

The configured MCP servers connected once, one after another, before the daemon served anything, and one that was down stayed empty until a restart. Now `ocean_mcp::McpServers` is the one provider for all of them. Each server has a task of its own that connects in the background, keeps the tool list fresh and connects again after 1 second, doubling to 5 minutes. A turn waits up to 5 seconds for a server that is still starting. A server that is down keeps its tools with the same text in the same order, so the cached prompt of a running chat stays as it is; a call then says why it did not run, and no call is ever repeated. `web_search` takes its servers from the same place.

A changed `ocean.toml` counts from the next turn, and a bad entry is refused by itself instead of spoiling the whole file. New settings are `url`, `headers` with values from `tools.env`, `tools` and `deny_tools`. A server program gets a basic environment and the variables its `env` names, and no longer the whole environment of the daemon. `GET /v1/mcp/servers` shows each server's state, reason, next try and tools.

The sign-in settings (`client_id`, `scopes`, `callback_port`) come with the sign-in itself; until then a server that answers 401 is shown as `needs_sign_in`.
