# Test for_each_*_with_heartbeat in ocean-walker

- worktree: factory/2246-ocean-walker-test-for-each-entry-15bdae
- date: 2026-12-21
- time: 12:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-walker tests (#2246)
- validation: `cargo test --locked -p ocean-walker --test for_each_heartbeat` (6 passed); `cargo clippy --locked -p ocean-walker --test for_each_heartbeat -- -D warnings`.

Adds tests/for_each_heartbeat.rs covering for_each_entry_with_heartbeat, for_each_file_with_heartbeat and for_each_file_candidate_with_heartbeat: Ok heartbeat matches the plain wrapper and is called, Err("stop") yields WalkError::Interrupted without running the file operation. No production changes.
