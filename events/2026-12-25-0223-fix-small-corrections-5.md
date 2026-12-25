time:      [02:23] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  fix/small-corrections-5
type:      [gh-actions]
area:      [infra]

Two gaps in the rule for the Mac job, found by the reader of the twelfth group. ocean-walker has a module of 280 lines that only a Mac compiles, too long for the rule of 30 lines, so a change to that package always gets a Mac now and its tests run there. A change near macOS code in the terminal app asked for a Mac that never compiled the terminal app; the job compiles it with its tests now.
_________________________________________________________________________________
