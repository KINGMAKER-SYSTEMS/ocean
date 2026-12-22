# Unit-test project_skill_markdown directly

- worktree: factory/2437-ocean-agent-project-instruction-de5571
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-agent project_instruction (#2437)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-agent project_skill_markdown`; `cargo fmt -p ocean-agent --check`.

Added direct tests of `project_skill_markdown()`: empty with no config or no grants, only granted sources returned with the right `ProjectSource` and contents, missing skill dirs skipped, and a symlinked skill root refused.
