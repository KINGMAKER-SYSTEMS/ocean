# Unit-test SurfaceState detach_pane / attach_pane and SurfacePane::tldraw_canvas

- worktree: factory/2144-ocean-gui-shell-surface-rs-unit-60be10
- date: 2026-12-20
- time: 17:00 EST
- agent: ocean-claude
- type: test
- area: ocean-gui shell/surface.rs (#2144)
- validation: `rustfmt --check` and `cargo test --locked -p ocean-gui shell::surface::tests` (see summary).

Four tests added to the existing test module in `surface.rs`; no production change.
