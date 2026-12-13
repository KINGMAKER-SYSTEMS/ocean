time: 2026-12-13 14:57 EST
agent: codex (codex)
worktree: factory/959-ocean-heartbeat-print-launchd-wr-ec8ee9
type: fix
area: Ocean heartbeat launchd output

Escape XML metacharacters in every string interpolated into generated launchd
plists. Add regression coverage for special characters in labels, executable
paths, config paths, daemon URLs, and log paths.

Validation: `cargo fmt -p ocean-heartbeat -- --check`,
`cargo test -p ocean-heartbeat` (4 passed), and
`cargo clippy -p ocean-heartbeat --all-targets -- -D warnings` passed.
