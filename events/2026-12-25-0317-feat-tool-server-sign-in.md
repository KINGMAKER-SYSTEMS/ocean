time:      [03:17] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/tool-server-sign-in
type:      [feature-request]
area:      [backend]

Signing in to a tool server (MCP) with a browser, as the library behind the coming command and routes. A server that answers 401 and has no login in its settings needs a sign-in. Ocean asks the server who signs people in for it, asks that sign-in server for its addresses, registers itself or uses the `client_id` of the settings, and gives back the page to open. The answer comes to a local port or is pasted. It checks that every server describes itself and not another, uses PKCE and asks for a login for this one server. The login is kept in `mcp-logins.json` by the address of the server, goes nowhere else and along no redirect, and is renewed once for all calls that need it. New settings of an entry: `client_id`, `scopes` and `callback_port`. Checked with a fake server and a fake sign-in server on loopback: `cargo test --locked -p ocean-mcp --test sign_in`, and the tests and Clippy of the crates touched.
_________________________________________________________________________________
