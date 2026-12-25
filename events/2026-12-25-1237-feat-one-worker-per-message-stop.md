time:      [12:37] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/one-worker-per-message
type:      [bug-report]
area:      [frontend]

The floating chat shows Halt by the same rule as the composer now, so a message on its way can be stopped there too. The reader of the join found that the test for this rule never reached the state that it is about; it does now, and fails without the rule.
_________________________________________________________________________________
