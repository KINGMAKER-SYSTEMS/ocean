# Add /v1/voice/realtime/session with provider order and API fallback

- worktree: factory/1760-add-v1-voice-realtime-session-wi-8477fe
- date: 2026-12-20
- time: 21:11 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: feature
- area: ocean-daemon POST /v1/voice/realtime/session, voice_realtime, voice_realtime_codex (#1760, part of #1754)
- validation: `cargo fmt --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon -- --check`; `cargo test --locked -j 4 --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon --bin ocean-daemon voice_realtime`; `cargo test --locked -j 4 --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon --bin ocean-daemon banner_routes`; `cargo test --locked -j 4 --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon --bin ocean-daemon planner_handler`; `cargo check --locked -j 4 --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon --bin ocean-daemon`.

Wired `POST /v1/voice/realtime/session` into the daemon router and both route-summary banners. The handler validates the same conversation/planner fields as `POST /v1/voice/realtime/client-secret` plus `offer_sdp`, walks `OCEAN_VOICE_REALTIME_PROVIDERS` (default `["codex-plan","openai-api"]`), resolves `OCEAN_VOICE_REALTIME_CODEX_ACCOUNT` via `ocean_providers::provider_accounts` (binding `CODEX_HOME` for CLI homes and refusing bare Ocean auth-file backups rather than spending primary), starts the Codex app-server realtime thread with speech-only briefing instructions, relays assistant `thread/realtime/transcript/{delta,done}` notifications through the session handoff append lane, and falls back to `openai-api` (`resolve_openai_realtime_api_key` + `voice_realtime::mint_client_secret`) on `AuthOrLimit` or unavailable Codex binary while sanitizing upstream error details before logging.
