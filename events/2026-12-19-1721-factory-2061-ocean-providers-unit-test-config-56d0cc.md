# Test configured_discovered_models directly

- worktree: factory/2061-ocean-providers-unit-test-config-56d0cc
- date: 2026-12-19
- time: 17:21 EST
- agent: ocean-claude
- type: test
- area: ocean-providers (#2061)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-providers --test configured_discovered_models` passed (5 tests).

New tests/configured_discovered_models.rs calls configured_discovered_models directly: bare id listed once with its provider, known catalog id skipped, duplicate names collapse, unreachable mesh source not ready, empty input empty.
