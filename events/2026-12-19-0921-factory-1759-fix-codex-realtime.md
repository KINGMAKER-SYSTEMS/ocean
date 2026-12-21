worktree: factory/1759-add-codex-app-server-realtime-cl-81023c
Date: 2026-12-19
Time: 09:21 UTC
Agent: ocean-antigravity
Type: bugfix
Area: ocean-daemon experimental Codex realtime client
Validation: `cargo test --locked -p ocean-daemon voice_realtime_codex`

Fixed `voice_realtime_codex` SDP round-trip timeout, `transport.webrtc.sdp` wire serialization, Codex version parsing, notification buffering/parsing, and split unit tests into `voice_realtime_codex_tests.rs` exercising `Client::spawn()` against a scripted mock app-server via `OCEAN_CODEX_APP_SERVER_BIN`.
