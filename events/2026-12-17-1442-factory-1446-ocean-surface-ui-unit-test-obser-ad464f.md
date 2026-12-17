# Unit-test observatory next_zoom and palette slash_subseq in ocean-surface-ui (#1446)

- worktree: factory/1446-ocean-surface-ui-unit-test-obser-ad464f
- date: 2026-12-17
- time: 14:42 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: apps/ocean-surface/crates/ocean-surface-ui
- validation: `cargo test --locked -p ocean-surface-ui next_zoom` (4 passed) and
  `cargo test --locked -p ocean-surface-ui slash_subseq` (5 passed), run from apps/ocean-surface;
  `cargo fmt --check -p ocean-surface-ui` clean;
  `cargo clippy --locked -p ocean-surface-ui --bin ocean-surface-ui -- -D warnings` clean.

Added nine unit tests to existing `#[cfg(test)]` modules, each calling the function directly.
`observatory/mod.rs` gains four `next_zoom` tests: up and down through every ZOOM_LEVELS step
(0.5→0.75→1.0→1.5→2.0), clamping at both ends (2.0 up stays 2.0, 0.5 down stays 0.5), and
off-grid snapping (1.2 up → 1.5, 1.2 down → 1.0). `palette.rs` gains five `slash_subseq`
tests: ("Compact", "cpt") matches, ("compact", "tcp") is rejected (order matters), an empty
query matches, a query longer than the target is rejected, an uppercase target matches a
lowercase query, and — recorded as-is, not changed — an uppercase query never matches because
only the target is lowercased. No production lines changed.
