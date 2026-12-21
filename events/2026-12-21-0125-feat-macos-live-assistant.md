time:      [01:25] [12-21-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [agent-building]

Two more live runs of the QuickTime trimming task. The first was tainted: the previous run's recording was still open in trim mode, because a window in the middle of a trim answers a close and stays; the bench now quits an app left holding only an earlier run's scratch windows. The clean run walked the whole route for the first time (trim mode, Trim, export as audio, name, folder, save) but trimmed nothing, because the planner replaced the places a close-up had given it with numbers of its own, and the pilot ran those two drags in the windows of two other apps the person had open, at risk low. Tightened the gate: a click, drag or type at a place named by coordinates is refused when the helper says the place belongs to another app, with the drag checked at both ends. Hard tier 48 of 145 cold runs; no Skydive baseline.
_________________________________________________________________________________
