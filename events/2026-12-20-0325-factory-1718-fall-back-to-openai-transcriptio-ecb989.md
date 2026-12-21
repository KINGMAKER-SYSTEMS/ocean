# Address Codex review findings for bounded STT credential lookup and shared deadline

- worktree: factory/1718-fall-back-to-openai-transcriptio-ecb989
- date: 2026-12-20
- time: 03:25 EST
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
- type: fix
- area: ocean-daemon (#1718)
- validation: `cargo test --locked -j 4 -p ocean-daemon voice -- --test-threads=1` (52 passed, 0 failed); `cargo test --locked -j 4 -p ocean-daemon stt -- --test-threads=1` (25 passed, 0 failed); `cargo clippy --locked -j 4 -p ocean-daemon -- -D warnings` clean; `cargo fmt -p ocean-daemon -- --check` clean.

Fixed both Codex P2 review findings: (1) added bounded single-flight auth-file credential resolvers (`startup::resolve_xai_stt_key_bounded` / `resolve_openai_stt_key_bounded`, sharing `STT_READ_PERMIT` and `STT_READINESS_TIMEOUT` with env fast paths) and wired `voice_stt` to use them so a stalled auth filesystem never blocks a Tokio worker and still falls back to an OpenAI Realtime env key; (2) enforced a shared deadline across xAI and OpenAI attempts in `voice_stt_inner` via `voice_speech::STT_TOTAL_TIMEOUT` (95s) and `STT_ATTEMPT_TIMEOUT` (55s) so fallback has >= 40s after a full xAI timeout while leaving 25s headroom inside Surface proxy's 120s `JSON_FORWARD_TIMEOUT`. Added regression tests in `tests/voice_speech/stt_fallback.rs` and updated `platform/ocean-os/crates/ocean-daemon/AGENTS.md`.
