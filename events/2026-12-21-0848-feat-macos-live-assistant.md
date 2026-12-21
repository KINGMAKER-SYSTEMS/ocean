time:      [08:48] [12-21-26]
agent:     [claude] [opus 5.5]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [testing]

Desktop assistant, batch 56: all 14 hard tasks the bench may run on this Mac, once each, 9 passed against 7 the last time. The model server was less busy too, so not all of that is the assistant. Four of the five failures ended at an approval card with nobody there to answer, three of them at the final save. The fifth was a bug: a repeated file search got stuck in a Documents folder kept mostly in iCloud and replaced a full list with a shorter one. Searches no longer open files that are only in iCloud, share their time between folders, and keep earlier finds. Opening Finder by name works now. Raw count: 79 passes in 236 runs. No Skydive baseline has been run.
_________________________________________________________________________________
