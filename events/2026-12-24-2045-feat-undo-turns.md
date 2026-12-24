
# More corrections to the undo record and /rewind

- Date/time: 2026-12-24 20:45 UTC
- Agent: claude (claude-opus)
- Branch/ref (worktree: feat/undo-turns)
- Type: review
- Area: ocean-runtime, ocean-daemon
- Merged main, with its new rules for the end of a bash command.
- A turn that replaces a folder with a link can be taken back. Before, the plan removed the link and left the files of the folder out. A plan also no longer fits when a file or a link has taken the place of a folder since.
- When edit tools of two chats write the same file at the same time, the plan leaves the file alone and names the other chat. Before, each counted the whole difference as its own. A call now waits until edits that overlap it have ended, so it knows which files they wrote. Edits of different files stay apart.
- Tools that work on another machine or device, and the offshore mode switch, no longer count as the author of what changes in the project meanwhile. The documentation says that a tool of an MCP server counts like a command.
- Validation: on Linux clippy with warnings denied for ocean-runtime, ocean-agent-sdk and ocean-plugin, clippy for ocean-daemon, ocean-agent, ocean-tui, ocean-hands, ocean-longhouse and ocean-cli without a new warning, the full tests of these crates except ocean-cli, the subagent plugin's tests and docs-check; the undo, offshore, device and bash tests of ocean-runtime also on macOS. Every new test fails without its correction, except that the one for device actions was not tried that way. 150 random turns, and the undo of each of their undos, came back exactly.
