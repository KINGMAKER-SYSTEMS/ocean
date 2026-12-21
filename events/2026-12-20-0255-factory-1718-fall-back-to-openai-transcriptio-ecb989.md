# Wire OpenAI transcription fallback in POST /v1/voice/stt

- worktree: factory/1718-fall-back-to-openai-transcriptio-ecb989
- date: 2026-12-20
- time: 02:55 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: ocean-daemon (#1718)
- validation: `cargo test --locked -j 4 -p ocean-daemon voice` passed (46 passed, 0 failed); `cargo clippy --locked -j 4 -p ocean-daemon -- -D warnings` clean; `cargo fmt -p ocean-daemon -- --check` clean.

Wired `POST /v1/voice/stt` (`voice_stt` / `voice_stt_inner` in `platform/ocean-os/crates/ocean-daemon/src/main.rs`) to try xAI first and fall back to OpenAI transcription (`voice_speech::transcribe_openai`, model `whisper-1`) using `ocean_providers::resolve_openai_realtime_api_key()` when the xAI key is missing or xAI returns a transport/5xx error (`SttError::warrants_fallback()`), returning 503 naming both missing credentials when neither is configured, preserving `{"text": ...}`, and logging which provider answered. Hardened upstream error sanitization in `voice_speech.rs`, updated `platform/ocean-os/crates/ocean-daemon/AGENTS.md`, and added handler-level fallback order tests in `platform/ocean-os/crates/ocean-daemon/tests/voice_speech/stt_fallback.rs`.
