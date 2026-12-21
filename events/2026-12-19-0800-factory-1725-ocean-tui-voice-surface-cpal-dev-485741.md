# Surface cpal device name and macOS mic permission fix (#1725)

worktree: factory/1725-ocean-tui-voice-surface-cpal-dev-485741
date: 2026-12-19
time: 08:00 UTC
agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
type: fix
area: Ocean OS / ocean-tui dictation

Dictation microphone errors now name the input device and tell the user to grant
Microphone access to their terminal app. `DictationCaptured` errors are shown
verbatim instead of passing through `errfmt::humanize`.

Validation: `cargo test --locked -p ocean-tui shell::dictation` (10 passed),
`cargo test --locked -p ocean-tui dictation_capture_error` (1 passed),
`cargo check --locked -p ocean-tui`, `cargo fmt --check`.
