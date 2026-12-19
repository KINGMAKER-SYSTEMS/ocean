# Canvas hit-test fill convention and zoom scale tests (#1856)

- worktree: factory/1856-ocean-gui-unit-test-canvas-hit-t-c55c3b
- date: 2026-12-19
- time: 14:44 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-gui

Added direct coverage for `rect_contains`' documented fill convention (inclusive top-left edge, exclusive bottom-right edge, zero-size rect always false) and `ViewportTransform::scale` at zoom 1.0 and a non-1 zoom, in the existing tests module of `shell/canvas/hit_test.rs`. Test-only change; no production code touched.

Validation: `cargo test -p ocean-gui canvas::hit_test::` passed 15 tests (3 new). Targeted `cargo clippy -p ocean-gui --all-targets -- -D warnings` and `cargo fmt -p ocean-gui -- --check` passed. The headless link needed local dev-name symlinks for the system xcb/xkbcommon runtime libraries; CI installs the real dev packages.
