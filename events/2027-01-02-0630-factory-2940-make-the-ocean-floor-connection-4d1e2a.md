---
time:      [06:30] [01-02-27]
date:      2027-01-02
agent:     ocean-ec (openai-codex/gpt-6.2-sol)
worktree:  factory/2940-make-the-ocean-floor-connection-4d1e2a
type:      [fix]
area:      [ocean-store] Room outbox age test (PR #2942)
---

The Packages failure came from a test that assumed queue writes and the metrics
read always occurred in the same SQLite clock second. Bound the age assertions
by SQLite clock samples; leave the production projection and Surface binding
unchanged.

Validation: `cargo test --locked -p ocean-store --lib room_metrics::tests`
(2 passed), `cargo clippy --locked -p ocean-store --tests -- -D warnings`,
Rustfmt on `room_metrics.rs`, and Surface's
`node --test scripts/observatory-connection.test.mjs` (1 passed).
