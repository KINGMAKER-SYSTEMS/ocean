# Persist exact admitted turn identities (#654)

- date: 2026-12-11
- time: 07:37 UTC
- worktree: factory/654-persist-exact-admitted-turn-iden-24408f
- agent: codex-rt (codex)
- type: feature
- area: platform/ocean-os/crates/ocean-agent, ocean-core

Persist optional latest-turn identity and acceptance checkpoint under the session
lease; terminalize only the matching unfinished turn. Explicit startup-only
reconciliation preserves transcripts and marks abandoned running turns interrupted.
Legacy sessions remain markerless. No daemon startup, route, or Room changes.

## Validation

- `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery`: 2 passed.
- `cargo test --locked -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply`: 1 passed.
- `cargo check --locked -p ocean-daemon --tests`: passed.
- `cargo fmt -p ocean-agent -p ocean-core -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-core -p ocean-agent --lib`: passed with warnings.
