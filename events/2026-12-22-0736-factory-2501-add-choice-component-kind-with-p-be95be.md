# Add choice component kind with prop validation

- worktree: factory/2501-add-choice-component-kind-with-p-be95be
- date: 2026-12-22
- time: 07:36 UTC
- agent: claude (claude haiku 5.5)
- type: feat
- area: ocean-os ocean-runtime src/tools/component.rs (#2501)
- validation: `cargo test -p ocean-runtime --lib tools::component` (20 passed); `rustfmt --check --edition 2021` on component.rs (clean); `cargo clippy -p ocean-runtime --lib` (no warnings)

Added the `choice` component kind to `VALID_KINDS`, the `kind` enum, and the `component_render` description and props docs. `execute()` now runs `validate_choice_props` for `choice` before returning the Render side effect; other kinds are unchanged. Added tests for valid props and for each rejection case, and `all_known_kinds_render_successfully` now passes valid choice props.
