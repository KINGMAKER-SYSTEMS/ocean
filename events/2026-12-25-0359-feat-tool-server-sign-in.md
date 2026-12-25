time:      [03:59] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/tool-server-sign-in
type:      [feature-request]
area:      [backend]

Tool servers (MCP) can now be added, signed in to, tested and removed without an editor: `ocean mcp add|list|login|logout|test|remove|import`, and the same words after `/mcp` in the terminal, which runs the same code and shows its text in the panel of `/lsp`. The command changes the entries of `ocean.toml` itself, so that works without a daemon, and keeps the rest of the file. The daemon got routes for reload, test, login and logout. They need the owner's key, which the command sends only to a daemon on the same machine. A sign-in runs in the background of the daemon; if the browser is on another machine, the address it ends at can be pasted. `import` takes over the servers of Claude Code: names, addresses and commands. It skips the values of `env` and `headers` while it parses and lists which variables have to be set in `tools.env`. Removing a server also forgets its login unless another entry has the same address. Checked with stub servers on loopback: the tests of ocean-mcp and ocean-cli, the tool server and route contract tests of ocean-daemon, and the panel tests of ocean-tui.
_________________________________________________________________________________
