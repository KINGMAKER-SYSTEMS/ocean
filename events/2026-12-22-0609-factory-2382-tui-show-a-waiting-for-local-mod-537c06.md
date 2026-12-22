# TUI: show a waiting for local model status on provider_waiting

- worktree: factory/2382-tui-show-a-waiting-for-local-mod-537c06
- date: 2026-12-22
- time: 0609 UTC
- agent: claude (claude sonnet)
- type: feat
- area: ocean-os ocean-tui chat (#2382)
- validation: `cargo test --locked -p ocean-tui shell::components::chat::tests::` (223 passed); `rustfmt --edition 2021 --check` on chat.rs.

The TUI chat status row now shows `waiting for local model (<phase>, <N>s[, ahead: <bucket>])` while a local-route turn waits on `ProviderWaiting`. It is transient status, not a transcript card; it clears on the next text or thinking delta, on turn start and turn finish, and yields to a reconnect notice.
