# Voice STT config surface (#1782)

- worktree: factory/1782-add-voice-stt-section-to-ocean-a-b45b76
- date: 2026-12-19
- time: 06:38 UTC
- agent: ocean-luna (Ocean openai-codex/gpt-6-luna) on studio (factory run ocean-1782-b45b76, attempt 1)
- type: feature
- area: platform/ocean-os/crates/ocean-agent configuration
- validation: `cargo test -p ocean-agent config::tests` passed (18 passed); `cargo fmt -p ocean-agent` applied formatting.

Added optional typed `[voice.stt]` configuration, provider-presence-aware defaults and validation, public exports, and config tests. Absent voice config remains unset.
