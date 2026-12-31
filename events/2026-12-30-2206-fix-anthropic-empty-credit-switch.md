time: [22:06 UTC] [2026-12-30]
agent: [Foreman sub-thread (Ocean claude-code/claude-opus-5-6) on Risings-Mac-mini]
worktree: [fix/anthropic-empty-credit-switch @ aceda41ba]
type: [bug fix]
area: [ocean-protocol] [ocean-agent] [failure table] [account pool]

# Move to the next Anthropic key when an organization is out of credit

Anthropic refuses an API organization without credit, or past the spend limit its owner set, with HTTP 400 `invalid_request_error`, the same status and type as a malformed request. The failure table read that as `BadRequest`, so the turn failed and the account pool never tried the second key.

`failure.rs` now reads those replies as `NoBalance` and `QuotaSpent`. It needs status 400, Anthropic's error envelope, type `invalid_request_error` and a message that starts with Anthropic's own sentence, so a validation message that quotes the prompt stays a bad request. The pool, the login health table and provider failover follow from the table without a change: the empty key rests for a minute, doubling to at most 30 minutes, and is then asked again, so new credit is picked up on its own. The date in the spend-limit message is not read, so a limit raised earlier also counts within 30 minutes.

The wording comes from replies of the live API quoted in public bug reports of 2026 (credit balance, API usage limits, workspace API usage limits). No refusal of our own organizations was recorded.

Validation (rt-server-1, Rust 1.97.0): `cargo fmt --all --check`, `cargo clippy --locked -p ocean-protocol -p ocean-agent --all-targets -- -D warnings`, `cargo xtask docs-check` and `cargo test --locked -p ocean-protocol` pass. The new classification test and two of the three new pool tests fail with the table line removed; the third guards ordinary bad requests and passes either way. See the pull request for `ocean-agent`.
