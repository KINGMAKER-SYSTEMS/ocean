# Every line of a command shows while it is printed

- worktree: feat/live-output
- date: 2026-12-24
- time: 20:50 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-spawn, ocean-runtime, ocean-agent-sdk, ocean-daemon, ocean-acp, ocean-tui; ocean-surface
- validation: all tests of the seven ocean-os crates and of `ocean-surface-ui` on Linux, and `cargo xtask docs-check`; the tests of `ocean-spawn` and of the bash tool on macOS; `trunk build --locked`. `tests/live_output.rs` of the daemon sees the first line of a real command more than a second before its result. Clippy reports nothing in the changed code

Until now the bash tool kept everything until the command had ended, so a build of ten minutes showed nothing for ten minutes. A tool can now report what it prints through `ToolProgress`, and bash does so for both streams. Pieces are put together before the channel of the turn, which has no limit: the first after 50 ms, then at most one every 250 ms and 8 KiB, and the newest text stays when there is more. The daemon has a bus of its own for them (`ToolOutputBus`), because on the agent bus a chatty command would push out events that a client needs. Only a reader of one session gets them, without an event id and without replay, and one that joins gets the last 16 KiB first.

Terminal, web client and editors follow one rule: append a piece that starts where the text ends, let any other replace it, and let the result replace everything. Before, both clients would have dropped the result, with its exit code, once a piece had come, and an editor would have shown only the last piece. A running step now shows a clock and its last line. In the web client a piece does not count as activity, because a session can only load when it has been quiet for a moment. `ocean-acp` now subscribes to its own session instead of all of them.

The new crate `ocean-spawn` has the one function that starts a program in a session of its own, and the guard that kills everything it started, both moved from `bash.rs` without a change in behaviour. A test lists the files that still start programs by themselves.
