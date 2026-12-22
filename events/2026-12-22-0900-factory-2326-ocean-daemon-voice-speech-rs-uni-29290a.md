# Pin build_stt_form's exact xAI multipart fields

- worktree: factory/2326-ocean-daemon-voice-speech-rs-uni-29290a
- date: 2026-12-22
- time: 09:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon/src/voice_speech.rs, tests/voice_speech/xai_form.rs
- validation: `cargo test --locked -p ocean-daemon --lib xai_form`

New xai_form tests call build_stt_form for Wav, WebM and empty audio, post the form through stt_post to a local fixture, and assert the file part (name, filename, MIME, bytes), the model/language/response_format fields, and that an empty api_key sends no Authorization header.
