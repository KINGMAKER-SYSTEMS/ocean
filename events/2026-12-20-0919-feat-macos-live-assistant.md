time:      [09:19] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [testing]

Ran live hard batches 8 to 12 of the desktop pilot on scratch data (hard tier now 6 passes in 40 cold runs) and recorded them in the plugin's AGENTS.md. Help books gave two passes; a local pointing model, reasoning before every reply, and GUI-Owl-1.5-8B acting from screenshots gave no gain, and the last ran at about 24 s a step on this Mac. Added the GUI-Owl acting adapter (pilot/owl.py, --vision-style owl), whole on-screen text within a budget, kept page text across app switches, a wait after opening a file, and a check on an empty done. 483 pilot tests pass. Nothing pushed; no Skydive baseline yet. The open decision is a stronger planner model, which needs the owner's say-so.
_________________________________________________________________________________
