# One table for what a provider failure means

- worktree: fix/one-failure-table
- date: 2026-12-22
- time: 13:00 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-protocol src/failure.rs, src/error.rs, src/retry.rs, src/readiness.rs, src/providers/google.rs; ocean-runtime src/agent_loop.rs; ocean-agent src/account_pool.rs, src/lib.rs
- validation: `cargo test --locked -p ocean-protocol -p ocean-runtime -p ocean-agent -p ocean-providers` (1,893 passed), `-p ocean-daemon` (3 Longhouse skill tests fail on this Mac, the same 3 fail there on main; the rest pass); library clippy with `-D warnings`; `cargo fmt --check`; `cargo xtask docs-check`

Request retry, round retry, account switching, readiness and provider failover each decided for themselves what a provider error means, and they disagreed: a spent quota was final for the request but sent three times by the round, and it was forgotten when the provider stated no reset time. `Error::failure()` now reads one table of documented provider codes and HTTP statuses, and the old functions ask it. A spent quota or balance and a model outside the plan are no longer retried on the same account by the request or by an ordinary round. HTTP 402 moves to the next login and then to another provider, as the same refusal sent as a 429 already did. A login whose plan lacks the model hands the request to the next login and does not rest, because its other models still work. A spent 429 without a reset time is remembered for 30 minutes. A 403 that names no known code stays final, and a rate limit named in a 4xx other than 429 is not retried. A reroute after a spent quota now says `usage limit reached` instead of `rate limited`; the text of errors is unchanged.
