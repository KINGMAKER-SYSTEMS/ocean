time: 2026-12-14 00:08 UTC
agent: codex-rt
worktree: factory/971-route-provider-turns-through-the-0c36d7
type: feature
area: Ocean OS provider routing and login hub readiness

Route eligible providers without local credentials through the configured login
hub. Keep the agent loop local, use a bounded cached health check, and honor
the agent's local fallback policy when the hub is unavailable.

Validation: `cargo test --locked -p ocean-providers hub` (6 passed),
`cargo test --locked -p ocean-agent hub_route` (1 passed),
`cargo test --locked -p ocean-protocol hub` (10 passed), and
`cargo test --locked -p ocean-daemon --bin ocean-daemon room_operator::tests`
(16 passed). Workspace formatter, targeted Clippy, and both locked Cargo
metadata resolutions passed.
