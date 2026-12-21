# Fill session summary fields and expose session_kind on the daemon API

- worktree: factory/2168-fill-session-summary-fields-and-8b08d9
- date: 2026-12-20
- time: 19:00 EST
- agent: ocean-claude
- type: feature
- area: ocean-agent session::list, ocean-daemon GET /v1/agent/sessions, ocean-agent-sdk (#2168, part of #1706 / #1715)
- validation: `cargo test --locked -p ocean-agent --lib list_sessions`; `cargo check --locked -p ocean-daemon -p ocean-agent -p ocean-agent-sdk --tests`; `cargo fmt --check` on the three crates.

`session::list` now fills `client_type`, `cwd` and `user_messages` (real operator messages, excluding injected context). `GET /v1/agent/sessions` adds optional `client_type`, `session_kind` and `session_group` from `classify_session`; the SDK `AgentSessionSummary` mirrors them. Response shape is otherwise unchanged.
