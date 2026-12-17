# Unit-test Adapters::parse and valid_name in debug_adapter.rs (#1417)

- worktree: factory/1417-ocean-daemon-debug-adapter-rs-un-d87a39
- date: 2026-12-17
- time: 12:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon debug_adapter` — 11 passed, 0 failed

Added seven tests to `debug_adapter.rs`: `valid_name` length/charset boundaries
(1, 64, 65 chars; space, dot, slash, non-ASCII), and `Adapters::parse`
rejections (invalid JSON, unknown field, oversize config, too many profiles,
bad name/adapter_id, relative executable/cwd, empty target, duplicate name)
plus acceptance of valid lists, `[]` and exactly MAX_PROFILES. No production
lines changed.
