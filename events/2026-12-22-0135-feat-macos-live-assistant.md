time:      [01:35] [12-22-26]
agent:     [claude] [opus 5.6]
worktree:  feat/macos-live-assistant
type:      [bug-report]
area:      [agent-building]

Desktop assistant: found why it could never trim audio. The model that finds things on the screen is badly off in long thin pictures, so its drags landed on the title bar; such parts are now sent inside a better-shaped picture with everything else painted out. What it has seen in earlier looks now stays with it for the task. Pilot suite 662 OK (3 skipped); checked on a real screenshot, not yet on a live task. Skydive comparison handed to the person at the Mac.
_________________________________________________________________________________
