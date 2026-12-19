# InterruptAndSend action, chat keybindings, transcript marker (#1727)

- worktree: factory/1727-add-interruptandsend-action-chat-298adc
- date: 2026-12-19
- time: 00:49 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5) on studio (factory run ocean-1727-298adc, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test -p ocean-tui --bin ocean-tui shell::components::chat` from `platform/ocean-os` (184 passed, 0 failed); `cargo check -p ocean-tui` clean.

Adds `Action::InterruptAndSend { prompt }`, busy-composer `Ctrl+Enter`/`Esc` handling in `ChatComponent::handle_key`, `Turn::InterruptedSent` rendering, and `ChatComponent::begin_interrupt_send_submission`. `Action::InterruptTurn` is unchanged. `App` wiring is a follow-up.
