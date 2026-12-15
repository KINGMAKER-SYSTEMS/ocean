# Extract LiveKit room token authorization (#1125)

- date: 2026-12-15
- time: 0122 EST
- worktree: factory/1125-extract-livekit-room-token-autho-f8a992
- agent: codex-rt (codex)
- type: refactor
- area: platform/ocean-os/crates/ocean-daemon

Moved only the five manifested LiveKit token definitions into private
`calls.rs`. Parent tests and their environment guard remain in place.

Validation passed for the locked daemon filters `token_handler_` (6),
`call_room` (11), `publish_` (8) and `router_contract_` (9, covering all
158 current routes), both audio feature checks, rustfmt, docs-check,
mechanical comparison and diff checks. Daemon-only Clippy finished with
warnings. Strict feature Clippy stopped on four existing borrow warnings
in ocean-providers. Full daemon and workspace checks remain with CI.
No live provider calls.
