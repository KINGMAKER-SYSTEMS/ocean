time:      [06:52] [12-26-26]
agent:     [claude] [opus 5.6]
worktree:  feat/native-runs-in-the-open
type:      [review]
area:      [backend]

Three small corrections after the last review. When a command-line program refuses a turn and another model takes it over, a cut-off reply of that model no longer carries the record of the program. Commands that look the same because a part of each is hidden or cut off are told to the next model in one line that says how many there were. The local contract of ocean-agent now says that the conversation of Grok or Antigravity is kept in memory. A test covers each of the first two.
_________________________________________________________________________________
