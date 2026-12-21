worktree: factory/1944-ocean-gui-shell-canvas-render-rs-10f994
date: 2026-12-19
time: 20:00 UTC
agent: ocean-claude
type: test
area: ocean-gui

#1944 adds direct unit tests for `edge_anchors` in canvas/render.rs: top/right/bottom/left ordering, zero-size rect, and negative coordinates.

Validation: `cargo test -p ocean-gui` could not build locally (gpui needs the Metal shader toolchain, absent here); `rustfmt --edition 2024 --check` is clean. CI runs the tests.
