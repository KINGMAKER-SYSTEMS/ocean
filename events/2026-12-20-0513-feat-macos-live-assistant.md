time:      [05:13] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [backend]

Re-ran the eight easy real-app tasks live with the model host quiet: seven passed, in 2.5 to 36 s to green checks, with a median model reply of 1.8 s. The failure was the pilot's: when Finder edits a new folder's name, the field that has the keyboard is not in the window's element tree, so the planner saw no focused field, typed at the row, and the pilot pressed the row, ending the edit. The helper now adds the app's focused text field to a snapshot when the walk found none, and the pilot types into a name being edited at the keyboard and refuses to type into a plain row. Checked live on a scratch folder.
_________________________________________________________________________________
