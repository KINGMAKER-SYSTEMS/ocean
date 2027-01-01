---
time:      [02:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2889-document-the-tiny-role-and-mark-afcb2d
type:      [docs]
area:      [platform/ocean-os] `tiny` role documented; OMP port map W4 updated
---

The operator guide now says, beside the `[roles]` text, that `tiny` names the chat-title model, when it is tried first, the fallback order, and that memory extraction and thinking-difficulty classification do not use it yet. The OMP port map W4 row marks cycle-safe role aliases and the thinking suffix (#2846) and `tiny` for titles as built; `tiny` for other background jobs stays open. `docs/OPERATIONS.md` is untouched (PR #2806).

Validation: `cargo xtask docs-check` from `platform/ocean-os`.
