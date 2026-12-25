time:      [10:30] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-12
type:      [bug-report]
area:      [backend]

The reader of the last entry found that a job that goes on after a way back was out of reach: its message kept the end that the older Ocean had written, and every stop of a chat or of a message looks only at open ones. The daemon opens the messages of jobs that still run again when it starts, so /stop and a cancelled task reach them, and the message says "running" again. The test for a killed runner waited for a line that the shell wrote before the one it checks; the order is turned around.
_________________________________________________________________________________
