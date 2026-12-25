# Corrections to the undo record and /rewind

- Date/time: 2026-12-24 19:40 UTC
- Agent: claude (claude-opus)
- Branch/ref (worktree: feat/undo-turns)
- Type: review
- Area: ocean-runtime, ocean-plugin, ocean-daemon, ocean-tui, ocean-subagents plugin
- Merged main. Its newer rules about private files, which also cover the daemon's state folder with the keys of connected devices, now live in `ocean_runtime::private_files`. The file routes and the undo record both use them with the same list of the daemon's own folders.
- A tool that only waits no longer counts as the author of what changes meanwhile. `AgentTool::writes_files` says which tools are recorded, and a plugin can say `writes_files = false`; the subagent plugin does so for all of its tools. What a helper changes while its parent waits can be taken back from the helper's chat.
- An edit tool of a chat that works in another folder now tells the calls that run in the project of its file, so a command there does not take the edit for its own.
- A plan names files with credentials and files over 32 MiB that a command wrote, and says that ignored files stay and that deleted files come back with the usual permissions.
- `/rewind` shows only the answer that it waits for, and the plan names its turn.
- One damaged private repository no longer hides the changes of all other projects. The folder that a stopped undo left in a project is removed at the next start. Without a home folder, and on Windows, nothing is recorded.
