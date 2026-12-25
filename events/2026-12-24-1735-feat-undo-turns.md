# Record what every turn changes in a project

- Date/time: 2026-12-24 17:35 UTC
- Agent: claude (claude-opus)
- Branch/ref (worktree: feat/undo-turns)
- Type: feature
- Area: ocean-runtime, ocean-agent, ocean-daemon
- Ocean kept no trace of what a shell command or an outside program changed, so nothing could be taken back. It now copies the project into a private Git repository below the daemon's state folder before and after each tool call that may write, and around each launch of an outside program. This part only writes the record; the undo itself, its routes and its screens come next.
- The project is only read: branch, staging area, files, reflog and hooks stay as they are, and no hook, filter or file monitor runs. Ignored files, files over 32 MiB, files with credentials and nested repositories are left out and named.
- A call keeps only its own changes. What an edit tool of another chat wrote meanwhile is not counted, and what two chats may both have changed is marked with both.
- Recording never makes a tool fail. It is off outside Git, in the home folder, for very large projects and for factory turns. The record is kept for 14 days and cleaned once a day.
- The rules about private files moved from the daemon to ocean-runtime without a change, because both now use them.
- Validation: clippy for ocean-runtime with warnings denied, clippy for ocean-agent and ocean-daemon without a new warning (older ones remain in other files), the full test suites of all three and ocean-tui, and docs-check on Linux; the undo tests also on macOS, where names in another case and names with accents behave differently.
