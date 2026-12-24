# A moved Claude Code session is listed in the folder it is in now

- worktree: feat/running-list
- date: 2026-12-24
- time: 20:05 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-daemon `GET /v1/host-sessions`
- validation: on Linux: `cargo test --locked -p ocean-daemon host_sessions` (12 passed, one of them against the real daemon; with the relocation rule undone the new test fails); `cargo clippy --locked -p ocean-daemon --all-targets` reports only three warnings in two files this branch does not change; `cargo xtask docs-check`. Offline with Claude Code 2.1.348 and an invented session: `claude --resume` did not find it from an unrelated folder, and did from its new folder and from another worktree of the same repository.

`GET /v1/host-sessions` always gave the first folder in a session file. Claude Code can move a session to another folder: it writes a `relocated` line, moves the file to the new folder's project, and no longer finds the session from the old folder. For about one in six Claude Code sessions on the computer where this was counted, the resume command did not belong to the folder beside it.

The last `relocatedCwd` now counts before the first `cwd`. Claude Code repeats that line, so the two ends of the file that are read for names are enough. The check that leaves out AgentsWorld's folders looks at the resulting folder.
