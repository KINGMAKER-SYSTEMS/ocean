# A turn runs even when no lifecycle bookkeeping slot is free

- worktree: fix/turn-without-lifecycle
- date: 2026-12-22
- time: 19:30 UTC
- agent: Claude Opus 5.6
- type: bug-report
- area: ocean-os ocean-daemon turn admission and extension lifecycle
- validation: the three new tests failed with the 503 before the change and pass now, also 30 times in a row. On macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-daemon` with four test threads (1,624 unit and 62 integration tests passed, 1 ignored); `cargo clippy --locked -p ocean-daemon --all-targets -- -D warnings`; `cargo fmt -p ocean-daemon -- --check`; `cargo xtask docs-check`; the `ocean-subagents` unit tests (62 of 65 passed; the three offline-migration tests that failed also fail on this Mac without the change) and `test_wire.py`

`POST /v1/agent/turns` answered 503 when the extension lifecycle had no bookkeeping slot for the turn. That table only serves extensions that observe turns, so a full one must not stop the user's work. The turn now runs as usual and the daemon logs one warning. Extensions get no event about that turn, so they never see one that starts and never ends; a new session is still announced once, without the ids of the turn. Permission prompts, cancellation, the saved session and the client events are the same as for any other turn. The turn limit stays below the number of slots, so ordinary use does not reach this case.

This was the only refusal after the session file had recorded the turn. The code that repeated it for a `message_id` is gone, and so is the exception in the ecosystem contract: a refused turn leaves its id free. A turn that runs without a slot settles its message row like any other.

The `ocean-subagents` plugin still described that refusal. Its code comment now says that any other status stays an unknown outcome, and `CUSTODY.md` marks the registered-503 path as one for older daemon builds. The plugin behaves as before.
