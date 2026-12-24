# Tool servers: one reader of ocean.toml for both changes

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 20:51 UTC
- agent: claude (Claude Code)
- type: merge
- area: ocean-os ocean-agent, ocean-mcp, ocean-daemon tool server list and health
- validation: on Linux, `cargo test --locked -p ocean-mcp -p ocean-runtime -p ocean-agent -p ocean-daemon -p ocean-plugin -p ocean-longhouse -p ocean-hooks -p ocean-cli` (3,940 pass, 5 ignored); `cargo clippy --locked -p ocean-mcp -p ocean-runtime -p ocean-plugin -p ocean-longhouse -p ocean-hooks --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent --lib -- -D warnings`; `cargo check --locked --workspace --tests`; `cargo xtask docs-check`.

The settings, the private log, the fast sessions and the shell commands of #2602 are merged in. Both sides had changed how ocean.toml is read, so there is one way now: `Settings` reads it and checks every `[[mcp.server]]` entry, and the tool servers take their entries from it at the start and before each turn. An entry that cannot be used is listed in `settings_problems` and, if its name can be used, as a server that is down and keeps its tools. A file that is not TOML leaves running servers alone. Which servers receive searches is what the start said, so a later mistake in the file cannot loosen the rule that a query is never redirected. Stop now also ends the general wait of up to 10 seconds for starting servers.
