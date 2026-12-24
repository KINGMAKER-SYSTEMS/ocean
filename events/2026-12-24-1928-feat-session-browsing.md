time:      [19:28] [12-24-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/session-browsing
type:      [merge]
area:      [backend]

Merged main again, which had gained extension changes, connected devices, device actions and the search engine switch. Three files conflicted: the pinned route count is now 180 in the daemon's test and in ARCHITECTURE.md, which is main's 176 and the four routes of session_inspect, and the focus and touch rules of the web client's panels name both new buttons. The door for connected devices lets through a fixed list of routes, and the four new ones are not on it, so they answer the owner only. Validation on Linux: docs-check; the full suites of ocean-core, ocean-store, ocean-context, ocean-runtime, ocean-agent, ocean-daemon, ocean-tui and ocean-mcp with 5,024 passed, where only the three ocean-mcp transport tests fail that fail on main; clippy for these, which reports nothing on a changed line; and clippy with warnings denied and all 1,544 tests of the web client workspace.
_________________________________________________________________________________
