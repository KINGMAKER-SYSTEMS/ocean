time:      [04:54] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/tool-server-sign-in
type:      [review]
area:      [backend]

Corrections after a review of tool server sign-in and `ocean mcp`. A login now ends only when the sign-in server says that it does not count any more; every other error of a renewal keeps it. A sign-in that still waits ends without a login when its server is removed or gets another address, and one that is just being saved does not outlive a sign-out. A server that lists its tools for everybody but refuses a call shows as `needs_sign_in`, and the error of the call says so. A test of a ready server shows and takes in the tools it has now. `import` names the entries whose arguments or address may hold a key, takes over the id and port of a sign-in, and leaves out an entry it cannot read instead of stopping. `add`, `import` and `remove` refuse for a daemon on another machine. `/mcp` keeps the backslashes of Windows paths. Checked with the tests and Clippy of ocean-mcp, ocean-cli, ocean-oauth, ocean-agent, ocean-tui and the tool server tests of ocean-daemon.
_________________________________________________________________________________
