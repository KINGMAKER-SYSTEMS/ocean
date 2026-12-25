time:      [08:15] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/hook-events
type:      [feature-request]
area:      [backend]

Hooks for every step of a turn, with the names, fields and exit codes of Claude Code, so that a script written for those works here. New in ocean.toml are SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, PostToolUseFailure, PreCompact and SessionEnd, next to Stop, TurnEnd and Notification. A hook can stop a message, a tool or a summary with exit code 2 or with JSON, have a person asked although everything is allowed, and tell the model something; it can never allow anything. on_failure = "block" makes a failed hook stop the action, native = "allow" lets an outside program run a turn whose tools the hook cannot see, and match and projects choose when a hook runs. All hooks of an event run side by side, start through ocean-spawn and end with a stopped turn and with a daemon that has to end at once. A turn reads its hooks once, so a changed file counts from the next turn without a restart, and a turn that moves to another model tells nothing twice. Stop hooks now also run side by side, understand exit code 2, and let a turn go on four times at most. Not built here: the list of runs, a line in the terminal for a hook that stopped something, and the commands to list and test hooks.
_________________________________________________________________________________
