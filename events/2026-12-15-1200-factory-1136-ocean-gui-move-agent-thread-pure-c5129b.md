# Move Agent thread pure helpers out of view.rs (#1136)

worktree: factory/1136-ocean-gui-move-agent-thread-pure-c5129b
date: 2026-12-15
time: 12:00 America/New_York
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: refactor
area: apps/ocean-surface ocean-gui shell

Structure cleanup plan Task 9 steps 1-3: created shell/agent_thread.rs, registered
it in shell/mod.rs, and moved the pure Agent thread helpers (compact_text_stat,
tool_call_summary, permission_args_summary, render_props_text, toolbar/session
label helpers, turns_from_session_transcript, build_submit_prompt,
gui_command_for_agent_event) and their nine tests out of view.rs verbatim
(helpers are now pub(super)). No render methods or reducers moved.

Validation from apps/ocean-surface

- `rustfmt --edition 2024 --check` on agent_thread.rs, view.rs, mod.rs passed.
- Local cargo build of gpui failed (Metal shader compilation unavailable on this host), so compile and
  `cargo test -p ocean-gui` (same test count, 9 tests relocated) are left to CI.
