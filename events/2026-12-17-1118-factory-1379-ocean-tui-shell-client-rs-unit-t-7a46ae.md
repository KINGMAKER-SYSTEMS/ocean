# Unit-test the TUI room URL path guard (#1379)

- worktree: factory/1379-ocean-tui-shell-client-rs-unit-t-7a46ae
- date: 2026-12-17
- time: 11:18 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `RUSTC_WRAPPER= CARGO_BUILD_JOBS=2 cargo test --locked -p ocean-tui --bin ocean-tui shell::client::tests::room_url_` (3 passed)

Added regression tests for invalid room keys, slash and URL delimiter encoding, and a trailing-slash daemon base. No production code changed.
