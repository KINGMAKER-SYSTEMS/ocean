# Cover legacy browser stream URL filtering and timestamps (#1394)

- worktree: factory/1394-ocean-daemon-browser-stream-rs-u-e3d9b0
- date: 2026-12-17
- time: 11:42 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon --features legacy-chromium browser_stream` — 12 passed, 0 failed

Added unit tests for all four internal URL schemes, ordinary URLs, scheme
lookalikes, and both frame timestamp paths. No production code changed.
