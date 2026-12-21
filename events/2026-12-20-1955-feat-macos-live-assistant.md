time:      [19:55] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Found that the desktop pilot showed its planner only the last six actions of a task, which fits how long tasks failed (work done early was forgotten and redone), and changed every look to carry the whole task's earlier steps in compact form. A live batch of five long tasks then passed three (collect by content 4 of 4, hex colours, process ID) where the same five had passed one; merge chapters stayed at 2 of 3 and crop at 0 of 4, one run each. For the crop failure, where the planner could not tell its crop had happened, added a before-and-after check that asks the local vision model what a step did to a picture; offline on kept frames it named a crop, a selection and no change correctly. Also measured that single-step choice is already about half a second on the Studio planner and that its endpoint can return option probabilities, and looked up the JEV decision models as a candidate fast decider (download asked for, not approved). Suites: pilot 555, bench 75, plugin 45, all passing. Hard tier: 20 passes in 86 cold runs; no Skydive comparison has run.
_________________________________________________________________________________
