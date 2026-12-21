# Test configured_discovered_routes directly

- worktree: factory/2060-ocean-providers-unit-test-config-99291e
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-providers (#2060)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-providers --test configured_discovered_routes` passed.

New tests/configured_discovered_routes.rs calls configured_discovered_routes directly: qualified ids, dedupe, mesh reachable gating of ready, base-URL mismatch skipped, empty input.
