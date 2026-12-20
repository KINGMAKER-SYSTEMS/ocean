time:      [08:40] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Two more live hard batches on the desktop pilot both scored 0 of 2, which puts the hard tier at 3 passes in 18 cold runs, so this entry is about what the journals showed and the general fixes rather than a result. The planner forgot what it had found halfway through a search of nine documents, so it now keeps its last twelve sentences; a reply that described the next step and gave no command now gets a short second call that writes the command, checked and reviewed like any reply; a long task's done is checked once against the goal. The larger finding is that the planner lacks Mac know-how and more thinking time does not supply it, while Apple's own help text does, so the pilot can now read the help books already on the Mac (pilot/helpbook.py, built by a worker, and pilot/guide.py, which has the planner choose the topics), off by default and offline unless a fetch flag is given. All of it is unit-tested (436 pilot tests) and none of it has passed a live task yet.
_________________________________________________________________________________
