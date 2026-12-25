time:      [07:27] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/command-jobs
type:      [review]
area:      [backend]

Corrected the change that lets a command outlive its call, after a review. A job whose end could not be saved kept the store of all messages locked while it waited to try again; it now holds the lock only for each attempt. The time limit of a call no longer kills what its command leaves behind, such as a server, and the runner does not reap the shell, because its id is that of the session. A result that the tool jobs returned counts as read only once the session file has it. What the delete guard refuses to a job is in the result of the call or of the job, also when the command cleaned its environment or the daemon was restarted: the guard now finds the refusals of a command in its record instead of keeping open calls in memory. Turns from connected devices get the same bash as the web app, so that switching between both keeps the provider's cache, and their jobs are killed when the device is removed. Other clients of a person hear of the jobs of their chat. When the runner cannot start, the command runs without a job. A runtime note before a prompt joins it on servers that the operator chose, a job that an older Ocean took for an interrupted turn is still owed, and the documents say which clients cannot show or stop jobs yet. Checked with Clippy and the tests of the touched packages on Linux, and with the tests of the runner and the delete guard on macOS.
_________________________________________________________________________________
