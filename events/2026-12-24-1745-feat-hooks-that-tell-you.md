# One bad setting no longer switches the other settings off

- worktree: feat/hooks-that-tell-you
- date: 2026-12-24
- time: 17:45 UTC
- agent: claude (opus 5.6)
- type: fix
- area: ocean-os ocean-agent ocean-hooks ocean-daemon docs
- validation: `cargo test --locked -p ocean-hooks -p ocean-agent -p ocean-daemon`; `cargo test --locked -p ocean-daemon --features legacy-chromium --bin ocean-daemon browser_stream`; `cargo clippy --locked -p ocean-hooks -p ocean-agent -- -D warnings`; `cargo xtask docs-check` (Linux)

One zero in `ocean.toml` used to drop every hook, tool server and trusted project. `Settings::load` now replaces `DaemonConfig::load` and `DeleteGuardSection::load`. It never fails: it reads each section, and each entry of a list, on its own. What it cannot use is left out, logged and listed in `/health` as `settings_problems` with its section, line and reason, and never with what the file says. A broken section is off instead of back at its default, and no mistake approves a project. For a file that is not TOML the daemon uses the last good copy from its state folder, without that copy's project approvals. A hook entry with `on_failure = "block"` that is not in effect refuses every turn with `policy_hook_broken` before any model or tool runs; the daemon records that turn as failed. `settings_file` changes one named entry of the file, keeps the comments, and refuses an edit that would not work; the coming `ocean mcp` and `ocean hooks` commands use it.
