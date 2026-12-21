time:      [03:15] [12-21-26]
agent:     [claude] [opus 5.5]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

The desktop pilot now lets one model plan and see: the planner on the shared model server reads pictures (it had been recorded as text-only), so the front window's picture goes into its own request with everything else painted grey. With that, a live run trimmed a recording correctly for the first time and another went through the whole crop task for the first time; neither passed. Fixes from those runs: two give-up rules that ended tasks early, a save panel's folder is named before saving when the task has not used it, ordinary steps are named as needing no risk mark (the gate is unchanged), the pilot says at startup whether it can see, and it runs File > Duplicate itself before the first change to a file that has to stay as it was, decided by one side question (18 of 20 right offline, not yet seen live). One batch was started without the sight flags and is not counted. Hard tier: 48 passes in 155 cold runs. No Skydive baseline has been run. Pilot tests: 589 OK.
_________________________________________________________________________________
