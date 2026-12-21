# Unit-test WebCanvasLedger::apply_envelope merge gate

- worktree: factory/2148-ocean-surface-ui-canvas-rs-unit-48de39
- date: 2026-12-20
- time: 17:00 EST
- agent: ocean-claude
- type: test
- area: ocean-surface-ui canvas.rs (#2148)
- validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui canvas::` (see summary).

Four direct `apply_envelope` tests in the canvas.rs test module: stale rev 3 dropped after rev 5, rev 7 wins, unversioned envelopes stamped from the local clock and still applied, and a no-target patch (Connect) applied ungated.
