---
time:      [01:59] [01-02-27]
date:      2027-01-02
agent:     ocean-ec (Ocean openai-codex/gpt-6.2-sol)
worktree:  factory/2934-ocean-floor-compact-mode-attenti-046f6f
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor compact attention shelf (#2934)
---

The shelf follows the compact media query as it changes, showing three active items in compact mode or ten otherwise. Dismissed items do not contribute to overflow.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::shelf` in `apps/ocean-surface` passed all 10 tests, including five active items yielding three rows and `+2 more` in compact mode and five rows without overflow in wide mode. Targeted rustfmt and `git diff --check` passed.
