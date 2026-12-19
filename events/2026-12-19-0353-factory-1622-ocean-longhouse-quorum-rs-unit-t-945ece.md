# Direct unit tests for quorum.rs seeded_pick tie-break (#1622)

- worktree: factory/1622-ocean-longhouse-quorum-rs-unit-t-945ece
- date: 2026-12-19
- time: 03:53 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1622-945ece, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse/src/quorum.rs
- validation: `cargo fmt -- --check crates/ocean-longhouse/src/quorum.rs` passed; `cargo test --locked -p ocean-longhouse --lib quorum` passed (29 passed, 0 failed, including the 5 new `seeded_pick_*` tests); `cargo clippy --locked -p ocean-longhouse --lib --tests` finished with no warnings for the crate.

Test-only change (no production code edits): added five direct unit tests for `seeded_pick` in the `#[cfg(test)] mod tests` of `platform/ocean-os/crates/ocean-longhouse/src/quorum.rs` — single-candidate passthrough; the winner is always a member of the candidate set (sets of 1–6 across 64 seeds); repeated calls with the same (candidates, seed) return the same winner; the winner is independent of input order (reversed, rotated, and scrambled permutations across 16 seeds); and the seed genuinely changes the winner (≥ 2 distinct winners over 64 seeds for a fixed five-candidate field). Previously `seeded_pick` was only reached indirectly through the quorum tie-break flow.
