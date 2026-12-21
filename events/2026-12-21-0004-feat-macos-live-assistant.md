time:      [00:04] [12-21-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Re-ran the desktop pilot's four failing long tasks on the build with the menu read and the folder-jump fix: all four failed again, and a crop run with thinking failed too. The menu read worked live (19 to 101 ms, it named the crop and the selection) but changed no outcome. Measured where a run's time goes: 59 percent waiting on planner replies, 26 percent on local vision looks, 7 percent on the up-front plan, about 5 percent acting. Timed the shared planner alone: 19 to 27 tokens a second against roughly 90 to 100 in the quiet runs, while another model on the same machine was in use, so the slowdown is GPU time shared with other work, not memory and not this plugin. Only the first 2,309 of 3,900 to 4,600 prompt tokens per step are reused from the server's cache; reordering the observation is the next speed change. Hard tier 39 of 132 cold runs; no Skydive baseline.
_________________________________________________________________________________
