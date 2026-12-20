time:      [04:29] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [backend]

Two live re-runs of three failed real-app tasks. The first failed all three and each failure was the pilot delivering input wrongly: a folder name typed before Finder's name field had the keyboard, a font size set in a toolbar box that never took the keyboard so the following Return replaced the selected title, and a version number forgotten once the window changed. The helper's ax_focus now reports whether the keyboard moved and the pilot clicks into the field or types nothing, keys after typing into a field are held when the keyboard is elsewhere, typing after a command waits for a text field, and the planner's last four sentences are shown back to it. The second re-run passed two of three (PDFs into a new folder, macOS version into a note); bold a title failed on an unreadable triple-click command repeated at temperature 0.
_________________________________________________________________________________
