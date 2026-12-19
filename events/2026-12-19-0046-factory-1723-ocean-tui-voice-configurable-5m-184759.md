# ocean-tui voice: configurable 5m cap, silent/short handling, unit tests (#1723)

- worktree: factory/1723-ocean-tui-voice-configurable-5m-184759
- date: 2026-12-19
- time: 00:46 UTC
- agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high) on local (factory run ocean-1723-184759, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui shell::dictation` (8 passed, 0 failed), `cargo test --locked -p ocean-tui` (816 passed, 0 failed, 4 ignored; with `GIT_CEILING_DIRECTORIES` isolating `.factory-scratch/tmp` from the worktree `.git`), `cargo check --locked -p ocean-tui` (exit 0), `cargo fmt --check -p ocean-tui` (exit 0), and `cargo clippy --locked -p ocean-tui --bin ocean-tui --tests` (0 warnings in `dictation.rs`).

Replaced the hardcoded 30s dictation capture cap in `shell/dictation.rs` with `DEFAULT_MAX_CAPTURE_SECS = 300` (5 minutes) and `OCEAN_DICTATION_MAX_SECS` parsing via `max_capture_secs_from` / `max_capture_secs` (falling back to 300s on invalid/zero values and clamping excessive values to 3600s). Avoided preallocating the full 5-minute buffer in macOS `capture()`, extracted cross-platform `finalize_capture` + `pcm_rms` to retain & encode cap-hit captures (including truncation without discard) and reject too-short (<120 ms), empty, and near-silent captures with `"didn't catch that"`, aligned empty-transcript strings in `shell/client.rs` and `shell/app.rs` to `"didn't catch that"`, updated `crates/ocean-tui/AGENTS.md`, and added unit tests covering env parsing, cap-hit retention/truncation, and too-short/empty/silent rejection.
