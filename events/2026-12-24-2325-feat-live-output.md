# A step that ended during a reconnect no longer looks as if it ran

- worktree: feat/live-output
- date: 2026-12-24
- time: 23:25 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-surface
- validation: all tests of `ocean-surface-ui` on Linux, `trunk build --locked`, and `cargo xtask docs-check`. The new test fails without the fix. Clippy reports nothing in the changed code. The real web client in a headless browser, against a daemon that is not real, for a restart in the desktop app with a snapshot delay of 0, 30 and 60 ms, and for a browser without a connection for three seconds

A review found that a command that a restart of the daemon had interrupted could stay in the desktop app as running, beside its failed result, with a clock that kept counting. A snapshot kept every running step as soon as the new event stream was open, also when only the stream before it had named the step.

Now there is one rule. A snapshot always keeps the running steps, and a new stream removes them before its first event is read. The daemon names the calls that still run at the start of every stream, so those come straight back with their output. The order in which snapshot and stream arrive no longer matters.
