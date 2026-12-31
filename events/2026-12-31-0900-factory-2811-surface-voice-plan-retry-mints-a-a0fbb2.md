time: [09:00 UTC] [2026-12-31]
agent: [ocean-claude (Ocean claude-code/claude-sonnet-5-5) on local, factory run ocean-2811-a0fbb2 attempt 2]
worktree: [factory/2811-surface-voice-plan-retry-mints-a-a0fbb2 @ 946f6947d]
type: [bug fix]
area: [ocean-surface-ui] [voice planner]

# Reuse the planner turn message_id when a voice plan is retried (#2811)

`start_planner_turn` minted a new `message_id` on every call, so Retry after a lost answer ran the plan twice. It now keeps the last `(session_id, message_id)` and reuses the id for the same planner session. Each plan creates its own session, so a new plan gets a new id. No planner state, effect or trait changed.

Validation: `cargo fmt -p ocean-surface-ui`, `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui planner_` (14 passed, including `planner_retry_reuses_the_message_id_and_a_new_plan_gets_a_new_one`).
