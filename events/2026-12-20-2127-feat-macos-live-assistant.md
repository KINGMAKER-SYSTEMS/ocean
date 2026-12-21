time:      [21:27] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Ran the desktop pilot on nine long real-app tasks twice, plain and with the planner thinking before every step: 3 of 9 and 4 of 9. Both passes ran while the shared planner endpoint was about four times slower than earlier in the evening (first token 2.4 s and 6.2 s at the median against 0.7 s), so they measure the assistant on a busy shared model and do not settle whether thinking helps. The up-front plan timed out on eight of nine tasks in the plain pass, and in the thinking pass the crop task went all the way to the export panel before the planner marked an ordinary Save as high risk and the bench declined it. Changed two things as general behaviour: a plan that is already being written at its deadline is let finish, and the instructions say that saving to a new file takes no risk mark (the gate itself is untouched). Suites: pilot 558, bench 76, plugin 45, all passing. Hard tier: 29 passes in 109 cold runs across all builds; no Skydive comparison has run.
_________________________________________________________________________________
