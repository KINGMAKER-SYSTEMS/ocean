# Voice STT falls back to OpenAI transcription (#1718)

- worktree: duet/issue-1718
- date: 2026-12-19
- time: 13:40 UTC
- agent: claude-duet (claude)
- type: feature
- area: platform/ocean-os/crates/ocean-daemon

`POST /v1/voice/stt` now tries xAI first and falls back to OpenAI transcription (`whisper-1`) when no xAI key resolves or xAI fails with a transport error or 5xx. The OpenAI key comes only from `resolve_openai_realtime_api_key`. No key at all returns 503 naming both credentials; the response stays `{"text": ...}` and the answering provider is logged. The order lives in `voice_speech::transcribe_with_fallback` with injected upstream calls.

Validation: `cargo test -p ocean-daemon voice` passed (42 tests, including new request-form tests against a local fixture server and fallback-order tests). `cargo fmt --check` and `cargo xtask docs-check` passed. `cargo clippy -p ocean-daemon --all-targets -- -D warnings` is clean apart from two existing `unnecessary_cast` errors in `room_attachments.rs` that are on main and untouched here.
