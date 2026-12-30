time:      [11:00] [12-27-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2792-surface-voice-planner-turns-send-0a7ceb
type:      [fix]
area:      [apps/ocean-surface, platform/ocean-os/docs]

`start_planner_turn` in `ocean-surface-ui` now mints a message id with `new_id()` for each voice planner turn and sends it, through the new `planner_turn_request` helper. A repeat after a lost answer no longer runs the turn again. `SESSION_MESSAGES.md` no longer lists Voice plans in Surface among the programs that send no id. Validation: `cargo test -p ocean-surface-ui --lib planner_turn_request` in `apps/ocean-surface`.
_________________________________________________________________________________
