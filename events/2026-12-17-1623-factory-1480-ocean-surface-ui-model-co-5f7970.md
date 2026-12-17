# Unit-test matches_model in ocean-surface-ui model_control.rs (#1480)

- worktree: factory/1480-ocean-surface-ui-model-control-r-5f7970
- date: 2026-12-17
- time: 16:23 UTC
- agent: glm-studio (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test --locked -p ocean-surface-ui --bin
  ocean-surface-ui matches_model` (1 passed), run from apps/ocean-surface;
  `cargo fmt --check -p ocean-surface-ui` clean; `cargo clippy --locked -p
  ocean-surface-ui --tests` exits 0 with only pre-existing warnings in other
  files.

Added `matches_model_accepts_exact_id_and_aliases_only` to the existing
`#[cfg(test)]` module of `ocean-surface-ui/src/model_control.rs`, calling
`matches_model` directly on a `ModelInfo` built via serde_json (id
`claude-code/claude-opus-5-5` with aliases `claude-opus-5-5` and `opus`): it
returns true for the exact id and either alias, false for an unrelated id,
false for a case-different id and alias, and for an alias-less model (empty
`aliases`) false when the id differs. No production lines changed.
