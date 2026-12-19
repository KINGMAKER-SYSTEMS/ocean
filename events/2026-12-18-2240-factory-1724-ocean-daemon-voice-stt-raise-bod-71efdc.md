# Raise voice_stt body limit for 5-minute WAV uploads (#1724)

- worktree: factory/1724-ocean-daemon-voice-stt-raise-bod-71efdc
- date: 2026-12-18
- time: 22:40 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5) on rt-server-1 (factory run ocean-1724-71efdc, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon voice_stt` and `cargo check --locked -p ocean-daemon` from `platform/ocean-os`.

`POST /v1/voice/stt` now carries a `DefaultBodyLimit` of `MAX_STT_AUDIO_BYTES` (12 MiB) instead of Axum's 2 MiB default, so 5-minute 16 kHz mono WAV dictation uploads are accepted; larger bodies still get 413.
