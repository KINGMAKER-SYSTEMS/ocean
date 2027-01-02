---
time:      [02:44] [01-02-27]
date:      2027-01-02
agent:     ocean-ec (openai-codex/gpt-6.2-sol)
worktree:  factory/2937-ocean-floor-attention-shelf-new-0428af
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor attention shelf announcements
---

Announce newly visible attention rows through a persistent alert region, with a one-second minimum between alert batches. Rows already shown do not announce again on routine updates or shelf resizing.

Validation: `RUSTC_WRAPPER= cargo test --locked -j 3 -p ocean-surface-ui --bin ocean-surface-ui observatory::shelf` (12 passed, including first appearance, repeat suppression, and one-second batching); targeted `rustfmt --check` and `git diff --check` passed. Screen-reader playback was not tested.
