# Direct tests for room thread helpers (#1330)

- worktree: factory/1330-ocean-surface-ui-rooms-workspace-0e80b3
- date: 2026-12-16
- time: 23:35 UTC
- agent: ocean-ec (openai-codex/gpt-6.2-sol, AgentsWorld factory run ocean-1330-0e80b3)
- type: tests
- area: apps/ocean-surface/crates/ocean-surface-ui/src/rooms_workspace/threads.rs

Added direct tests for thread root lookup and reply button visibility, covering
missing selections, replies, and all current non-message kinds. No production
code changed.

Validation: `rustfmt --check` passed for the changed Rust file.
`cd apps/ocean-surface && cargo test -p ocean-surface-ui rooms_workspace::threads::`
passed (8 tests). The CI Clippy command could not run to completion because
this toolchain lacks `wasm32-unknown-unknown` support (`E0463`).
