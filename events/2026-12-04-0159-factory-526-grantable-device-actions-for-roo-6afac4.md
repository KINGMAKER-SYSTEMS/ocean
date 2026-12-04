time: [01:59 EST] [2026-12-04] America/New_York
agent: [codex] [factory run ocean-576-db7c0b, attempt 1]
worktree: [factory/526-grantable-device-actions-for-roo-6afac4]
type: [fix]
area: [ocean-daemon]

PR #576 review follow-up. Device actions require a durable reservation before
SSH and fall back to the daemon's persistent config directory when state paths
are unavailable. A cooldown applies across Rooms for the same requester and
grant throughout the attempt, including cancellation settlement.
Ledger scans count each reservation once when settlement rows are out of order.

Validation with the pinned Rust toolchain. The worktree's daemon formatter
passed. A scratch copy with the same locked dependency versions and cached
sources passed all 14 focused tests with
`cargo test --locked --offline -j 8 -p ocean-daemon --bin ocean-daemon device_actions::tests:: -- --test-threads=1`.
Daemon Clippy and the locked Ocean daemon, TUI, CLI, ACP and MCP build also
passed in that copy. Workspace formatting reported existing differences in
ocean-hashline, ocean-oauth and ocean-tui.
