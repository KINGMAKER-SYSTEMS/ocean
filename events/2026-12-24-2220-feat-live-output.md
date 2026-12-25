# Live output reaches the browser, and only clients that ask for it

- worktree: feat/live-output
- date: 2026-12-24
- time: 22:20 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-daemon, ocean-acp, ocean-tui, ocean-agent-sdk, ocean-spawn; ocean-surface; CI
- validation: all tests of the six ocean-os crates, of `ocean-runtime` and of `ocean-surface-ui` on Linux, and `cargo xtask docs-check`. Clippy reports nothing in the changed code. The real web client in a headless browser, with a real daemon and proxy and a provider that is not real, showed each line of a command while it ran, after a reload and after the proxy had been stopped and started again

A review found that the web client dropped every piece of live output. The pieces have no event id, and a browser reports the id of an earlier frame for such a frame, so the check for repeated events took each one for a repeat. The check now leaves live output out, and does not record that id either, because a piece that is read early would then have hidden the real event.

Live output now needs `live_output=1` on the event stream. Terminal clients that are open while the daemon updates would have kept the pieces in place of the result, and `offshore_events` would have filled its limit with them. Such a stream starts with the `tool_call_started` of every running call, so a page that is loaded again, or a phone that lost its connection, shows the step with its clock and output instead of nothing. Each client ignores the start of a call that it knows. An editor used the first event of its session to learn the id of its turn, which could now be a command of somebody else's turn, so it waits for `turn_started`.

CI runs the tests of `ocean-spawn`, so the list of files that start programs by themselves is now enforced. It had fallen behind again: `ocean doctor` was missing.
