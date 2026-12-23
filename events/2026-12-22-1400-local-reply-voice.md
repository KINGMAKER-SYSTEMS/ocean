# Let a local speech server read replies aloud

- worktree: local-reply-voice-1222
- date: 2026-12-22
- time: 14:00 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-daemon voice, ocean-agent config
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon voice_tts`; `cargo test --locked -p ocean-agent config::tests`.

`[voice.tts]` in `ocean.toml` picks who reads replies aloud: a local OpenAI-style speech server, xAI, or both in order. A server that is down hands over to the next one; one that refuses the text does not. `/health` names the voice in use. With no table, xAI speaks as before. The phone-call lane is not changed.
