# Unit-test agentsworld grantable()

- worktree: factory/2274-ocean-daemon-room-tools-agentswo-93a3ba
- date: 2026-12-21
- time: 14:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon room_tools/agentsworld.rs (#2274)
- validation: `cargo test -p ocean-daemon room_tools::agentsworld::tests` (from platform/ocean-os).

Adds direct tests for grantable(): every LEVERS grant name is accepted; empty, prefix-only, case-changed, trailing-space, unknown and bare URL op names are rejected. Test-only.
