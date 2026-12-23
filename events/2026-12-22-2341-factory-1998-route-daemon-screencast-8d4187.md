# Route daemon screencast and input per session

- worktree: factory/1998-route-daemon-screencast-input-pe-8d4187
- date: 2026-12-22
- time: 23:41 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast)
- type: feature
- area: ocean-os ocean-daemon ocean-runtime browser (#1998)
- validation: from `platform/ocean-os`, `cargo test --locked -p ocean-daemon --bin ocean-daemon --features legacy-chromium browser_stream` (16 passed); `cargo test --locked -p ocean-daemon --bin ocean-daemon browser_stream` (4 passed); `cargo test --locked -p ocean-runtime --features legacy-chromium --test browser_isolation` (1 passed); `cargo test --locked -p ocean-daemon --bin ocean-daemon graceful_shutdown_completes_with_live_sse_connection` with and without `legacy-chromium` (passed). `cargo clippy --locked -p ocean-daemon --features legacy-chromium -- -D warnings` fails on two pre-existing `unnecessary_cast` notes in `room_attachments.rs` (lines 854 and 1009); the files in this change are clean. `rustfmt --edition 2021 --check` on the five touched Rust files is clean.

`GET /v1/browser/screencast` and `POST /v1/browser/input` take an optional `session_id` and attach only to that session's live Chrome profile. Omitting it follows the active session, or the shared profile while agents still share one Chrome. The daemon reaps idle session browsers until shutdown and closes them on graceful exit. A headless integration test checks concurrent tab isolation and temp-profile cleanup.
