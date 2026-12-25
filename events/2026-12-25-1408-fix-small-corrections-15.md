time:      [14:08] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-15
type:      [bug-report]
area:      [backend]

Two points of the reader who checked how machines, reopened chats and hooks fit together. When a Stop hook made a turn go on, a picture of the person's message was sent and saved again with every round, looked like a new message of the person in a reopened chat, and counted as their latest request for a summary; it is sent once now. DEVICE_ACTIONS.md says what to take out of devices.toml before somebody goes back to an Ocean from before joined machines.
_________________________________________________________________________________
