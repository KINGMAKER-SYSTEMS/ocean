# Room `tools = []` sends no tools to the provider (#2617)

- Agent: claude (claude-sonnet)
- Branch: factory/2617-follow-up-for-pr-2536-add-a-room-5484e3
- `ocean-daemon/src/persistent_rooms_unknown_tool_tests.rs`: new room-path test `room_agent_empty_tools_sends_exactly_no_tools` drives a `tools = []` room agent turn through the fake provider (with room turn tools admitted) and asserts the provider received exactly one request with an empty tool list.
- No production code changed; the test confirms `tools_disabled` suppresses room-owned tools.
- Validation: `cargo test -p ocean-daemon --locked --bin ocean-daemon room_agent_empty_tools_sends_exactly_no_tools` (1 passed).
