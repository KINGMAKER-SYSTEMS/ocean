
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
