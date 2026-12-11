# Confined trusted project skill snapshot API (#720)

- date: 2026-12-11
- time: 03:34 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- worktree: factory/720-add-a-confined-api-for-trusted-p-aef289
- type: implementation
- area: platform/ocean-os/crates/ocean-agent

Ported only the grant-only snapshot API from d66f3a70: source/path attribution,
fixed safe errors, 256-entry source listings and nontruncated 64 KiB UTF-8
Markdown. Reuses the checkout resolver and confined regular/single-link reads.
Preserved existing OpenCode callers with an alias; no new daemon activation,
settings ingestion, dependencies, scripts or executable authority. Added compact
offline fixtures; isolated an existing outside-link fixture from checkout TMPDIR.

Validation: project_skill (3 passed), project_instruction (11 passed), scoped
rustfmt, cargo xtask docs-check and git diff --check. HOME remains unchanged.
