# Keep the daemon log private and limited, and end a daemon that hangs

- worktree: feat/log-and-watchdog
- date: 2026-12-24
- time: 00:33 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: feature-request
- area: ocean-os ocean-daemon (log, watchdog)
- validation: `cargo test --locked -p ocean-daemon`; `cargo test --locked -p ocean-runtime --test turn_tracing_spans`; `cargo clippy --locked -p ocean-daemon -p ocean-runtime --all-targets` (no warning in the changed files); `cargo xtask docs-check`; real daemons hung on purpose under `systemd --user` on Linux and with a stand-in for `launchctl` on macOS.

The log file that a supervisor gives the daemon could be read by every account and never ended, and a daemon that hung without exiting stayed down. If its output is a file, the daemon now keeps `daemon.log` in its state folder instead: for its owner only, 20 MB, with five full files (`daemon_log.rs`). The start and end lines of every span are gone; a finished turn leaves one line, whichever route started it (`turn_log.rs`). A thread outside the runtime (`watchdog.rs`) looks every 30 seconds whether the daemon answered its own `/health`. After four misses in a row it saves what each thread is doing and exits with code 75, so that the supervisor starts a new daemon. Every doubt speaks against that: a computer that slept or is overloaded, a supervisor that does not confirm this process and its restart, or three restarts within the hour. `OCEAN_WATCHDOG=off` turns it off, and `OCEAN_UNSUPERVISED=1` keeps both away.
