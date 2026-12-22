# Required-argument check follow-ups: component props, short-name hints

- worktree: fix/tool-name-hints
- date: 2026-12-21
- time: 06:30 EST
- agent: claude (Opus 5.5)
- type: fix
- area: ocean-runtime tools/component.rs, tool_hints.rs, AGENTS.md
- validation: `cargo test --locked -p ocean-runtime --no-fail-fast`; `--lib tool_hints tools::component`; `--test agent_loop_e2e component_render`; fmt; clippy lib and agent_loop_e2e; both new tests fail with their fix undone.

Review follow-ups. `component_render` listed `props` as required, but its code defaults it to `{}`; with the new required-argument check those calls were refused, so the schema now matches the code. Name suggestions for names under four characters now allow one edit only, which stops noisy lists like `ls`, `rm`, `cd`. The runtime contract now says that a tool schema's `required` list is enforced as written, MCP and plugin schemas included.
