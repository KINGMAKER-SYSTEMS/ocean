time:      [16:37] [12-21-26]
agent:     [claude] [opus 5.5]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [testing]

Desktop assistant, batch 58: started when the shared model server answered quickly, which lasted minutes. One of nine passed; four got no answer and the bench stopped after two in a row, as designed; the rest ran out of time on slow replies. The planner model does not fit on the test Mac (about 40 GB with its picture reader, 32 GB of memory), so live testing waits on a quiet Studio or a lane of its own there, which is the Studio owner's decision. Raw count: 83 passes in 273 runs, 83 in 249 without the runs the server never answered. No Skydive baseline has been run.
_________________________________________________________________________________
