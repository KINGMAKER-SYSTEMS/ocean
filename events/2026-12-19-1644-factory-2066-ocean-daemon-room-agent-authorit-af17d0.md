# Test ApiError constructors in room_agent_authority (#2066)

worktree: factory/2066-ocean-daemon-room-agent-authorit-af17d0
date: 2026-12-19
time: 16:44 UTC
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-daemon

Added a table-driven test pinning the status, `code()` and `response()` body of every `ApiError` constructor, including `service_unavailable`.

Validation: `cargo test -p ocean-daemon room_agent_authority::tests::api_error`.
