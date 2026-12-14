# Issue #1017 — preload review corrections

- worktree: `factory/1017-add-post-v1-models-load-that-pre-71d1b0`
- date: 2026-12-14
- time: 02:02 UTC
- agent: ocean-codex
- type: fix
- area: `platform/ocean-os/crates/ocean-daemon`
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load` (10 passed); `cargo fmt --all -- --check` (passed); `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps` (passed with existing warnings); `git diff --check` (passed).

Addressed both distinct review findings (each was supplied twice): normalize
configured endpoint bases before listing/native URL resolution, and require a
final Ollama `done: true` before reporting successful background completion.
Regression coverage includes local/mesh trailing slashes, empty/HTML/incomplete
responses, valid JSON/NDJSON completion and streamed errors. Provider errors are
redacted before truncation/logging; transport and malformed-response diagnostics
never echo untrusted response text or URLs. Updated the owning daemon devlog.
