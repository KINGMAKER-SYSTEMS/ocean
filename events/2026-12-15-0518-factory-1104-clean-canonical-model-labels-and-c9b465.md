time: 2026-12-15 05:18 UTC
agent: codex-rt (codex)
worktree: factory/1104-clean-canonical-model-labels-and-c9b465
type: conflict resolution
area: Ocean OS daemon model catalog (#1104, PR #1112)

Kept the account tier compatibility test and the model label and slug
fallback test as separate cases in model_catalog.rs.

Validation from platform/ocean-os
- cargo test --locked -p ocean-daemon --bin ocean-daemon model_catalog passed (17 tests)
- rustfmt --edition 2021 --check crates/ocean-daemon/src/model_catalog.rs passed
