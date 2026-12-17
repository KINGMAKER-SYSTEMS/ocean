# Unit-test valid_search_name in ocean-agent config.rs (#1436)

- worktree: factory/1436-ocean-agent-config-rs-unit-test-1597cd
- date: 2026-12-17
- time: 14:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-agent
- validation: `cargo test --locked -p ocean-agent valid_search_name`

Added `valid_search_name_enforces_length_and_charset` to config.rs's test
module: empty, 64 and 65 bytes, hyphen, underscore, space, dot and non-ASCII.
No production lines changed.
