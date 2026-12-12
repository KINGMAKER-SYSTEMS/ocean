# Durable room agent-mention convening policy (#817)

- date: 2026-12-12
- time: 04:08:15 -0500
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/817-add-durable-owner-controlled-roo-febcb3
- type: feature
- area: ocean-store / ocean-daemon room profiles

## Change

Persist default-off `agent_mention_convening` in room profiles, including an
introspection-based additive SQLite migration that leaves existing profiles off.
Expose it in the stored profile, profile projections and the store's
`room_agent_mention_convening` getter for subsequent federation use. No federation
activation or dispatch behavior changes here.

Keep writes behind the existing header-only operator authority and immutable
profile decision ledger. Include opt-in in the approved digest while preserving
old digests when off. Existing test input literals explicitly remain off.
Update the two owning crate devlogs.

## Validation

With Rust/Cargo 1.97.0 selected via rustup proxies, scratch-local Cargo home,
target and temporary directories, RUSTC_WRAPPER empty, and four build jobs:

- `cargo test --locked -p ocean-store --lib room_profile::tests`: 14 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon room_profile::tests -- --test-threads=1`: 8 passed.
- Store coverage includes legacy-schema migration, per-room default-off,
  enable/disable persistence across reopen, exact replay and unknown-room refusal.
- Route coverage includes default-off projection, decision-bound opt-in,
  unchanged legacy/explicit-false replay, missing/invalid credentials, cookies
  and foreign origins refusing without revision or decision-ledger mutation,
  and successful authorized GET/PUT projection.
- `cargo clippy --locked -p ocean-store --all-targets -- -D warnings`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests`: passed
  with existing warnings outside this change.
- `rustfmt --edition 2021 --config skip_children=true --check` on the six changed
  Rust source files: passed. `git diff --check`: passed.

No Docker containers, external provider calls, live deployment or publication.
