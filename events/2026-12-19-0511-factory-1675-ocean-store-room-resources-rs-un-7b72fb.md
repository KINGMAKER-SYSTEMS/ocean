# ocean-store room_resources.rs unit tests for authorizes_agent and effective_status expiry boundary (#1675)

- worktree: factory/1675-ocean-store-room-resources-rs-un-7b72fb
- date: 2026-12-19
- time: 05:11 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1675-7b72fb, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-store
- validation: `cargo test --locked -p ocean-store --lib room_resources` passed (18 passed, 0 failed), including the two new tests; `cargo fmt -- --check crates/ocean-store/src/room_resources.rs` passed; `cargo clippy --locked -p ocean-store --lib` exited 0 with no warnings.

Test-only change: added an `in_memory_grant` helper plus two unit tests in the `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-store/src/room_resources.rs` calling `RoomResourceGrant::authorizes_agent` and `effective_status` directly — an empty `authorized_agent_member_ids` list denies everyone, "builder" authorizes "builder" but not "build", "builder2" or "Builder" (exact, not prefix/superstring/case-folded matching), `effective_status` reports Revoked when `expires_at == now`, Available when `expires_at` is one second after now, and a terminal Revoked status stays Revoked even with a future expiry. Updated the crate devlog's `room_resources.rs` coverage note in `crates/ocean-store/AGENTS.md`.
