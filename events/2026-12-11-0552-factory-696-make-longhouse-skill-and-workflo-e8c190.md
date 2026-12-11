# Deterministic Longhouse route fixtures (#696)

- date: 2026-12-11
- time: 05:52 UTC
- worktree: factory/696-make-longhouse-skill-and-workflo-e8c190
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon test fixtures

Run each exact named fixture in an isolated child test process with disposable
home, native skill and config roots and disabled caching. Match the current
strict-majority name gate by naming every intended candidate. Preserve the
cap, full-body query-to-fetch and workflow HTTP assertions; also prove all
three skills match before capping and compare the returned file body exactly.
Production code is unchanged.

## Validation

From platform/ocean-os, on macOS with locked dependencies:

- `cargo test --locked -p ocean-daemon tests::skills_query_honors_top_n_cap`: 1 passed.
- `cargo test --locked -p ocean-daemon tests::skills_fetch_returns_full_body_for_a_queried_id`: 1 passed.
- `cargo test --locked -p ocean-daemon tests::workflows_prepare_returns_matching_workflows_from_cwd`: 1 passed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --tests --no-deps`: passed with existing warnings.
- `git diff --check`: passed.

Hosted Ubuntu validation remains pending. No workflow edits are authorized
in this run; coordinate removal of only these three names from the #682
skip list when that workflow change is authorized. The active root CI in this
checkout does not contain that skip list.
