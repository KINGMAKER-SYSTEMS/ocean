# Preserve room-list attention and agent prompt history

- worktree: `factory/310-room-agent-prompt-context-spends-31701a`
- date: 2026-12-04
- time: 01:51 EST
- agent: codex
- type: bugfix
- area: `platform/ocean-os/crates/ocean-store`
- validation: `cargo fmt -p ocean-store -- --check` passed from
  `platform/ocean-os`. Crates.io DNS blocked the normal locked test and
  Clippy runs. From the isolated `.factory-scratch/store-validation` workspace
  with cached dependencies, `cargo test --config ../cached-crates.toml --locked --offline -p ocean-store --lib`
  passed all 335 tests and
  `cargo clippy --config ../cached-crates.toml --locked --offline -p ocean-store --all-targets -- -D warnings`
  passed. The isolated lockfile used available versions of some dependencies.

Resolved PR #572 by preserving main's room-list attention query and the PR's
conversation-only prompt window with its pinned trigger and thread parent.
The failure regression checks that attention points to the visible failure
while prompt history includes its audit. Corrected the borrow in the existing
room-list parity assertion so the store test binary compiles.
