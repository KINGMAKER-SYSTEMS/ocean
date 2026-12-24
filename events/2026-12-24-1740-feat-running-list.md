# List the Claude Code, Codex and Pi sessions of this computer

- worktree: feat/running-list
- date: 2026-12-24
- time: 17:40 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-daemon `GET /v1/host-sessions`
- validation: on Linux: `cargo test --locked -p ocean-daemon` (1,703 passed, 1 ignored), then its new and its router tests again on the final code; `cargo clippy --locked -p ocean-daemon --all-targets` reports only three warnings in two files this change does not touch; `cargo xtask docs-check`. Sixteen parts of the new file were undone one at a time, and each time one or two tests failed. On macOS: the new tests.

Work done in Claude Code, Codex or Pi was visible nowhere in Ocean. `GET /v1/host-sessions` now lists those sessions with title, folder, time of the last change, whether they changed in the last 90 seconds, and the command that opens them again. It reads the session files the three programs keep in the home folder: at most 500 sessions, last changed first, and a file again only when its size or time changed. AgentsWorld's sessions and helper sessions are left out. The folder comes from the session file itself, so folders with spaces are right. The order comes from the files' own times and not from Codex's dated folders, because a session that is continued stays in the folder of the day it began.

Titles hold a person's own words. They appear in the answer only, never in a log line, an error or the activity store, and only a caller on the same computer gets an answer. Codex compresses sessions after about a week without use; those are not listed yet.
