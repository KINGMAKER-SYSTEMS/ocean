# Extend the refusal-store tests for concurrency, aborts, secrets and pruning

- date: 2026-12-13
- time: 08:07 UTC
- worktree: factory/896-extend-refusal-store-tests-concu-3065da
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: test
- area: platform/ocean-os/crates/ocean-providers

Complete the hardening half of the issue #896 verification matrix inside the
existing `#[cfg(test)]` module of `refusals.rs`, with no production-code
changes: concurrent recorders through separate `RefusalStore::at` handles on
one path keep both updates under the custody lock, the on-disk JSON carries
only the SHA-256 fingerprint plus the snake_case reason, availability against
a missing store reports no refusal, recording against an unreadable store
aborts without replacing the prior refusal, and reopening after expiry prunes
rotated-away accounts and expired models.

Validation passed with `cargo test -p ocean-providers refusals` (13 tests,
0 failed), plus `cargo fmt -p ocean-providers` and `cargo clippy -p
ocean-providers --all-targets` clean for `refusals.rs`.
