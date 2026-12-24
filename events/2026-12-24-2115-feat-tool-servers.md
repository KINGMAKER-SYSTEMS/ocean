# Tool servers: a removed server stays away after a restart

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 21:15 UTC
- agent: claude (Claude Code)
- type: bug-report
- area: ocean-os ocean-agent settings and tool servers
- validation: on Linux, `cargo test --locked -p ocean-agent -p ocean-daemon -p ocean-cli` (2,606 pass, 3 ignored); `cargo clippy --locked -p ocean-agent --lib -- -D warnings`; `cargo check --locked --workspace --tests`; `cargo xtask docs-check`.

The tool servers follow ocean.toml before each turn, but the last good copy of the file was written only when the daemon started. After a restart with a file that is not TOML, that older copy could bring back a server or a tool that the owner had already taken out. Now each turn that can read the file renews the copy, through the same function as the start (`Settings::load_and_keep`), so the copy is never older than the tool servers in effect. A test starts with two servers, removes one, breaks the file and starts again.
