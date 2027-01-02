---
time:      [05:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2898-session-messages-md-still-says-s-95830f
type:      [docs]
area:      [platform/ocean-os] SESSION_MESSAGES.md programs still to move
---

In `SESSION_MESSAGES.md`, "Programs and parts still to move" now lists the Surface check scripts, the iMessage bridge and Grok Bot as Done (they send a `message_id` since #2807, #2800, #2808/#2852). The "Send no id" row names only `ocean-heartbeat`, which PR #2782 owns. No code or README changed.

Validation: the row text checked against `smoke.sh`, `TurnMessageID.swift` and `control.py`; `the_document_says_what_is_built` run.
