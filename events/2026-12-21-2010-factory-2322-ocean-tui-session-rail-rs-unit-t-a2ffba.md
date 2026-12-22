# Unit-test SessionRailComponent::set_session_title and replace_sessions

- worktree: factory/2322-ocean-tui-session-rail-rs-unit-t-a2ffba
- date: 2026-12-21
- time: 20:10 local
- agent: ocean-claude (claude-code/claude-sonnet-5-5), AgentsWorld run ocean-2322-a2ffba
- type: test
- area: platform/ocean-os/crates/ocean-tui/src/shell/components/session_rail.rs (tests module)
- validation: `cargo test --locked -p ocean-tui session_rail` (see run summary).

Adds tests for `set_session_title` (known id retitles, unknown id returns false and changes nothing) and `replace_sessions` (dir and branch expansion preserved across a rescan, new group collapsed, and default expansion untouched on a rail built with no groups). No product code changed.
