time:      [06:52] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/native-runs-in-the-open
type:      [review]
area:      [backend]

Three small corrections after the last review. When a command-line program refuses a turn and another model takes it over, a cut-off reply of that model no longer carries the record of the program. Two commands that look the same because a part of each is hidden are both told to the next model. The local contract of ocean-agent now says that the conversation of Grok or Antigravity is kept in memory. A test covers each of the first two.
_________________________________________________________________________________
