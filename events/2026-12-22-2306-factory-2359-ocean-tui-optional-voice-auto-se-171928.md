# Optional voice auto-send via OCEAN_VOICE_SEND

- worktree: factory/2359-ocean-tui-optional-voice-auto-se-171928
- date: 2026-12-22
- time: 23:06 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast)
- type: feature
- area: ocean-os ocean-tui shell dictation, chat, app (#2359, part of #2349)
- validation: `cargo test -p ocean-tui -- transcri voice_send`; `cargo build -p ocean-tui`.

Finished dictation can opt in to the Enter submit path. `OCEAN_VOICE_SEND` is `hold` by default (hold-to-talk sends, toggle stays in the composer), `always` sends every transcript, and `never` never sends. An open composer overlay holds the text. A running turn is steered the same way Enter steers it.
