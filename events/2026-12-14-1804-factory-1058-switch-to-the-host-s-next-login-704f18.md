time: 2026-12-14 18:04 UTC
agent: codex-rt
worktree: factory/1058-switch-to-the-host-s-next-login-704f18
type: fix
area: Ocean local provider account rotation

A pre-stream credential rejection moves the request to the next ready login
for the same provider. The daemon remembers the rejected credential in memory
and reports it as rejected in the login status responses.

Validation: A loopback Codex fixture returned 401 token_revoked for the main
login, completed the turn on the backup, and served the next turn on the backup
alone. The test checked the rejection through the status accessor used by the
daemon. Ran `cargo test --locked --offline -p ocean-agent --lib account_pool`.
Also passed the daemon's account status projection test, targeted Rust
formatting, and Clippy for the agent library and daemon binary. Clippy
reported existing warnings outside the changed code.
