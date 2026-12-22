# Add choice kind and prop validation to component_render

- worktree: factory/2361-add-choice-kind-and-prop-validat-1a102e
- date: 2026-12-22
- time: 13:00 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: feat
- area: ocean-os ocean-runtime component_render (#2361)
- validation: `cargo fmt --check`; `cargo test --locked -p ocean-runtime --lib tools::component::tests`; `cargo clippy -p ocean-runtime --all-targets -- -D warnings`; `cargo xtask docs-check`.

`component_render` accepts the `choice` kind (multiple-choice question, paired with `component_wait`). Props are validated before render: non-blank `question`, 1-20 `options` with unique non-empty `id`/`label`, optional string `description`, optional boolean `multi`/`allow_other`. The tool description and schema document the shape; `AGENT_RENDER_PROTOCOL.md` gains a `choice` section and the `kind` enum entry. The TUI capability bullet is unchanged pending interactive choice answering.
