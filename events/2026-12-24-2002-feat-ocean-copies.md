# Bring the copies together with the approvals, client texts and update schedule

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 20:02 UTC
- agent: claude (Claude Opus 5.6)
- type: merge
- area: ocean-os ocean-cli, ocean-agent, ocean-longhouse, docs
- validation: on Linux, `cargo test --locked` for ocean-store, ocean-cli, ocean-providers, ocean-longhouse, ocean-core, ocean-agent, ocean-memory, ocean-tui and ocean-daemon, `cargo check --locked --workspace --all-targets`, `cargo xtask docs-check`, and `cargo clippy -D warnings` for ocean-store, ocean-cli, ocean-providers, ocean-longhouse, ocean-core and the library of ocean-agent; on macOS, the tests of ocean-cli and ocean-store.

The questions of `ocean-rs prompt` about calls that need a person now live in `commands/prompt.rs`, so `ocean prompt` asks in the same way. Client texts come from the table in ocean-core, and their files from the config folder in use, so the older code for that is gone and the list of what a copy holds stays the same. Skills are read from the config folder in use too; before, they came from `~/.config/ocean-rs/skills` whatever `OCEAN_CONFIG_DIR` said. When `ocean restore` finds no copy, it names the folders with copies of other config folders. The update schedule starts a daemon that does not run, so `docs/OPERATIONS.md` now disables the daemon's job before a restore and enables it afterwards. The test of the daemon URL failed on macOS, where a connection takes over the non-blocking setting of its listener; it now turns that off.
