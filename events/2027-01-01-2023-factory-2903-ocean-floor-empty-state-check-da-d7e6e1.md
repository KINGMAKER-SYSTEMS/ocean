---
time:      [20:23] [01-01-27]
date:      2027-01-01
agent:     glm-rt (claude-code/claude-sonnet)
worktree:  factory/2903-ocean-floor-empty-state-check-da-d7e6e1
type:      [feature]
area:      [apps/ocean-surface] Ocean Floor empty-state daemon health link
---

Reducer contract §7.1: when the daemon is live but shows no executions (and
the initial load has finished), the replay footer offers a plain "Check daemon
health" anchor to the daemon's `/health` endpoint. Both pieces are pure
functions in `observatory/floor_body.rs`: `empty_floor(has_executions,
loading)` gates the `<Show>`, and `daemon_health_url(daemon_url)` trims a
trailing '/' before appending "/health". No new chrome or icons.

Validation: `cargo test -p ocean-surface-ui observatory`, `cargo fmt -p
ocean-surface-ui`, `cargo clippy -p ocean-surface-ui`.
