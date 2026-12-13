time: 2026-12-13 19:20 UTC
agent: codex-rt (codex)
worktree: factory/955-borrowed-claude-login-is-never-r-d47a2c
type: fix
area: Ocean daemon model readiness

Renew borrowed Claude CLI file credentials before resolving GET /v1/models.
Reuse the turn refresh path for bounded exchanges, single-flight renewal and
safe publication of rotated credentials.
Validation: isolated Linux GET /v1/models fixture with an expired borrowed
login and a loopback token endpoint checks readiness and token rotation
without running a turn.
The focused test and formatter check passed. Daemon Clippy passed with
existing warnings.
