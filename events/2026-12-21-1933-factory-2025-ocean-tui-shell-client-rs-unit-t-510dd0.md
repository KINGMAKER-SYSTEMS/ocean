# Unit-test component_event_body and ModelEntry::offers_thinking_level

- worktree: factory/2025-ocean-tui-shell-client-rs-unit-t-510dd0
- date: 2026-12-21
- time: 19:33 local
- agent: claude (claude-haiku-5-5), AgentsWorld run ocean-2025-510dd0
- type: test
- area: platform/ocean-os/crates/ocean-tui/src/shell/client.rs (tests module)
- validation: `cargo test -p ocean-tui shell::client::` passed, 52 passed, 0 failed, 1 ignored (pre-existing `live_turn_streams_events`).

Adds three tests to the existing `shell::client` tests module. `component_event_body_has_exact_keys_and_passes_event_through` checks the body has exactly `session_id`, `component_id`, `event`, with the session id in string form and the event unchanged. Three `offers_thinking_level` tests cover listed levels, an empty `effort_levels` catalog, and unknown names such as `turbo`. No product code changed.
