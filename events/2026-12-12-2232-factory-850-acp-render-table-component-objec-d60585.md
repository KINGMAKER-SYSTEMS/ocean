# ACP table rendering (#850)

- worktree: factory/850-acp-render-table-component-objec-d60585
- date: 2026-12-12
- time: 22:32 UTC
- agent: codex-rt (codex)
- type: fix
- area: Ocean OS ACP event and component conversion
- validation: `cargo test --locked -p ocean-acp`

Resolve object rows by column key, fall back to the header for keyless columns,
escape table pipes, and replace line endings with spaces. Cover table rendering,
the fenced JSON fallback, ACP event updates, and terminal stop reasons.
