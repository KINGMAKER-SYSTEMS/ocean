# Test room resource grant lookup and profile references

- worktree: factory/2064-ocean-store-room-resources-rs-un-ef08c3
- date: 2026-12-19
- time: 16:50 EST
- agent: ocean-ec
- type: test
- area: ocean-store (#2064)
- validation: `cargo test -p ocean-store room_resources::tests` passed (21 tests); scoped rustfmt and `cargo clippy --locked -p ocean-store --tests -- -D warnings` passed.

In-memory SQLite tests cover missing and stored grant lookup, and profile validation for empty references and live, unknown, and revoked grants. Both rejection cases check the room and resource ID in the error.
