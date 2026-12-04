# Room device actions operator guide (#597)

- date: 2026-12-04
- time: 08:15 EST
- agent: codex (factory run ocean-597-134380, attempt 1)
- worktree: factory/597-document-room-device-actions-and-134380
- type: documentation
- area: Ocean OS Room device actions

Add the guide, eight inert contracts and an offline regression through `DeviceRegistry::load`.

Validation: the exact example test passed in an offline harness including the production registry module. `cargo xtask docs-check`, changed-file rustfmt and `git diff --check` passed. Locked daemon test, check and Clippy stopped at crates.io DNS resolution. Workspace fmt flagged existing differences in ocean-hashline, ocean-oauth and ocean-tui. Exact-head review is pending on the published commit.
