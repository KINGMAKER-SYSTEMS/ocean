time:      [09:43] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/command-jobs
type:      [bug-report]
area:      [backend]

Two points of the reader of the join. A turn that goes on with another provider looks in its finished rounds for the note that told the model to answer without tools. It now takes only the note that the loop itself writes: the result of a job is a note too, and a command that printed that sentence could end the turn. The result of a job that comes right before a long request stays in the request when the oldest messages are hidden, because it comes only once and no model has read it yet.
_________________________________________________________________________________
