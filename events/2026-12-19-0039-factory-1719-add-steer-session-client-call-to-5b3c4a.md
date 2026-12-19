# Add steer_session client call to ocean-tui daemon client (#1719)

- worktree: factory/1719-add-steer-session-client-call-to-5b3c4a
- date: 2026-12-19
- time: 00:39 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5) on local (factory run ocean-1719-5b3c4a, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui steer_` from `platform/ocean-os` (8 passed, 0 failed). `cargo check --locked -p ocean-tui` clean with no warnings.

`DaemonClient::steer_session` POSTs `{"text": ...}` to `/v1/agent/sessions/{id}/steer` and returns the `steer_id` from the 202 body. The pure `classify_steer_response` maps status and body to `SteerError`: 404 to `Unsupported`, 409 `no_active_turn` to `NoActiveTurn`, 429 `steering_full` to `Full`, 413 to `TooLong`, 400 and other statuses to `Rejected`, and transport failures to `Transport`. No caller is wired in; the new items carry `allow(dead_code)` until the chat change lands.
