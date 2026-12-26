time:      [08:24] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/turns-wait-for-their-disk
type:      [bug-report]
area:      [testing]

The test a_wall_changes_neither_the_result_nor_the_priority_nor_the_end failed once on a busy Linux builder: tail had printed nothing after the stop. Its script said that it was ready as soon as the left side of the pipe had written. The process of the right side can still be a shell then, which a stop ends like any other. The left side now waits a second before it says so. The cause was found by reading and not reproduced.
_________________________________________________________________________________
