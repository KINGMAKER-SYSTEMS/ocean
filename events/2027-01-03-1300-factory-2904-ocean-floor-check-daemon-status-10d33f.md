---
time:      [13:00] [01-03-27]
date:      2027-01-03
agent:     glm-rt
worktree:  factory/2904-ocean-floor-check-daemon-status-10d33f
type:      [feat]
area:      [apps/ocean-surface] Ocean Floor error card "Check daemon status" link (contract §7.3)
---

The Unable-to-connect card keeps its Retry button and now adds a "Check daemon status" anchor to `daemon_health_url(base_url)`. The label is `CHECK_DAEMON_STATUS` in `floor_body.rs`, with a unit test for the href with and without a trailing slash and for an empty url.

Validation: `cargo test -p ocean-surface-ui observatory`, `cargo fmt`, `cargo clippy -p ocean-surface-ui`.
