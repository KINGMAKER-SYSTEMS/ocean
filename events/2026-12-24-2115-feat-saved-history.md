# A second file of a session is no longer deleted when it has messages of its own

- worktree: feat/saved-history
- date: 2026-12-24
- time: 21:15 UTC
- agent: claude (Claude Code/claude-opus-5-6)
- type: fix
- area: ocean-os sessions (ocean-agent); room session test (ocean-daemon); docs
- validation: from `platform/ocean-os` on Linux, with main merged: `cargo test --locked -p ocean-protocol -p ocean-core -p ocean-runtime -p ocean-agent` and `cargo test --locked -p ocean-daemon` (all pass); `cargo xtask docs-check`; clippy reports nothing new. Three deliberate faults (always delete the second file, always keep it, a 200-message cut) were each caught by a test. Not run with a real model.

The last step of saving every message. Everything that writes a session was checked for a way to save fewer messages than it read. One was left: when a session id had two files, which an earlier version could leave behind after a session changed its folder, Ocean kept the newest file and deleted the other, also when only the other one held some of the messages, or when it could not be read. Opening a session, saving it and the sweep after a restart all did this. Now the other file is removed only when all its messages are in the newest one. Otherwise it is renamed to `<id>.json.kept-<ms>` in the same folder and the log names it. New tests cover the two files, a room agent's session with 250 messages, and every other writer: an added note, a model or title change, a restart and its continuation. The merge with the session browsing change removes the 200-message cut there too: a handover reads the summary where it is stored now, the edit list and `/context` keep working, and the comments that said a chat drops its oldest messages say that earlier versions did. A place in a transcript is still named by row and time, because old files were cut.
