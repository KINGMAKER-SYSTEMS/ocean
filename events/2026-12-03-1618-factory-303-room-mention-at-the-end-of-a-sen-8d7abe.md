# Room mentions with trailing periods

- worktree: `factory/303-room-mention-at-the-end-of-a-sen-8d7abe`
- date: 2026-12-03
- time: 16:18 EST
- agent: codex
- type: bugfix
- area: `platform/ocean-os/crates/ocean-daemon`
- validation: `cargo fmt -p ocean-daemon -- --check` passed. The locked daemon
  parser test and Clippy commands stopped before compilation because Cargo
  could not resolve `static.crates.io` to download `ahash` v0.8.12. Compiled
  the repository parser and its three tests with `rustc +1.97.0 --edition 2021
  --test`. All three tests failed against the original parser and passed after
  the fix. `clippy-driver` passed on the same source used for the passing tests.

The shared Room parser strips trailing periods before deduplicating mention
IDs. It preserves internal dots and skips empty IDs so agent wakes, the inbox,
and federated posts use the same normalized ID.
