# Add choice component event body builder

- worktree: factory/2502-add-choice-event-body-builder-to-1d5aab
- time: 02:46
- date: 2026-12-22
- agent: claude
- type: feat
- area: platform/ocean-os/crates/ocean-tui (shell client)
- validation: `cargo test -p ocean-tui --locked` (973 passed, 10 failed in `shell::sessions` and `shell::app` tests not touched by this change); `cargo test -p ocean-tui --locked choice_component_event_body` (3 passed); rustfmt --check on `shell/client.rs` clean.

Adds `choice_component_event_body` to `shell/client.rs`. It builds the `POST /v1/component/event` body through `component_event_body` with `event = {type: "submit", data: {selected, other?}}`. `selected` keeps its order, and `other` appears only when `Some`. Confirm builders are unchanged.
