time:      [01:58] [12-21-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [agent-building]

Three more live runs of the QuickTime trimming task, all failed, each exposing a defect in the desktop pilot. Numbers typed into a slider were sent as text, never landed, and were reported as done: the helper now sets and reads back a number, and the pilot sets a slider by value, drags its knob when the app ignores the value, and fails the step with the value held when neither works (checked live on a scratch recording). A task ended after three steps with a report naming an export that was never made: a done is now checked when it names a file no folder of the task holds or comes before half the plan ran, and the plan carries no done step. A planner dragging on a picture moved the window off the screen four times: it is now told when a drag only moved the window. The bench closes unsaved windows in apps a task launched. Hard tier 48 of 148 cold runs; QuickTime trimming 0 of 8; no Skydive baseline.
_________________________________________________________________________________
