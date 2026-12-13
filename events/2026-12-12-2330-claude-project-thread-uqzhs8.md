# Backup accounts for one provider take over when the main login runs out

- worktree: claude/project-thread-uqzhs8
- date: 2026-12-12
- time: 23:30 UTC
- agent: claude-code (Claude Opus 5.5)
- type: feature
- area: Ocean OS providers, agent, protocol, runtime, daemon, SDK, ACP, OAuth
- validation: `cargo test -p ocean-agent --lib account_pool`, `cargo test -p ocean-providers --lib backup_account`, `cargo test -p ocean-protocol --lib error`, `cargo test -p ocean-agent --lib oauth_refresh`, `cargo test -p ocean-daemon --bin ocean-daemon -- provider_auth event_adapter observatory_adapter ocean_373`, `cargo check --workspace --tests`; live daemon against a local stand-in Codex server (main login 429 usage_limit_reached, backup answered the same turn, the next turn went straight to the backup, main took work back after its stated reset)

Ocean lists every login for a provider (`openai-codex`, then `openai-codex#2`,
and so on, plus extra Codex CLI homes) and wraps a turn's route so a request
refused with HTTP 429 moves to the next login with the same model. A spent-plan
429 is no longer retried in place. Refused logins rest until their stated
reset. Each switch is an `account_switched` turn event, and provider status
lists each login and whether it is resting. Backup OAuth blocks are refreshed
like the main ones, and `?account=<label>` on the login route adds one.
Two refresh tests now retry while a parallel test holds the refresh
single-flight lock, which made them hang or fail under parallel runs.
