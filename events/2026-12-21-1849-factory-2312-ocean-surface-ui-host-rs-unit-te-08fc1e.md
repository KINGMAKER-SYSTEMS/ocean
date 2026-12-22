# Unit-test PathWatch::event_path in host.rs

- worktree: factory/2312-ocean-surface-ui-host-rs-unit-te-08fc1e
- date: 2026-12-21
- time: 18:49 EST
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui host.rs tests (#2312)
- validation: `cargo test -p ocean-surface-ui event_path` (3 new tests pass); `rustfmt --check --edition 2021` on host.rs.

Adds three unit tests in the existing workspace_watch_tests module that call PathWatch::event_path directly: empty paths returns None; a foreign or absent owner returns None; an event under the first canonical path is rewritten under root while a second path is ignored. Each watch is wrapped in ManuallyDrop so the native lease-release Drop never runs in a unit test. Test-only, host.rs only; no src changes.
