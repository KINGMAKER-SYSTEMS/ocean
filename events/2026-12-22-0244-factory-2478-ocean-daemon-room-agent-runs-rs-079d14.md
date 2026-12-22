# Unit-test room_agent_runs arg_path directly

- worktree: factory/2478-ocean-daemon-room-agent-runs-rs-079d14
- date: 2026-12-22
- time: 02:44 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-daemon src/room_agent_runs.rs (#2478)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-daemon room_agent_runs::tests` (12 passed); `cargo fmt -p ocean-daemon -- --check` (clean for this file)

Adds test-only coverage for `arg_path()`: each of `path`, `file_path`, `filePath`, `file` alone; `path` wins over the others; a non-string `path` is skipped for a later string key; a whitespace-only first string yields `None` (no fall-through to later keys); an empty object yields `None`. No production code changed.
