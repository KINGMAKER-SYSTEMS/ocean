# Bring the copies together with the settings, the log, the session index and the hooks

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 21:06 UTC
- agent: claude (Claude Opus 5.6)
- type: merge
- area: ocean-os ocean-daemon, ocean-cli, ocean-agent, ocean-store, docs
- validation: on Linux, `cargo test --locked` for ocean-daemon, ocean-cli, ocean-store, ocean-agent, ocean-tui, ocean-memory, ocean-observatory, ocean-hooks, ocean-longhouse, ocean-providers and ocean-core, `cargo check --locked --workspace --all-targets`, `cargo xtask docs-check`, and `cargo clippy -D warnings` for ocean-cli, ocean-store and the library of ocean-agent; on macOS, the snapshot tests of ocean-store and the tests `data`, `tell_me`, `daemon_url`, `copies`, `daemon_log` and `settings_problems`

`ocean hooks` and `ocean notify` are now two of the commands in ocean-cli, for both names of the program. `[copies]` and `ocean doctor` read `ocean.toml` through `ocean_agent::Settings`, so a mistake elsewhere in the file does not switch the second disk off, and doctor shows one line for each thing that is not in effect. Like the other sections, `[copies]` is read once at the start, so a change needs a restart, and a mistake there is only in `settings_problems`. The daemon claims its data before it opens its own log: why it does not start, for example an unfinished restore, is said in the file it was given, where the documents send people. `session-index.db` stays out of the copies, because the daemon makes it again; a test restores a copy under a real daemon and finds only the restored chats in the list and the search. The log, the reports of the watchdog and the last good settings stay out too. Another test copies the activity database while it is rewritten and checks every copy.
