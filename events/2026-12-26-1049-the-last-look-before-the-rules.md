time:      [10:49] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [backend]

Two points of the last review. A strict PreToolUse hook refuses each turn on Grok, Cursor and Antigravity, and the message of such a turn could go to the next model, because it was marked for models before the hooks were asked. It is no longer marked early then. And a turn looks at its disk again after a model was loaded and after the tool servers had their time to start, right before it reads the instruction files on an async thread. A disk that stops answering in the moment between that look and the read can still hold the thread.
_________________________________________________________________________________
