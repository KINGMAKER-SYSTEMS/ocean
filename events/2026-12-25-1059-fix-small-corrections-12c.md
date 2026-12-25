time:      [10:59] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-12
type:      [bug-report]
area:      [testing]

The order of the lines was not what made the test for a killed runner fail now and then. The runner has to read what the command printed and save it, and nothing waited for that: under load the test failed in 32 of 60 runs. It waits for the saved line now. SESSION_MESSAGES.md and the rules of ocean-store name the one exception to "the first final state stays", the job whose message an older Ocean has ended.
_________________________________________________________________________________
