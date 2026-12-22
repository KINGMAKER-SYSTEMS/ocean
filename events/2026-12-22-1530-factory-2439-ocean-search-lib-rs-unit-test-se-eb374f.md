# Unit-test SearchOptions::path_stage_budget_per_candidate directly

- worktree: factory/2439-ocean-search-lib-rs-unit-test-se-eb374f
- date: 2026-12-22
- time: 15:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-search (#2439)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-search path_stage_budget` (4 passed); `cargo fmt -p ocean-search`.

Added four unit tests in `ocean-search/src/lib.rs` that call `path_stage_budget_per_candidate` directly: default limits, zero window (no panic), text bytes below window, and exact multiples. Test-only; no behavior change.
