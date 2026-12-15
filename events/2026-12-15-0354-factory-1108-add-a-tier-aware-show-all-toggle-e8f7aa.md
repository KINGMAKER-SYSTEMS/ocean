time: 2026-12-15 03:54 UTC
agent: codex-rt (codex)
worktree: factory/1108-add-a-tier-aware-show-all-toggle-e8f7aa
type: feature
area: Ocean Surface model selection (#1108)

Retain tier and local load state in the picker and route catalog. Filter the
default picker to runnable standard, featured and loaded local models. Show all
models exposes distinct routes while preserving disabled entries, saved choices
and effort levels. An explicit empty picker stays empty until expanded.

Validation from apps/ocean-surface:
- cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui model_control (11 passed)
- cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui -- daemon::tests::model_ daemon::tests::picker_limits_choices (5 passed)
- rustfmt --check on daemon.rs and model_control.rs, git diff --check (passed)
