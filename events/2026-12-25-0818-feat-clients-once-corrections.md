# Correct what the review of the once-only clients and the extension screens found

- worktree: feat/clients-once
- date: 2026-12-25
- time: 08:18 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-cli, ocean-tui, ocean-daemon and ocean-core; ocean-surface web client; tools/oceanmesh; crew demo test; operator guides
- validation: on Linux `cargo test --locked` for ocean-core, ocean-agent-sdk, ocean-cli, ocean-tui, ocean-daemon and ocean-surface-ui, Clippy for the same packages and `cargo xtask docs-check`; on macOS the CLI's `lost_answers` tests; the Python tests of `oceanmesh` and the crew demo. The new terminal and CLI tests were seen to fail without their corrections.

`/health` now reports `session_messages` 5 when what a person wrote is resumed after a restart. The terminal sends its id only to such an Ocean. An older one resumes a turn only without an id, so it gets none there, as before.

`ocean prompt` leaves a signal alone that it was started to ignore. Under `nohup` a closed terminal had stopped the turn. After a restart Ocean denies what needs an approval, because it goes on by itself. The command now says so, and exits with 1 when it was started to allow those calls. A call that needs a person gets the same words as any other in such a turn.

In the terminal the late end of a turn could reset the session under the next queued message. It now counts only for its own message.

The mesh agent used to close a running turn with "send again" when it was stopped or restarted, although the seat goes on with the turn. It now leaves the claim as it is, and the next agent takes the message up again under the same id once its seat answers. A claim of an agent before 0.2.0 has no session in it and is closed as before, because its turn had no id.

A connected device no longer offers the Extensions panel, which Ocean refuses to it, and only an error of the daemon itself leads to the advice to restart it.

The crew demo's test counted on two requests meeting within 50 milliseconds. The fake server now holds the first until the second is there.
