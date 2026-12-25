time:      [00:57] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-3
type:      [bug-report]
area:      [backend]

Follow-ups from the independent reader of the eleventh group. A Git that is killed leaves its lock files behind, and nothing removed them: in 75 of 600 tries a killed update-ref left one. A call whose ref was locked could then never be ended, and once it was due to go, nothing of that project was dropped any more, so the undo record would have grown past its 14 days and 2 GB without a word. The upkeep now removes locks that are older than ten minutes, before it ends the calls that a stopped process left open, and it does both again before each daily clean-up. A handover also names the files of an undo when the next request had told the model about them but was stopped before an answer. The operator guide says for a daemon that hangs, too, that it kills the Git of the undo record.
_________________________________________________________________________________
