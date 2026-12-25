time:      [00:55] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/undo-turns
type:      [bug-report]
area:      [backend]

Joining this with live output broke a rule that live output brings: every program starts through ocean-spawn, and a test lists the files that do not do so yet. The Git of the undo record started by itself. It goes through the shared starter now, so a daemon that is forced to end kills it with the commands of its turns, and nobody takes the next step after a Git that was killed: an edit would otherwise go ahead without a record. The test of the forced end has such a Git too. A start in a session of its own costs half a millisecond more at most. An independent reader also found that a handover did not mention an undo: after /rewind and /handoff the next chat read "I added X" and could do it again. The handover names those files now, until the chat itself has been told.
_________________________________________________________________________________
