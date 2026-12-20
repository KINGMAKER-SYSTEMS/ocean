# Clarify the daemon's xAI transcription boundary

- worktree: factory/1766-document-install-whisper-server-f819ff
- date: 2026-12-20
- time: 04:29 EST
- agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
- type: docs
- area: ocean-os voice documentation (#1766 review repair)
- validation: `(cd platform/ocean-os && cargo xtask docs-check)` passed (32 packages, 185 active Markdown files, 284 local links); `git diff --check` passed. Source review of `voice_stt` in `crates/ocean-daemon/src/main.rs` confirmed the documented credential requirement and transcription path.

Accepted the duplicated review finding once. The operator guide now explicitly
states that the current daemon ignores `voice.stt.local_url`, sends audio to xAI,
and returns HTTP 503 without an xAI credential. The installer URL is described
as a configuration hint, not a working local-only daemon route. Updated the
owning documentation contract to preserve this warning. No runtime code, daemon
template warnings, live installation, or launchd state changed.
