# Claude requests put the rolling cache marker on the newest message

- worktree: fix/claude-cache-newest-message
- date: 2026-12-22
- time: 09:30 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-protocol src/providers/anthropic.rs
- validation: `cargo test --locked -p ocean-protocol --lib anthropic`; `cargo test --locked -p ocean-protocol --no-fail-fast`; `cargo clippy --locked -p ocean-protocol --all-targets`; `cargo fmt --check -p ocean-protocol`; `cargo xtask docs-check`

Requests in the Anthropic Messages format marked the second-to-last message for prompt caching, and only when there were at least two. The newest message was billed at the full input price and then written to the cache one round later, and the first message of a session was not cached by its own request. The marker now sits on the last cacheable block of the newest message, also when it is the only one in a session, and moves back to an earlier message when the newest holds only thinking. The markers on the last tool and the system prompt are unchanged, so a request carries at most three of the four allowed. This covers Claude by API key and by subscription and the Kimi coding plan; other encoders are unchanged. A one-shot request (one message, no session id: the turn advisor, room summaries, council workers) still gets no message marker, because nothing reads it back. The last message of a session is written to the cache even if nobody continues the session.
