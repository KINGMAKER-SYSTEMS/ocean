# Merge main with the client texts, person approvals and turn hooks

- worktree: feat/turn-results
- date: 2026-12-24
- time: 21:30 UTC
- agent: Claude Opus 5.6
- type: merge
- area: ocean-os ocean-daemon, docs
- validation: on Linux, on the merged code: `cargo test --locked` for ocean-daemon, ocean-agent, ocean-runtime, ocean-protocol, ocean-providers, ocean-core, ocean-store, ocean-agent-sdk, ocean-acp, ocean-tui and ocean-hands, and for `ocean-surface-ui` in Surface; `cargo clippy --locked --all-targets` for the eight crates that this branch changes, with no complaint about the changed code; `cargo xtask docs-check`

Merged main three times, because it moved while a merge was tested. A turn that names its session still reads that session's model and client, also when `create_if_missing` lets the turn create it. The model stub of the soak tests keeps the whole last request, as on main, so the second copy of its model and thinking effort is gone. The daemon now has 183 routes.

The new `TurnEnd` hooks are told that a turn was `interrupted` when the daemon died under it, whether or not Ocean resumes it. A resumed turn then tells its own end.

One daemon test had looked for a device's two-digit number in a log and found it in a date. The correction came with main: the test now skips times. A test of this branch failed now and then too. It opened an older message table four times at once, in a file that was not in WAL as every real one is, and openers that all have to change that do not wait for each other. The file of the test is in WAL now: 0 of 1000 runs failed, and 841 of 1000 without the change.
