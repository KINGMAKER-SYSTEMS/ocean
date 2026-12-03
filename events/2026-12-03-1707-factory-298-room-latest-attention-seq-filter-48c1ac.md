# Local room attention uses persisted audit types

- worktree: `factory/298-room-latest-attention-seq-filter-48c1ac`
- date: 2026-12-03
- time: 17:07 EST
- agent: codex
- type: bugfix
- area: `platform/ocean-os/crates/ocean-store`, daemon room-list fixture
- validation: The three `room_latest_attention` tests failed with the old
  predicate and passed with the new one. The passing command from
  `platform/ocean-os` was
  `cargo test --config .factory-298-cached-crates.toml --locked --offline -j 2 -p ocean-store --lib room_latest_attention`.
  The temporary Cargo configuration used extracted crate sources because
  crates.io DNS resolution failed. Store Clippy and formatting for both
  crates passed. The focused daemon test and daemon Clippy were blocked
  during dependency resolution.

The Local room-list sequence skips stored bootstrap, admitted admission,
and output audits. Refused admissions, chat, and visible failure rows still
advance attention. Store and daemon fixtures write audits through the
production store APIs.
