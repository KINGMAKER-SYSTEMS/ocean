# Unit-test ends_within() directly

- worktree: factory/2417-ocean-runtime-browser-remote-dev-e909df
- date: 2026-12-22
- time: 18:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-runtime src/tools/browser/remote/devices.rs (#2417)
- validation: `cargo test -p ocean-runtime --lib devices`

Added five tests in the existing `devices.rs` tests module that call `ends_within` directly: a past time, a time inside the window, one beyond it, unreadable input, and a far-future time with a `+02:00` offset. No production code changed.
