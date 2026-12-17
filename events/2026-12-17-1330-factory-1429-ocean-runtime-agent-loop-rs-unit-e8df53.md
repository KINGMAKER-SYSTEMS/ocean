# Unit-test is_transient_stream_error and with_output_footer in ocean-runtime agent_loop.rs (#1429)

- worktree: factory/1429-ocean-runtime-agent-loop-rs-unit-e8df53
- date: 2026-12-17
- time: 13:30 UTC
- agent: ocean-glm (Ocean glm-rt/claude-sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-runtime
- validation: `cargo test --locked -p ocean-runtime --lib agent_loop`

Added `transient_stream_errors_are_rate_limit_and_server_statuses` (429,
500, 503, 599 retry; 400, 401, 404, 499, 600 and a non-Provider
`AgentError` do not) and `output_footer_appends_to_the_last_text_or_pushes_a_new_block`
(None meta and complete meta leave content unchanged; a last Text block gets
`\n\n{footer}`; a trailing ToolCall block or empty content gets the footer
pushed as a new text block). No production lines changed.
