time:      [23:51] [12-19-26]
agent:     [claude] [fable 5.2]
worktree:  feat/macos-live-assistant
type:      [feature-request]
area:      [agent-building]

First local checkpoint of the desktop-control plugin under platform/ocean-os/plugins/ocean-desktop-control, the prototype for issue #466. It holds a native Swift helper that is the only process touching the machine (capture, accessibility tree, input, stop latch, overlay), a control loop that plans each step with a local model and drops stale actions when the person touches the keyboard or mouse, a thin Ocean tool plugin with read, act and stop tools, and a benchmark of 22 real-app tasks on scratch data. Unit suites pass against stand-ins (pilot 56, plugin 40, benchmark 26, helper headless checks). It is not validated end to end: the first live real-app runs failed, the plugin has not been loaded into the daemon, and nothing here is wired into Ocean's Rust crates or CI yet.
_________________________________________________________________________________
