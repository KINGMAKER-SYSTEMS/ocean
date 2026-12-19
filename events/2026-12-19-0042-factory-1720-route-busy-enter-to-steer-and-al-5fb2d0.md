# Route busy Enter to steer and Alt+Enter/Tab to queue in TUI chat (#1720)

- worktree: factory/1720-route-busy-enter-to-steer-and-al-5fb2d0
- date: 2026-12-19
- time: 00:42 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1720-5fb2d0, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo check --locked -p ocean-tui`, `cargo test --locked -p ocean-tui busy_enter` (3 passed, 0 failed), and `cargo test --locked -p ocean-tui shell::components::chat::tests` (180 passed, 0 failed) from `platform/ocean-os`; `rustfmt --edition 2021 --check` passed on all modified files.

Added `Action::Steer { text }` in `shell/action.rs` with an explicit no-op match arm in `shell/app.rs` (handling is wired in a follow-up task). Extracted `busy_enter_route(code, modifiers) -> BusyEnterRoute` in `shell/components/chat.rs` so plain Enter while busy emits `Action::Steer { text }`, while Alt+Enter and Tab keep the existing FIFO queue behavior and idle Enter behavior is unchanged. Updated the chat busy footer hint to `enter steer · alt+enter queue · esc interrupt` and added `busy_enter_*` unit tests.
