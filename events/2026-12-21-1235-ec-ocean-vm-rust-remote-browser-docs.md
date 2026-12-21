# Operator guide: browser backend config and takeover routes, checked against the code

- worktree: ec/ocean-vm-rust-remote-browser
- date: 2026-12-21
- time: 12:35 EST
- agent: Claude Code (claude-sonnet-5-5)
- type: docs
- area: platform/ocean-os/docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md (Browser backend section)
- validation: every `[browser]` key, default, error code and route in the section was checked against `ocean-agent/src/config.rs`, `ocean-daemon/src/browser_boxes.rs` and `ocean-providers/src/lib.rs`. No docs check was run.

The example `pool_url` now shows the pool's real API port (8765) with a placeholder host. The section also names the `api_key` alias for the pool token, `400 invalid_takeover_body` and `404 browser_box_not_found`.
