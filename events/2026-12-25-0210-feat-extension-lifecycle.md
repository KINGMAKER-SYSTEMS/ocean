# Change extensions from the command line

- worktree: feat/extension-lifecycle
- date: 2026-12-25
- time: 02:10 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-cli extension commands, operator key helper, operator guide and Stage A manifest
- validation: on Linux `cargo test --locked -p ocean-cli -p ocean-providers -p ocean-tui -p ocean-daemon` (3,359 tests passed, 2 ignored), Clippy for all targets of the workspace, `cargo xtask docs-check` and the format check; on macOS the `extension_change`, `extension_state` and `extension_startup` tests. Ten deliberate faults in the new command file each failed a test.

`ocean extension` has `install`, `trust`, `enable`, `disable`, `update` and `remove`. Each reads the present revision from the list, sends its change once and never repeats it, whatever comes back. The operator key goes only to a loopback address, and neither a proxy nor a redirect can take it elsewhere. The loopback check is one function in `ocean-providers` now, which the terminal app uses too when it preloads a model.

Stdout holds only the daemon's JSON. Stderr says what the answer proves, with `unknown` for the rest, and what to do next. The exit code is 0 for a change that is done or a grant that was only shown, 1 for a proven refusal, 3 for a saved change that the daemon still works on, 4 for a registry that needs repair, and 5 when the answer was lost or proves too little. An answer whose parts or HTTP status contradict each other proves nothing. A trust command first prints the sentence of the contract about services that may start, restart or stop.

A failed update says that the previous version is still installed and how to enable it. A wrong folder is such a failure with exit code 5, because the daemon refuses it before it reads the revision.
