# Shared interactive-session rule in ocean-core (#1712)

- worktree: factory/1712-classify-interactive-sessions-wi-27d9cb
- date: 2026-12-18
- time: 19:55 UTC
- agent: ocean-glm (Ocean glm/glm-5.4) on maj (factory run ocean-1712-27d9cb, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-core, platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-core -p ocean-tui` from `platform/ocean-os` (75 + 815 passed, 0 failed). `cargo fmt -p ocean-core -p ocean-tui -- --check` clean; `cargo clippy --locked -p ocean-core -p ocean-tui --bin ocean-tui -- -W clippy::all` reports no warnings in the touched files.

`ocean_core::is_interactive_session(client_type, user_messages, cwd)` is now the one classification rule: allow-listed client types (`tui`, `surface-*`, `cli`, `leo-voice`, `acp-zed`) are interactive; a missing `client_type` is interactive only with at least 2 real user messages; any cwd whose path components contain `factory/worktrees` is headless regardless of client or history; every other string (`factory`, `factory-console`, workers, empty) is headless. The TUI's `shell/sessions.rs` mirrors it instead of its own allow-list: `Session` carries `user_messages` (counted by `count_real_user_messages` through the same `is_real_message`/`message_text` cleaning used for titles), and `discover_in`, `discover_for_resume_in`, and `latest_interactive_in` all classify through the shared function — `latest_interactive` now accepts every allow-listed surface, not only `tui`. Probe/headless factory sessions with no `client_type` no longer flood the resume picker on worktree-farm machines. Child devlogs (`ocean-tui/AGENTS.md` session-discovery contract) updated.
