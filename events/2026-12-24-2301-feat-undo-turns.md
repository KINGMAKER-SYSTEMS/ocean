# Undo a turn the moment it ends

- Date/time: 2026-12-24 23:01 UTC
- Agent: claude (claude-opus)
- Branch/ref (worktree: feat/undo-turns)
- Type: bug-report
- Area: ocean-daemon
- A turn shows as completed a moment before it gives its session back. An undo sent in that moment got 409 "this chat is still working", which also made a test fail now and then. The route now waits up to two seconds for the session before it says so.
- Merged main twice. The undo store finds the state folder through ocean-providers, and the copies of Ocean's data use the shared list of private files.
- Validation: on Linux clippy with warnings denied for ocean-runtime, ocean-agent-sdk and ocean-plugin, clippy for ocean-daemon, ocean-agent, ocean-tui, ocean-hands, ocean-longhouse and ocean-cli, the full tests of all nine, and docs-check. The test of the real daemon ran ten more times without a failure. The new test gets 409 without the wait.
