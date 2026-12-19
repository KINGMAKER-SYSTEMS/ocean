# ocean-longhouse quorum.rs unit tests for QuorumRule::evidence_config, proposal_count and proposer_of (#1808)

- worktree: factory/1808-ocean-longhouse-quorum-rs-unit-t-f6ffcb
- date: 2026-12-19
- time: 10:07 UTC
- agent: glm-rt (claude sonnet) on maj (factory run ocean-1808-f6ffcb, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse
- validation: `cargo test --locked -p ocean-longhouse quorum::tests` passed (29 passed, 0 failed in the quorum module, +3 new tests); `cargo clippy --locked -p ocean-longhouse --tests` finished with no warnings; `cargo fmt -p ocean-longhouse -- --check` passed.

Test-only change: added three unit tests to the `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-longhouse/src/quorum.rs` calling the accessors directly — `evidence_config` returns None for `QuorumRule::NetWeight{..}` and the exact config for `QuorumRule::SequentialEvidence(cfg)`; `proposal_count` is 0 on a fresh `QuorumEngine::new(config)`, 2 after two distinct `propose` calls, and stays 2 when an already-tracked id is re-proposed (dedupe via `or_insert_with`); `proposer_of` returns the author for a tracked proposal and None for an unknown id. No production code changed.
