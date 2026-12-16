# Startup validator helper tests (#1241)

- worktree: factory/1241-ocean-daemon-startup-rs-unit-tes-092010
- date: 2026-12-16
- time: 09:20 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: ocean-daemon/src/startup.rs

Added direct tests for redact_if_secret, validate_mesh_peers, validate_login_hub
and validate_caller_number, and added OCEAN_MESH_PEERS and the login-hub vars to
the test ALL_VARS clear list. Production code is unchanged.

Validation: `cargo test -p ocean-daemon startup` and the startup.rs rustfmt check.
