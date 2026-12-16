# Rooms show viewer-local message times (#1156)

worktree: factory/1156-surface-rooms-show-message-times-2a49a4
date: 2026-12-15
time: 19:55 EST
agent: codex-rt (codex) on maj
type: fix
area: Ocean Surface Rooms

Use the browser offset at each message instant for clocks, grouping and day
separators. Compare with the browser’s local date for Today and Yesterday.
Keep wire timestamps intact for accessibility and pass malformed input through.

Validation passed in apps/ocean-surface with 27 focused tests, including
03:30 UTC rolling back to 22:30 the previous day at −300 minutes.

- `cargo test -p ocean-surface-ui --bin ocean-surface-ui -- rooms_workspace::format room_messages::tests`
- `cargo +1.97.1 check --locked -p ocean-surface-ui --target wasm32-unknown-unknown`
- `rustfmt --edition 2021 --check` on both changed Rust files
