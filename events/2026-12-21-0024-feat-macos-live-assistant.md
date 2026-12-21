time:      [00:24] [12-21-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Ran the desktop pilot's five passing long tasks with no plan before the first step: 5 of 5 again. The first step came at 4 to 7 s on four of the five instead of 15 to 28 s, but the planner needed 114 replies where it had needed 81 and the five tasks took 891 s against 814 s, both on the busy shared planner. The plan trades a wait up front for fewer steps and is not what makes these tasks pass; the default stays on. Also tested offline whether putting the slow-changing parts of the observation first lets the model server reuse more of the prompt: it did not, so the observation order is unchanged. Hard tier 44 of 137 cold runs; no Skydive baseline.
_________________________________________________________________________________
