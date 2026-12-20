time:      [05:38] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [backend]

The owner asked for general skill, not per-app recipes, and for the assistant to use the Mac's own search. The system search panel takes the keyboard without becoming the frontmost app, so the pilot could not see it. A look with no pid now shows the app that has the keyboard and names the one behind it, the planner is told to search when it does not know where something is, and the line that forbade the search panel is gone. Checked live: the panel, its field and its results are read in about 20 ms. The earlier re-run of the folder and tag tasks passed twice each in 5 to 7 seconds.
_________________________________________________________________________________
