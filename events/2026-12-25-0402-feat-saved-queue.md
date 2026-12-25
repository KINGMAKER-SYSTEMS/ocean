time:      [04:02] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/saved-queue
type:      [bug-report]
area:      [backend]

An independent reader opened a table of this version with the two versions before it and came back. The older store ends a message without looking at what is beneath it, so work beneath an interrupted message would have started after the way back and forward. Opening the store stops such rows now. A row that cannot be read does not keep the store closed. The contract also names two cases as planned: who is told when a message ends without a turn, and that an undo goes before the next queued message.
_________________________________________________________________________________
