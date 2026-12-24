# `ocean restore` and `ocean doctor`, in one program called ocean

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 18:12 UTC
- agent: claude (Claude Opus 5.6)
- type: feature
- area: ocean-os ocean-cli, ocean-tui, ocean-store, ocean-daemon
- validation: on Linux, `cargo test --locked` for ocean-store, ocean-cli, ocean-tui, ocean-memory, ocean-longhouse and ocean-daemon, `cargo clippy` for ocean-store, ocean-cli and ocean-providers, `cargo check --locked --workspace` and `cargo xtask docs-check`; on macOS, the tests of the copies, the restore and the doctor.

Ocean had copies of its data, but putting one back was a list of shell commands, and no command said what is wrong. The commands of `ocean-rs` are now a library that `ocean` runs too: with a known command it runs that, without one the terminal opens as before. `ocean restore` lists the copies, checks every byte of one and unpacks it into a new folder. With `--use` and a typed yes it takes the place of the present data, which moves to `replaced-<time>` and is never deleted. A restore that was cut off is finished by the next run, and until then neither a daemon nor a copy starts. `ocean doctor` prints one line per check with the fix, works without a daemon and shows no secret. The list of what is copied, the paths of the data and its lock moved from the daemon to ocean-store, so that both programs use the same ones. The test with a real daemon now loses its data in the middle of a turn, runs `ocean restore --use` and sees the turn finish.
