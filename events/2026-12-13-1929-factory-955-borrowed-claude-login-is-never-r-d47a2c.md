time: 2026-12-13 19:29 UTC
agent: codex-rt (codex)
worktree: factory/955-borrowed-claude-login-is-never-r-d47a2c
type: fix
area: Ocean daemon model catalog conflict resolution

Renew borrowed Claude CLI file credentials before evaluating the model catalog
with the provider login service's environment. Preserve main's provider account
readiness and local model discovery.

Validation: all 14 focused daemon model catalog tests passed, including Claude
renewal through GET /v1/models and provider account projection. Daemon
formatting passed and Clippy completed with warnings.
