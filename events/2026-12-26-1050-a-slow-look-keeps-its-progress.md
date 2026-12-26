time:      [10:50] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/wait-for
type:      [bug-report]
area:      [backend]

A look for a line may read 64 MiB, and since it asks its disk with a limit of 30 seconds, a look on a slow disk could be thrown away with all that it had read, and the next one began at the same place. A look now begins no other part of the file after five seconds, and the next one goes on there.
_________________________________________________________________________________
