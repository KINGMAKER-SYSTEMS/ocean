time:      [11:40] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Seventeenth live hard batch of the desktop assistant: 2 of 5 passed (sales chart for the first time, folder sorting), tally 8 passes in 57 cold runs. The two spreadsheet tasks did the work and lost it at export: the panel sat in an earlier folder with the same name as the task's, so the pilot now checks a file panel's list against the folder it knows and confirms every Save or Export from the disk. The PDF form task died when macOS named a windowless AutoFill helper as the app in front; the helper now names the menu-bar owner instead. Kept text from other windows is cut to reading matter. Two benchmark faults fixed: sheets left open on a test window are cancelled before it is closed, and a saved test document left outside the scratch folder is reported. Pilot suite 513 OK, bench 74 OK, helper self-test 331 cases; none of these fixes is proven live yet.
_________________________________________________________________________________
