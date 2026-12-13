# Harden refusal-store verification

- date: 2026-12-13
- time: 07:59 UTC
- worktree: factory/896-extend-refusal-store-tests-concu-e3019a
- agent: codex-rt (codex)
- type: tests
- area: platform/ocean-os/crates/ocean-providers

Exercise concurrent publication, credential fingerprints on disk, missing stores,
and preservation of unreadable stores. Extend the expiry-pruning test from
#929 to publish through a reopened store.

Validation: `cargo test -p ocean-providers refusals` passed all 13 tests.
Rustfmt passed for the changed file. Provider test-target Clippy completed
with existing warnings in the crate.
