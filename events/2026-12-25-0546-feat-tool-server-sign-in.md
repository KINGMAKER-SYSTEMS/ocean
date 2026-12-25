time:      [05:46] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/tool-server-sign-in
type:      [review]
area:      [backend]

A sign-in to a tool server now counts as succeeded only when the server was connected to with the new login, or after 10 seconds. Before, the old connection stayed in use for a moment, and the test that follows every sign-in could report that a sign-in is still needed or show only the tools from before it. Each request to connect has a number, and the state of a server says which request it is the outcome of, so `test`, reload, sign-in and sign-out all wait for the right one. A sign-in also reaches a server whose settings changed while the owner agreed. The library has one way to sign in now, `begin_sign_in`. Checked with the tests of ocean-mcp, ocean-cli and the tool server tests of ocean-daemon, and Clippy.
_________________________________________________________________________________
