time:      [06:50] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [backend]

Ran the hard tier of the desktop bench on the real apps for the first time: two batches of four, 2 of 4 then 0 of 4, single runs with no notebook. Fixed what the journals showed, all as general abilities rather than task recipes: one step limit of 150 (the command line still defaulted to 40), list rows answer to their first column so a sidebar entry and a file row of one name are told apart, open and activate take a file or window name, the helper reads which text is bold, italic or resized and the planner is shown it, a declined step lets the task go on another way but is never asked twice and removes countdown approvals for the rest of the task, typing at a shell prompt nobody asked for needs a yes, and the bench cleanup quits apps and closes unsaved windows a task left. Suites pass (367 pilot, 64 bench, 45 plugin, helper self-test 330). The fixes are not yet re-run live, and the styled-text reading is untested against a real app.
_________________________________________________________________________________
