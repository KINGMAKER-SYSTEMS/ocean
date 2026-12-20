time: [07:48] [12-19-26]
agent: [ocean-codex] [gpt-6.2-sol]
worktree: [factory/1713-add-interactive-filter-to-daemon-6fffae]
type: [feature]
area: [daemon]

Added optional `interactive=true` to `GET /v1/sessions`. The daemon reads all scoped session summaries, applies `ocean_core::is_interactive_session` using each session's detail client type, cwd and user-message count, then paginates the filtered list so cursor/has_more reflect eligible sessions only. Absent/false retains the runtime paging path and response fields. Added a daemon test confirming absent filtering includes headless/factory alongside tui with normal paging, while interactive filtering retains only tui. Validation: `cargo fmt -p ocean-daemon`; `cargo test --locked -p ocean-daemon --bin ocean-daemon sessions_interactive_filter_precedes_pagination` (passed).
