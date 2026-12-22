# Unit-test component_id_of() for every SurfacePatch kind

- worktree: factory/2475-ocean-runtime-tools-surface-rs-u-6e2d19
- date: 2026-12-22
- time: 09:16 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-runtime src/tools/surface.rs (#2475)
- validation: `cd platform/ocean-os && cargo test --locked -p ocean-runtime --lib tools::surface::tests` (10 passed); `rustup run stable rustfmt --edition 2021 --check crates/ocean-runtime/src/tools/surface.rs` (clean)

Adds three test-only functions to the existing `#[cfg(test)] mod tests` in `tools/surface.rs`. They call `component_id_of()` directly: upsert, move, resize and delete return the component id; group returns the frame id; viewport, select and focus return `None`. No production code changed.
