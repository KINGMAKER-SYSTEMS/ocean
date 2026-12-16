# ocean-longhouse evidence helper unit tests (#1315)

- worktree: factory/1315-ocean-longhouse-evidence-rs-unit-94fc0f
- date: 2026-12-16
- time: 22:53 UTC
- agent: ocean-ec
- type: tests
- area: platform/ocean-os/crates/ocean-longhouse/src/evidence.rs

Added direct tests for log-odds values, symmetry, and signed infinities at
probability endpoints; open-interval validation; and finite positive validation.
The validator tests check the returned error fields. No production code changed.

Validation: `cd platform/ocean-os && cargo test -p ocean-longhouse --lib evidence`.
