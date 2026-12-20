# Unit-test McpClient::tools_changed_signal routing in ocean-mcp client.rs (#1871)

- worktree: factory/1871-ocean-mcp-client-rs-unit-test-mc-38bb8f
- date: 2026-12-19
- time: 14:48 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-mcp
- validation: `cargo test -p ocean-mcp tools_changed` — 2 passed, 0 failed (factory-scratch CARGO_TARGET_DIR/CARGO_HOME/TMPDIR; no repo change); `cargo fmt -p ocean-mcp -- --check` clean

Added two tokio tests to `client.rs`'s existing `#[cfg(test)]` module, the
first to exercise the `tools_changed` signal path end-to-end through the
real I/O task. A test-only `ScriptedInbound` fake `Transport` yields
inbound lines fed through an unbounded channel, parks once the script is
drained, and counts lines the I/O task routed so negative assertions wait
for actual delivery first.
`tools_changed_signal_fires_on_tools_list_changed_notification` delivers
`{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}`, waits for
the I/O task to route it, and asserts
`client.tools_changed_signal().notified()` completes within a short tokio
timeout (permit semantics cover a late subscriber).
`tools_changed_signal_ignores_other_notifications_responses_and_junk`
delivers `notifications/progress`, a response `{"id":42,"result":{}}` and
an unparseable line, asserts `notified()` times out for all three, then
delivers a genuine `list_changed` and asserts the signal still fires — so
the earlier silence is the routing rule, not a dead fake. No production
lines changed.
