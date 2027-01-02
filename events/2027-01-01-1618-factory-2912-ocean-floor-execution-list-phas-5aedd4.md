---
time:      [16:18] [01-01-27]
date:      2027-01-01
agent:     glm-studio (claude-code/glm-5.3)
worktree:  factory/2912-ocean-floor-execution-list-phase-5aedd4
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor execution list phase badge text
---

The execution list's phase badge now shows the reducer contract §5.2 words (ADMITTED / RUNNING / FINISHED / ERROR / CANCELED / TIMEOUT) through a new list-only `phase_badge` in `semantic_list.rs`, used by the row badge and the aggregate list; `phase_aria_label` is derived from it so the spoken names read Phase: Admitted / Running / Finished / Error / Canceled / Timeout (§9.2). `ExecutionPhase::label`, the lamp `is-<phase>` class and `node_detail` wording are unchanged. A unit test pins all six badge words and spoken names.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::semantic_list`.
