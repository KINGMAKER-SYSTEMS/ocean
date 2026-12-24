# Tool servers: one new session for everybody, errors without addresses

- worktree: feat/tool-servers
- date: 2026-12-24
- time: 19:20 UTC
- agent: claude (Claude Code)
- type: review
- area: ocean-os ocean-mcp, ocean-agent, ocean-daemon route
- validation: `cargo test --locked -p ocean-mcp -p ocean-agent -p ocean-daemon`; `cargo clippy --locked -p ocean-mcp -p ocean-plugin -p ocean-longhouse --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-agent --lib -- -D warnings`; `cargo xtask docs-check`.

A review found five weak points in the new tool server client. When an HTTP server had forgotten the session, the call that noticed opened the new one itself. If that call was stopped halfway, or another call started beside it, requests went into a session that was not open yet, and nothing ended that state. Now a client has exactly one session. The server's own task opens the next one as a new client that nobody sees before its handshake has ended, and the callers wait for it.

Errors held the address of a server with its path, or the path of its program. Both reach the status route and the model, and some servers take their login as a part of the path. Errors now name neither, and an error page that repeats the address loses those words.

An agent that names a tool of a server that is still starting was refused, so work that continued after a restart of the daemon could be lost. Such a turn now waits for the first attempt to connect. If the server still has listed nothing, the turn runs without the tool and the system prompt says so. Other turns wait 10 seconds, as long as the start of the daemon did before.

A changed entry keeps the tools of its server until they are listed anew, also while the server is down.
