# Add SessionKind and classify_session to ocean-core

- worktree: factory/2167-add-sessionkind-and-classify-ses-975562
- date: 2026-12-20
- time: 18:00 EST
- agent: ocean-claude
- type: feature
- area: ocean-core session list grouping (#2167, part of #1706 / #1715)
- validation: `cargo test --locked -p ocean-core`; `cargo check --locked --workspace --tests` in platform/ocean-os.

Adds `SessionKind` (Chat, Foreman, Factory, Headless), `SessionGrouping` and `classify_session` (Chat is exactly `is_interactive_session`; factory sessions sub-grouped by `owner/repo`), plus optional `client_type`, `cwd`, `user_messages` on `SessionSummary` (existing constructors pass None). Display-only; no session file is moved or rewritten.
