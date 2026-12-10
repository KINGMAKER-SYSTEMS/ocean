worktree: factory/532-resolve-trusted-project-slash-co-43d870
date: 2026-12-10
time: 14:05 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
type: feature
area: ocean-agent, ocean-agent-sdk, ocean-daemon, ocean-tui

Resolve opted-in Claude/OpenCode Markdown commands as Ocean prompts. Keep
workspace/trust checks and literal expansion in Ocean OS, expose a bounded
metadata catalog, and route TUI palette intent through normal turn admission.
Native names remain reserved; duplicates and unsupported templates diagnose
sources. No foreign execution, include, agent, model or tool semantics are
imported. TUI imported commands require an idle composer; ordinary queues are
unchanged. Add source fixtures and narrow palette/admission regression tests.

Two existing daemon test compilation errors blocked the required filtered
command: update the Room run fixture's optional sequence arguments and move
its mock HTTP closure capture. No production Room behavior changes.

validation: daemon project_compat_command (5 passed); TUI project_compat_command
(8 passed); locked workspace metadata and changed-file rustfmt passed.
Repository-wide fmt reports pre-existing drift in ocean-hashline integration
fixtures, ocean-oauth providers and TUI slash scorer tests; preserve unrelated
formatting. Production changed-package Clippy passed with existing warnings. All-target
Clippy is blocked by the pre-existing unused_io_amount denial in TUI
`daemon_boot.rs:485`.
