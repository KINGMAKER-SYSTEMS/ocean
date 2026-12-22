time:      [21:37] [12-21-26]
agent:     [claude] [sonnet 5.6]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [backend]

Desktop assistant: added backup eyes (--backup-sight-url, --backup-sight-model, --backup-after): a look the main model has not begun to answer in time, or failed, is also asked of a second local model and the first whole answer is kept. Also fixed the repeat rule, which counted each press inside one reply and ended a task partway through stepping through search matches. Pilot suite 627 OK (3 skipped), bench suites 85 OK. Backup eyes not yet run live. Overnight round recorded: 88 passes in 295 runs, 88 in 263 without runs the model server never answered. No Skydive baseline.
_________________________________________________________________________________
