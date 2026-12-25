# Take a turn back with /rewind

- Date/time: 2026-12-24 18:45 UTC
- Agent: claude (claude-opus)
- Branch/ref (worktree: feat/undo-turns)
- Type: feature
- Area: ocean-runtime, ocean-agent-sdk, ocean-agent, ocean-daemon, ocean-tui
- What a turn changed in a project can now be taken back. `/rewind` in the terminal lists the turns of the chat, shows a plan for the chosen one and carries it out on Enter. The daemon has `GET /v1/sessions/{id}/changes` and `POST /v1/sessions/{id}/undo` for this.
- Later edits by other people and chats stay. A file whose same lines were edited later, one that is not text, one that another chat may have changed at the same time and one from a call that Ocean could not finish are named and left alone.
- An undo carries out exactly the plan that was shown. If a file of the plan has changed meanwhile, nothing is written. New files are first written to a folder in the project and then renamed into place, and no link is ever followed. The branch and the staging area stay as they are.
- The undo is recorded as a turn, so it can be taken back too. The next prompt tells the model which files changed.
- Validation: the full test suites of ocean-runtime, ocean-agent-sdk, ocean-agent, ocean-tui and ocean-daemon, clippy for ocean-runtime and ocean-agent-sdk with warnings denied, clippy for the other three without a new warning, and docs-check on Linux; the undo tests of ocean-runtime also on macOS. The refusal on Windows was not compiled there.
