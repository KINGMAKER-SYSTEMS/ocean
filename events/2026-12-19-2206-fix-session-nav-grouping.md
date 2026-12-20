# Group session lists: chats apart from collapsed factory runs, with hidden counts

- worktree: fix/session-nav-grouping
- date: 2026-12-19
- time: 22:06 EST
- agent: foreman sub-thread (claude-opus-5-5)
- type: feature
- area: ocean-core, ocean-agent, ocean-agent-sdk, ocean-daemon, ocean-tui, ocean-surface-ui (#1706, #1715)
- validation: `cargo test --locked -p ocean-core` (79 passed); `cargo test --locked -p ocean-tui` (852 passed, 4 ignored); `cargo test --locked -p ocean-agent --lib list_sessions` (3 passed); `cargo check --locked -p ocean-daemon -p ocean-agent -p ocean-agent-sdk --tests` clean; `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui` (1250 passed); `cargo check --locked -p ocean-surface-ui --target wasm32-unknown-unknown` clean. New fixture tests (>100 mixed sessions) fail when the grouping, hidden counts, priming fallback or summary fields are reverted.

`ocean_core::classify_session` sorts every session into chat / foreman / factory (by owner/repo) / headless; chat is exactly the shared `is_interactive_session` rule. The session summary and `GET /v1/agent/sessions` carry `client_type`, `session_kind` and `session_group` (additive). The TUI resume picker shows per-section hidden counts and, with ^a, every session grouped with a row tag. The desktop drawer keeps every session but moves non-chat ones into collapsed sections after the chats, with a hidden-count line; old daemons only move `factory/worktrees` cwds. Display only: no session file is moved, rewritten or hidden permanently. Not done: the TUI picker still reads disk rather than `GET /v1/sessions?interactive=true`.
