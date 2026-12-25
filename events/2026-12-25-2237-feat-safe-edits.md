time:      [22:37] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/safe-edits
type:      [refactor]
area:      [testing]

The hooks in the tests of ocean-agent and of the daemon write each record with one append, like the one of the queue test that failed on macOS: two writes for one line can mix with those of another hook, or be read half (#2749). The guide of ocean-runtime says what an `edit` with the same old and new text answers since the safe edits: that there is nothing to change.
_________________________________________________________________________________
