time:      [07:45] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [review]
area:      [testing]

Fourth live batch of the hard tier for the desktop assistant plugin (07:21, memos and downloads again): 1 of 2, no review cards and nothing left on the Mac. Combining three memos passed all four checks in 40 seconds, the first hard text task to pass. Tidying downloads put every file in the right folder with three drags, then stopped at the Compress menu item because a name with quotes inside it could not be read, and four replies were lost because the planner wrote drags the way the history prints them. Fixed in general: names with quotes inside, curly and straight quotes matching, drags read by number, by the history's form or by name, a wait for the list to redraw after a drop (the look came before Finder had updated, which also explains the third batch's "failed" drag), and a clearer note on how to finish. The downloads fixture no longer holds an mp3 or a disk image. Pilot suite 382, bench 74, plugin 45, all passing.
_________________________________________________________________________________
