# Main merged again: the door has pages now, and devices still answer and send

- worktree: feat/phone-answers
- date: 2026-12-24
- time: 22:15 UTC
- agent: claude (Claude Code, claude-opus-5-6)
- type: merge
- area: ocean-daemon connected devices, ocean-cli, docs
- validation: on Linux after the last merge, `cargo test --locked` for ocean-core, ocean-agent, ocean-daemon, ocean-tui, ocean-cli and ocean-acp, `cargo test --locked` and clippy for ocean-surface-ui, and `cargo xtask docs-check` passed; so did the Node tests for `connect.js` and `sw.js`. Clippy for the ocean-os crates gives warnings only on lines that main has too.

The web app and the Connect page at the door reached main while this branch waited, and three files conflicted. The comment of the door names both: the pages need only the first check, and the second check reads the list for every device or the one for devices that may send. The test that nothing outside those lists is reachable leaves out `GET /`, where the web app is, and also tries the unknown addresses that main added. The operator guide keeps the text on answering, sending and removing a device, no longer says that the door has no page, and says that a device that is not connected gets to `/connect`. Two later merges followed. Main had moved the prompt command of the CLI into a file of its own, so the line that names the device that answered moved there. The new list of tool servers stays closed to devices.
