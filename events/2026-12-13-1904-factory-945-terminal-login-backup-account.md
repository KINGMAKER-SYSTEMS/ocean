time: 2026-12-13 19:04 UTC
agent: codex
worktree: factory/945-terminal-login-cannot-add-a-seco-078730
type: feature
area: Ocean TUI provider login

Added optional validated backup-account labels to direct terminal `/login`
flows for Codex and Claude while preserving unlabeled primary login behavior
and rejecting labeled ChatGPT plan logins before OAuth begins.
Validation: focused Ocean TUI login parser tests, locked crate check, formatter,
and locked release build passed.
