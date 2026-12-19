# Add POST /v1/component/event client helper and confirm payload tests (#1730)

- worktree: factory/1730-add-post-v1-component-event-clie-381c39
- date: 2026-12-19
- time: 00:41 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1730-381c39, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo fmt -- --check crates/ocean-tui/src/shell/client.rs` passed; `cargo check --locked -p ocean-tui` passed; `cargo test --locked -p ocean-tui component_event` passed (5 passed, 0 failed); `cargo clippy --locked -p ocean-tui --bin ocean-tui --tests -- -W clippy::all` exited 0 with no issues in new code.

Added `component_event_body`, `confirm_component_event_body`, `DaemonClient::post_component_event`, and `DaemonClient::post_confirm_event` in `platform/ocean-os/crates/ocean-tui/src/shell/client.rs` (with `#[allow(dead_code)]` pending caller wiring), sanitized non-2xx and transport error messages, and added unit and mock `TcpListener` tests covering the confirm JSON payload, `POST /v1/component/event` 200 handling, non-2xx (`404`/`500`) error propagation, and error sanitization.
