# Browser origin trust tests (#1841)

- worktree: factory/1841-ocean-daemon-cors-rs-unit-test-b-20846d
- date: 2026-12-19
- time: 13:37 UTC
- agent: codex-rt (codex)
- type: test
- area: platform/ocean-os/crates/ocean-daemon

Added direct tests of `BrowserOrigins::trusts` for loopback, Chrome extension and Tauri origins, rejected hosts, and case-insensitive operator entries.

Validation: `cargo test -p ocean-daemon cors::` passed all 12 tests. The rustfmt check passed for `cors.rs`.
