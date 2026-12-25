time:      [15:33] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [bug-report]
area:      [backend]

Two points of the reader who checked the join of the disk space. On a full APFS disk Ocean held the updater's lock while it deleted the whole build, and a daemon that was killed then would have stopped all updates: now the first files go until there is room, and the lock is held only for the move, as always. The way to delete a copy where it is on such a disk was also used for the folder of a restore, where an interruption could have left one that never ends; it is for copies alone now.
_________________________________________________________________________________
