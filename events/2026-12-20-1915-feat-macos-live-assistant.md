time:      [19:15] [12-20-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

Gave the desktop pilot a way to look at pictures with a local vision model on this Mac (the `look` command, with exact-place click and drag), because the planner had been blind on the image-crop task. Ran that task live twice: the crop itself now happens (33 s, then 23 s) but the checker still scores 0 of 4, first because the export landed in a stale same-named folder, the original was overwritten by Preview's save-in-place and a declined Save was redone with Return, then because the planner asked to look in words with no command. Fixed each cause generally: a declined control stays declined by any route (a tightening of the gate), smaller and cached looks (10 s to 5 s measured), disk check for a Return-key save, save-in-place know-how, `look` in the second pass, and a pre-task sweep of windows a killed run left open. Merge chapters went from 1 of 3 to 2 of 3 in the same batch. Suites: pilot 549, bench 75, plugin 45, all passing. Hard tier stands at 17 passes in 80 cold runs; no Skydive comparison has run.
_________________________________________________________________________________
