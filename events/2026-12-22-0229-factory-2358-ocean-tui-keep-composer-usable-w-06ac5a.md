# Keep composer usable while dictation transcribes

- worktree: factory/2358-ocean-tui-keep-composer-usable-w-06ac5a
- date: 2026-12-22
- time: 02:29 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high), AgentsWorld run ocean-2358-06ac5a
- type: change
- area: platform/ocean-os/crates/ocean-tui/src/shell/{action.rs,app.rs,components/chat.rs}, platform/ocean-os/crates/ocean-tui/AGENTS.md
- validation: `cargo test -p ocean-tui -- transcri dictation` (33 passed, 0 failed, 1 ignored), `cargo test -p ocean-tui -- late_capture_start` (1 passed, 0 failed), `cargo build -p ocean-tui` (ok), `cargo fmt --check` (ok)

Stops locking the chat composer once dictation capture stops and `/v1/voice/stt` is running (issue #2358 / #1704 part 1, no auto-send). Removed `DictationPhase::Inserting` and the transcribing meter/scan-bar rendering; restricted `DictationUi::replaces_composer()`, `dictation_blocks_input()`, and `dictation_is_active()` to `Starting | Recording`; added `ChatComponent::dictation_transcribing()` and rendered `transcribing… · esc cancels` (ASCII fallback via `g()`) in the chat footer while transcribing. Routed `Esc` in `App::on_crossterm` to cancel active transcription while letting other keys reach the composer. Replaced `Action::DictationTextChunk` and the word-animation task with one-step `Action::DictationInsert` using `dictation_transcript_text` (control-char stripping and whitespace collapsing), preserving UTF-8 cursor placement and neighbor spacing. Updated unit tests and `ocean-tui/AGENTS.md`.
