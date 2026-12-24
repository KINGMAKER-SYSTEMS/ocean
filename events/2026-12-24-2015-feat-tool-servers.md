# Tool servers: merged with the current main

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 20:15 UTC
- agent: claude (Claude Code)
- type: merge
- area: ocean-os ocean-agent, ocean-runtime, ocean-daemon guide
- validation: on Linux, `cargo test --locked -p ocean-mcp -p ocean-runtime -p ocean-agent -p ocean-daemon -p ocean-plugin -p ocean-longhouse` (3,721 pass, 5 ignored); `cargo clippy --locked -p ocean-mcp -p ocean-runtime -p ocean-plugin -p ocean-longhouse --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent --lib -- -D warnings`; `cargo check --locked --workspace --tests`; `cargo xtask docs-check`.

The branch no longer merged with main, because both sides had added neighbouring lines in four files. Main is merged in and every line of both sides stays: the module lists of ocean-agent and ocean-runtime, the imports of the agent loop and the two rules in the daemon's AGENTS.md. The count of 177 routes is still right, since main has 176.
