time:      [06:27] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/tool-server-sign-in
type:      [gh-actions]
area:      [testing]

The macOS build failed in redirect_chain_uses_one_deadline of ocean-runtime, which this branch does not change and which also failed on main. The fetch ended at its deadline, but the test read the clock and allowed 400 ms for everything else. The build now has the correction that is already on other branches: the test compares the order of two timers and reads no clock. Merged origin/main as well, where the extension routes and the tool server routes together make 198.
_________________________________________________________________________________
