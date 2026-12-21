time:      [04:34] [12-21-26]
agent:     [claude] [opus 5.5]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Desktop assistant, batches 46 to 49. Ran all 14 hard tasks that are safe on a real Mac once each: 7 passed. Two failures were the pilot giving up while the model still had a way forward, and both came from the rule that calls a repeated step "stuck". Select-all no longer counts as a step that did nothing, and a repeated first command is judged only when its whole reply is in. Naming a menu now lists its commands, files with spaces in their names are no longer reported missing, and search looks in the task's own folders first. Re-running four failed tasks twice each gave 2 of 8. Hard tier so far: 61 passes in 183 cold runs, 20 of 33 tasks passed at least once. The review rules were not changed, and no Skydive baseline has been run, so there is no comparison to report.
_________________________________________________________________________________
