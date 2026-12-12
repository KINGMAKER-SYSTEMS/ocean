---
worktree: factory/795-a-room-joined-by-invite-never-wa-8715e5
date: 2026-12-12
time: 04:58 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
type: fix
area: ocean-daemon / room federation
---

# Invite-created rooms receive conversation wake defaults (#795)

- Redemption/recovery creates new rooms with mention and thread-reply wakes
  enabled, matching Surface room creation. Other wake sources remain disabled.
- Existing room policies, including absent and explicitly disabled policies,
  remain owner-local and are not overwritten by redemption.
- Added a fresh-store, policy-less invite regression: bind a local agent,
  resolve a remote human's named mention, ingest its top-level ledger message,
  and assert exactly one mention dispatch. No policy PATCH or thread reply is
  involved. Added preservation coverage for three existing-policy variants.
- Updated the daemon owning devlog with the invariant and focused test command.

## Validation

From platform/ocean-os, using worktree-local Cargo/cache/build/temp directories:

- `cargo test --locked -p ocean-daemon --bin ocean-daemon p2c_redeem_`: passed,
  4 tests, including both new regressions.
- `rustfmt --edition 2021 --check crates/ocean-daemon/src/room_federation.rs`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps`: passed
  with warnings in existing code.
- No live service, provider inference, deployment, or existing-room migration.
