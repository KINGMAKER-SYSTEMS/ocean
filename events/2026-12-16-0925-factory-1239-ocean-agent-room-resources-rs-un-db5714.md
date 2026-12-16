# Room resource validation helper tests (#1239)

- worktree: factory/1239-ocean-agent-room-resources-rs-un-db5714
- date: 2026-12-16
- time: 09:25 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: ocean-agent/src/room_resources.rs

Added direct unit coverage for resource ID shape and length, lexical path
normalization, JSON chunk-budget defaults and rejection, and inclusive byte
bounds. Production behavior is unchanged.

Validation: `cargo test -p ocean-agent room_resources` passed all four new
tests (22 passed overall); one existing test failed because the macOS Unix
socket path exceeded `SUN_LEN` under the required scratch directory. The
file-scoped rustfmt check passed. `cargo clippy --locked -p ocean-agent --lib
--tests -- -D warnings` stopped on existing needless-borrow lints in
`ocean-providers`.
