# Mesh peer name and URL guard tests (#1242)

- worktree: factory/1242-ocean-providers-lib-rs-unit-test-f7f1e6
- date: 2026-12-16
- time: 08:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: ocean-providers/src/lib.rs

Added direct tests for `mesh_peer_name` (length cap, case, whitespace, dot,
non-ASCII) and `mesh_peer_url` (scheme, empty host, user info, any `@`,
whitespace/control characters, uppercase scheme). Production code is unchanged.

Validation: `cargo test -p ocean-providers mesh_peer` and rustfmt check on lib.rs.
