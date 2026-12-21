# Voice dictation footer REC timer, level bar, and 10s cap warning (#1726)

worktree: factory/1726-ocean-tui-voice-show-footer-rec-6840e8
date: 2026-12-19
time: 10:15 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
type: feature
area: Ocean OS / ocean-tui

Added a read-only `ChatComponent::dictation_recording_state()` accessor and
a 10-second capture-cap amber warning countdown in `draw_dictation`, wired
active recording state into `App::status_data()`, and added a rank-1
`RecordingStatus` footer segment (`● REC M:SS` + 6-cell level bar, switching
to `Tone::Warn` with a `· Ns left` countdown within 10s of the capture cap)
in `shell/status.rs` with ASCII-safe glyph fallbacks. Updated
`platform/ocean-os/crates/ocean-tui/AGENTS.md` and added unit tests across
`status.rs`, `chat.rs`, and `app.rs`.

Validation: `rustfmt --edition 2021 --check` passed on all modified Rust files;
`cargo check --locked -j 6 -p ocean-tui` passed; `cargo test --locked -j 6 -p ocean-tui shell::status`
(13 passed), `cargo test --locked -j 6 -p ocean-tui dictation` (17 passed),
and `cargo test --locked -j 6 -p ocean-tui footer_shows_rec` (1 passed) all
passed. `cargo clippy --locked -j 6 -p ocean-tui --all-targets` reported zero
diagnostics in modified files.
