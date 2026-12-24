# Warn in ocean doctor when the updater waits for disk space

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 20:09 UTC
- agent: claude (Claude Opus 5.6)
- type: review
- area: ocean-os ocean-cli
- validation: on Linux, `cargo test --locked` for ocean-store, ocean-cli, ocean-providers, ocean-longhouse, ocean-core, ocean-agent, ocean-memory, ocean-tui and ocean-daemon, `cargo xtask docs-check`, and `cargo clippy -D warnings` for ocean-store, ocean-cli, ocean-providers, ocean-longhouse, ocean-core and the library of ocean-agent

With less than 10 GB free, the updater builds nothing and records `skip` with the reason `disk-low`. `ocean doctor` showed that as `ok`, and its disk check warns only below 5 GB, so nothing said why Ocean stayed old. The `updater` line is now a warning that names the disk as the reason.
