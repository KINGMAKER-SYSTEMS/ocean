# Unknown names in an agent tool list refuse the turn (#2514)

- Date/time: 2026-12-22 21:00
- Agent: claude (claude-sonnet)
- Branch/ref (worktree): factory/2514-refuse-agent-turns-whose-tool-li-33de0f
- Type: fix
- Area: ocean-agent, ocean-daemon, ocean-cli
- A `tools` list naming an unavailable tool now refuses the turn, naming the agent and tool; it no longer widens to the full toolset or drops names silently.
- Built-ins gated by surface or workspace (`lsp`, `hashline_edit`, `ast_*`) and room-owned names on room turns are absent but not treated as unknown.
- Validation: `cargo test -p ocean-agent` (563 passed, 1 failed: browser test needs `OCEAN_MODEL`, passes with it); `cargo test -p ocean-daemon --bin ocean-daemon unknown_tool` (2 passed); `cargo test -p ocean-cli --bin ocean-rs agents_lint` (1 passed).
