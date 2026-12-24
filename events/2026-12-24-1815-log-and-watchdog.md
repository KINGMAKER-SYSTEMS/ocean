# Correct the daemon log and the watchdog after review

- worktree: feat/log-and-watchdog
- date: 2026-12-24
- time: 18:15 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: review
- area: ocean-os ocean-daemon (log, watchdog, file preview), ocean-surface (docs)
- validation: `cargo test --locked -p ocean-daemon`; the `watchdog::` tests 60 times in a row on Linux; `cargo clippy --locked -p ocean-daemon --all-targets` (no warning in the changed files); `cargo xtask docs-check`; each new check fails when its fix is taken out.

The file preview routes now refuse the daemon's state folder, so its log and its hang reports are not served. A `/health` check that panics counts as a missing answer; before, it switched the watchdog off. A daemon with `OCEAN_UNSUPERVISED=1` still writes to the file it was given, but makes it private. A turn whose task panicked logs the code `agent_turn_failed` too. The report test waits until its thread has its name, which it did not on Linux, and the log test checks that the old text is gone when full files cannot be kept. The guides say where the reason for a failed start is, that a daemon which accepts no connections is not noticed, and that daemons with one state folder share the log.
