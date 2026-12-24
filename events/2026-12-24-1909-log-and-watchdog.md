# Bring the daemon log and the watchdog up to main

- worktree: feat/log-and-watchdog
- date: 2026-12-24
- time: 19:09 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: merge
- area: ocean-os ocean-daemon (file preview, tests)
- validation: `cargo test --locked -p ocean-daemon`; `cargo test --locked -p ocean-runtime --test turn_tracing_spans`; `cargo clippy --locked -p ocean-daemon -p ocean-runtime --all-targets` (no warning in the changed files); `cargo xtask docs-check`.

Merged main with device pairing and the extension reconcile. Main now protects the daemon's own folders in the file preview itself, and also refuses hard links to files there, so this branch's smaller version of that is gone and `filesystem.rs` is main's. The log and the hang reports lie in the state folder and are covered by it. The tests that run a real daemon for extensions and for the log now share one fixture, `tests/fixture_daemon`.
