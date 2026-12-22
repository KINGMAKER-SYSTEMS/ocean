# Unit-test parse_member_toml directly

- worktree: factory/2477-ocean-daemon-identity-rs-unit-te-4e05e9
- date: 2026-12-22
- time: 20:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-daemon src/identity.rs (#2477)
- validation: `cargo test --locked -p ocean-daemon identity::tests`; `cargo fmt -p ocean-daemon -- --check`; `cargo clippy --locked -p ocean-daemon --tests`

Adds test-only coverage for the file-reading entry point `parse_member_toml`: a missing file yields `None`, a valid `member.toml` yields the member ID, display name and `member.toml` source, an invalid `member_id` and an unknown field each fail closed, and an over-long `display_name` is dropped while the identity is kept. No production code changes.
