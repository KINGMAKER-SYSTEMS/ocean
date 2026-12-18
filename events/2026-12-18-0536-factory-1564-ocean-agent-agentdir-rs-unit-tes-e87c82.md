# ocean-agent agentdir.rs: unit-test builtin_tool_names

- worktree: factory/1564-ocean-agent-agentdir-rs-unit-tes-e87c82 (off origin/main 8f8ddb4e)
- date/time: 2026-12-18 05:36 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-agent/src/agentdir.rs

- Added two unit tests in the `agentdir.rs` test module calling
  `builtin_tool_names()` directly:
  - `builtin_tool_names_contain_every_core_tool`: every name currently in the
    set (read, write, edit, bash, ls, grep, glob, web_fetch, web_extract, todo,
    component_render, component_unmount, component_wait, surface_patch,
    slack_canvas) is present, so a dropped or misspelled entry fails loudly
    instead of silently reclassifying agent.toml tool allowlists as unknown
    during `validate`.
  - `builtin_tool_names_reject_blank_and_non_builtin_entries`: no empty
    strings, and a plugin-namespaced name (`plugin__factory__file_issue`) is
    not a builtin.
- Validation:
  - `cargo test --locked -p ocean-agent --lib agentdir::tests::builtin_tool_names`: 2 passed
  - `cargo fmt --check -p ocean-agent`: clean
- Merge resolution against main (2026-12-18, glm-rt): main had since added
  `snapshot_stems_filters_directory_extension_and_nested_paths` and an overlapping
  `builtin_tool_names_contains_expected_set` test in the same test module. Resolved
  keeping all four tests (both main's and this change's two above); reran
  `cargo test --locked --lib agentdir::tests`: 18 passed, 0 failed; fmt clean.
