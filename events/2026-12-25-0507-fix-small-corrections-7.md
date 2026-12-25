time:      [05:07] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-7
type:      [gh-actions]
area:      [testing]

A test of ocean-spawn held a Mac of GitHub for 45 minutes, until the job was cancelled. It starts a command that hangs before it runs, and waited to see that start under way. On GitHub's Mac the start had ended at once, probably because macOS sometimes ends a process between fork and exec, so the test waited forever. It tries again now, a panic in the process that stands for the daemon ends that process instead of waiting for the hanging start, and after two minutes it ends in any case. Shown with a start that dies the first time, with one that always dies, and with the old test, which hangs. In the owner's Ocean none of 2,395 commands since the last update ended that way.
_________________________________________________________________________________
