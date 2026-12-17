# Unit-test validate_tool_component in ocean-cli extension_author.rs (#1475)

- worktree: factory/1475-ocean-cli-extension-author-rs-un-81af91
- date: 2026-12-17
- time: 15:51 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-cli
- validation: `cargo test --locked -p ocean-cli extension_author`
  (8 passed, 2 new), run from platform/ocean-os; `rustfmt --check` on the
  changed file clean; `cargo clippy --locked -p ocean-cli --tests` reports
  only the pre-existing `needless_borrows_for_generic_args` warning in
  `touch_entry`, untouched by this change.

Added `validate_tool_component_accepts_component_shaped_names` and
`validate_tool_component_rejects_invalid_names_with_field_name` to the
existing `#[cfg(test)]` module of `ocean-cli/src/extension_author.rs`,
calling `validate_tool_component` directly: `search`, `web-fetch`,
`get_item`, and `a1` are accepted; empty, `a__b`, `_lead`, `trail_`,
`has space`, `dot.name`, and `ünïcode` are rejected with an error whose
message contains the field name. No production lines changed.
