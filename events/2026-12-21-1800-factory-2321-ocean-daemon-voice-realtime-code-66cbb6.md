# Unit-test realtime codex from_message, resolve_bin and check_version

- worktree: factory/2321-ocean-daemon-voice-realtime-code-66cbb6
- date: 2026-12-21
- time: 18:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon/src/voice_realtime_codex_tests.rs
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_realtime_codex` (14 passed, incl. 3 new); rustfmt clean.

Added direct tests for `RealtimeNotification::from_message`, `resolve_bin` and `check_version` (stdout, stderr fallback, non-zero exit, version below gate). A missing `params` key on `thread/realtime/closed` is pinned as `Err(Error::Other)`, since Null cannot deserialize into `Closed`. No production code changed.
