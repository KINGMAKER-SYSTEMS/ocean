# Unit-test the workflow brief guards in ocean-longhouse prepare.rs

- worktree: factory/2454-ocean-longhouse-prepare-rs-unit-f8b602
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-longhouse prepare (#2454)
- validation: `cargo test --locked -p ocean-longhouse workflows_for_brief`; `cargo fmt -p ocean-longhouse --check`.

Added tests that call `workflows_for_brief()` and `workflows_inspection_for_brief()` directly for a brief with no cwd, a blank cwd, and a cwd with no workflow directory. Each expects no workflows and a default inspection. Tests only, no production change.
