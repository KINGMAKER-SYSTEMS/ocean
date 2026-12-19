# SDK ID and session scope tests (#1821)

- worktree: factory/1821-ocean-agent-sdk-unit-test-contex-25a2a6
- date: 2026-12-19
- time: 13:21 UTC
- agent: codex-rt (codex)
- type: test
- area: platform/ocean-os/crates/ocean-agent-sdk

Added direct coverage for context usage floors, ID conversions and display, and scoped and global Longhouse event round trips.

Validation: `cargo test -p ocean-agent-sdk --test ids_and_scoping` passed all three tests. Targeted Clippy and rustfmt checks passed.
