# Unit-test list_memories in ocean-agent memory_tools.rs (#1873)

- worktree: factory/1873-ocean-agent-memory-tools-rs-unit-676124
- date: 2026-12-19
- time: 14:49 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-agent
- validation: `cargo test --locked -p ocean-agent list_memories` — 2 passed, 0 failed; new code rustfmt-clean under the host rustfmt (pre-existing lines untouched)

Added the first direct tests of `memory_tools::list_memories`, the read-only
listing behind the TUI `/memory` picker.
`list_memories_missing_store_returns_empty_not_error` pins the
missing/unopenable-store contract: a path inside a nonexistent directory
returns an empty Vec, never an error, so the picker shows "no memories yet".
`list_memories_caps_pages_and_flattens_views` retains three operator
memories (fact, preference, relationship) through the scoped store API into
a tempdir sqlite file, then checks `list_memories(path, 2)` returns exactly
2 rows, `list_memories(path, 10)` returns all 3, both lists lead with the
newest-retained id, and every returned `MemoryView` carries the stored id,
`kind.as_str()` string and retained text. No production lines changed.
