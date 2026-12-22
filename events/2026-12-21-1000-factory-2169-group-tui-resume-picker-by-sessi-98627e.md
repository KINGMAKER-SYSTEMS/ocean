# Group TUI resume picker by session kind with hidden counts

- worktree: factory/2169-group-tui-resume-picker-by-sessi-98627e
- date: 2026-12-21
- time: 10:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: feature
- area: ocean-tui resume picker (#2169, part of #1706 / #1715 / #2130)
- validation: `cargo test --locked -p ocean-tui` (905 pass; one unrelated rail-discovery timeout on a shared host) and `rustfmt --check`.

The default resume picker stays interactive-only but its title now carries hidden counts by kind from the disk scan (`HiddenCounts`). The `^a` show-all view groups rows chats, foreman, factory (by `owner/repo`), headless via `ocean_core::classify_session` and tags each row. Display only; the daemon-list path cannot count hidden sessions and shows none. Tests cover grouping order, hidden-count text and the show-all toggle on a mixed fixture.
