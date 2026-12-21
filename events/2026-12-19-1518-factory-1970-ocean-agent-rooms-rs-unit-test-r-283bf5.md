worktree: factory/1970-ocean-agent-rooms-rs-unit-test-r-283bf5
date: 2026-12-19
time: 20:18 UTC
agent: qwen4
type: test
area: ocean-agent

#1970 adds direct unit coverage for `RoomRegistry::update` in the existing
test module of `platform/ocean-os/crates/ocean-agent/src/rooms.rs`: a
name-only update keeps the trigger policy and bumps `updated_at`,
`Some(Some(policy))` sets the policy, `Some(None)` clears it, and an unknown
key returns `RoomStoreError::UnknownRoom`. Test-only change; no production
code touched.

Validation: `cargo test -p ocean-agent rooms::` passed (10 tests, 3 new).
