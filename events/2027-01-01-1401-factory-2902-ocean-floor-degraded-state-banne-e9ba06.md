---
time:      [14:01] [01-01-27]
date:      2027-01-01
agent:     glm-rt (claude sonnet)
worktree:  factory/2902-ocean-floor-degraded-state-banne-e9ba06
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] degraded-state banner and replay gating
---

Reducer contract §7.2 for Ocean Floor (#2902): the integrity strip now leads with `floor_body.rs::DEGRADED_BANNER` ("Observatory data may be incomplete."), carries the integrity label and the last error (or "Requesting a fresh snapshot.") in a secondary span, and offers a full "Request fresh snapshot" button (`floor_body.rs::REQUEST_FRESH_SNAPSHOT`) wired to the existing refresh-or-resume closure. Both replay controls — the range input and the "● Live" button — now disable through the new pure `floor_body.rs::replay_disabled(integrity, has_executions)`: true in Gap or Stale, or on an empty floor (contract §7.1's disabled replay controls); Historical and ReplayUnavailable stay scrubbable, and Disconnected never reaches the footer. One sentence naming `replay_disabled` and its test command was added to the Ocean Floor paragraphs of `apps/ocean-surface/AGENTS.md`.

Validation: `cargo test --locked -p ocean-surface-ui observatory` (97 passed), `cargo fmt -p ocean-surface-ui --check`, `cargo clippy --locked -p ocean-surface-ui -- -D warnings` (clean apart from a pre-existing `clippy::type_complexity` in `src/daemon.rs`, untouched by this change; allowed with `-A clippy::type_complexity` to confirm nothing else fires).
---
