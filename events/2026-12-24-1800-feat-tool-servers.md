# A tool server client that gets every answer right

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 18:00 UTC
- agent: claude (Claude Code)
- type: feature-request
- area: ocean-os ocean-mcp, ocean-runtime tool results
- validation: `cargo test --locked -p ocean-mcp -p ocean-runtime -p ocean-agent`; `cargo clippy --locked -p ocean-mcp -p ocean-runtime --all-targets -- -D warnings`; `cargo check --locked --workspace --tests`; `cargo xtask docs-check`.

The MCP client took any message with an id for an answer, gave every call 30 seconds and lost most of what a server returned besides text. Now an answer needs a `result` or an `error`; a server's `ping` is answered and its other questions are refused and named in the result. A call may run as long as `timeout_secs` of its server or the general tool limit, and a stopped or late call is cancelled at the server. Structured data, links and embedded text reach the model as text; sounds and files become session artifacts through the new `AgentToolResult.files`. Over HTTP the client sends the agreed protocol version, listens for tool changes, opens a new session after a 404 and sends that one request again, and follows redirects only inside the configured server.

Protocol version 2024-11-05 is still accepted, because the servers in Ocean's own example configuration speak nothing newer. Progress events and passing a server's questions on to the user wait for other work.

This branch also carries the repair of the three `ocean-mcp` tests that failed on main (#1688, #1689, #1690) from the test work running in parallel.
