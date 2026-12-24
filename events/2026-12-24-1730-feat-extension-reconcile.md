# Keep one stuck extension from blocking the others, and refuse relayed changes

- worktree: feat/extension-reconcile
- date: 2026-12-24
- time: 17:30 UTC
- agent: Claude Opus 5.6
- type: review
- area: ocean-os ocean-daemon extension supervisor, change routes, operator guide and Stage A manifest
- validation: on Linux `cargo test --locked -p ocean-daemon` (1,675 unit and 63 integration tests passed, 1 ignored), clippy for all daemon targets, `cargo xtask docs-check`; on macOS `cargo test --locked -p ocean-daemon extension_` (223 unit tests and 1 integration test) and the 3 tests that start the real daemon; the format check. Sixteen deliberate faults each failed the test meant for them; the test fixtures got a longer start limit after that run. A real macOS daemon with eight extensions was restarted 800 times and each time all of them became healthy; before this change about one restart in thirty left one of them starting for ever.

Two reviews of this branch found that one extension that never finished its start held up every other change, every project change and the shutdown. On macOS a start could really hang, because a service started at the same moment could inherit the pipe that the start waits on. Services there now start without that pipe. Every wait of the supervisor also has a limit: a service that does not stop within ten seconds stays owned, its package is reported as unfinished, and the others go on. A shutdown reaches every service at once and gives up on a supervisor that never ends, so running turns are still saved.

A project change waits for a registry that an extension change holds, instead of failing after the project was saved. Switching a package off in one project while it stays on elsewhere restarts its service without telling it that it was disabled, and does not retry one that its crash limit stopped. Only a project scope reads the project list, so a damaged list no longer blocks the global off switch.

A change that carries the marks of a proxy, or names no host, is refused. A front that forwards plain TCP or rewrites the host without a mark cannot be recognised; the guide now says so, and that only the operator key decides behind one. The guide also explains what 200 does not promise and that an error can describe an earlier change.
