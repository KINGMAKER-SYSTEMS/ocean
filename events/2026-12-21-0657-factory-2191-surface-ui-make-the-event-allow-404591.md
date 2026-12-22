# Surface UI event allow-list test reads daemon event_adapter.rs

- worktree: factory/2191-surface-ui-make-the-event-allow-404591
- time: 06:57
- date: 2026-12-21
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui (daemon.rs)
- issue: KINGMAKER-SYSTEMS/ocean#2191

## Change

Replaced the hand-typed `expected_daemon_names` array in
`daemon::tests::agent_event_names_map_to_real_variants` with a parser that reads
`agent_event_type_name` directly from
`platform/ocean-os/crates/ocean-daemon/src/event_adapter.rs` via
`CARGO_MANIFEST_DIR`. Every daemon-emitted event name must now appear in either
`AGENT_EVENT_NAMES` or `DELIBERATELY_UNSUBSCRIBED_DAEMON_EVENTS` (with a
non-empty one-line reason, no overlap, no duplicates, and no dead/stale entries).

`model_rerouted` and `account_switched` are already subscribed in
`AGENT_EVENT_NAMES` (landed in #2192). The three currently unsubscribed daemon
events (`provider_retrying`, `session_config_changed`, `slack_canvas`) are
recorded in `DELIBERATELY_UNSUBSCRIBED_DAEMON_EVENTS` with one-line reasons.
Added `daemon_event_allow_list_rejects_unlisted_daemon_arm` to lock the failure
path on an injected fake arm, overlaps, and blank reasons.

## Validation

- Red proof: temporarily added `AgentTurnEvent::FakeUnhandledEvent { .. } => "fake_unhandled_event"` to `platform/ocean-os/crates/ocean-daemon/src/event_adapter.rs`, confirmed `agent_event_names_map_to_real_variants` failed naming `["fake_unhandled_event"]`, then reverted `event_adapter.rs`.
- `cargo fmt --check` (in `apps/ocean-surface`): pass.
- `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui`: 1261 passed, 0 failed.
- `cargo clippy --locked -p ocean-surface-ui --target wasm32-unknown-unknown -- -D warnings`: pass.
- `cargo clippy --locked -p ocean-surface-ui --bin ocean-surface-ui --tests`: no warnings in changed lines.
