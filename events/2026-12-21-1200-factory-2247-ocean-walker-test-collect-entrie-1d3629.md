# Test collect_entries_without_heartbeat in ocean-walker

- worktree: factory/2247-ocean-walker-test-collect-entrie-1d3629
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-walker tests (#2247)
- validation: `cargo test --locked -p ocean-walker --test collect_entries_without_heartbeat` (5 passed); `cargo clippy --locked -p ocean-walker --test collect_entries_without_heartbeat -- -D warnings`; `cargo fmt -p ocean-walker`.

Adds tests that call `collect_entries_without_heartbeat` directly: Fresh backend with zero cache age, sorted relative entries with kinds, root emission, hidden-entry setting, and an error for a missing root. No production code changed.
