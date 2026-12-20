time:      [10:03] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Live hard batches 13 and 14 of the desktop pilot passed nothing but showed why spreadsheets failed. The helper now asks each app for its full accessibility tree, because Numbers hides its table cells from a client that does not ask. A probe on a scratch sheet showed that Numbers takes the accessibility press on a cell and selects nothing, so the pilot now clicks a cell to choose it, names cells by place counted from the top of the table, reaches unlisted empty cells by place, lists a web table once and carries what it says across apps. The risk gate no longer reads a table style named "Empty column headers" as the Empty command; that change is with an outside reviewer. Two benchmark faults of mine were fixed: Numbers saved four test sheets into iCloud Drive on its own (closed and moved to the Trash), and a forced quit made it bring earlier tasks' sheets back at the next start; teardown now discards documents born during a task and the audit watches iCloud Drive. 496 pilot tests and 95 benchmark tests pass; the hard tier stands at 6 passes in 48 cold runs.
_________________________________________________________________________________
