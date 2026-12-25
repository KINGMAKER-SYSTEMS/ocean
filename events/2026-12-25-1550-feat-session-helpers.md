time:      [15:50] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-helpers
type:      [review]
area:      [backend]

A wake runs on the model of the turn before it, also when that model was chosen for the turn only. The web app names its model with every turn and never saves it to the session, so such a chat went on by itself on its first model, with the provider and the login that the person had left. A turn now keeps a model that its session would not choose by itself, and a model that somebody pins later takes its place. An older Ocean ignores the new field. The test for a killed runner of a job waits until the runner has saved what the command printed: it failed on macOS when the kill came first. A second test of jobs had the same gap between two commands and prints its line first now.
_________________________________________________________________________________
