time:      [06:04] [12-21-26]
agent:     [claude] [opus 5.5]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [testing]

Desktop assistant, batch 53, and two corrections. The benchmark's chapter and invoice PDFs showed gibberish on screen because their font was not in the file; fixed, with a test. Joining three PDFs then passed for the first time, 1 of 3. The words had been available as text all along, so the earlier failures stand. The hard tier tally in the notes was added up by hand and was wrong: the raw results give 68 passes in 210 runs with 16 of 33 tasks passed at least once, not 20, and bench/tally.py now counts them. Also, naming a menu now lists that menu, and a planner reply that times out while thinking is retried without thinking. No Skydive baseline has been run.
_________________________________________________________________________________
