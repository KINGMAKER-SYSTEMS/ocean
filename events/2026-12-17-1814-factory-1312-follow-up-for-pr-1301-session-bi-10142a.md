# Route herdr report launches through ETXTBSY retry (#1312)

- worktree: factory/1312-follow-up-for-pr-1301-session-bi-10142a
- date: 2026-12-17
- time: 18:14 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui herdr` (11 passed), run
  from platform/ocean-os; `cargo fmt --check -p ocean-tui` clean.

`launch()` in `shell/herdr.rs` now spawns the report through
`spawn_retrying_busy`, the same ETXTBSY retry the bounded release path
uses, and waits on the child in its detached reaper thread. Previously
the spawn error was discarded, so a report that raced a freshly written
fake or binary was silently lost. This covers
`session_bind_reports_agent_session_id` and
`resume_session_reports_agent_session_id_with_resume_source`. Production
report behaviour is otherwise unchanged; the reaper thread still does not
block the UI path.
